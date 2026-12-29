//! Dynamic syntax passed to a compiled callback. Quoted forms known
//! at compile time use normal codegen. Never resolve runtime data as a
//! linker symbol or borrow an evaluator frame from a previous invocation.
use crate::errors::raise_message;
use crate::gc::Root;
use crate::lists::{build_list, list_cell};
use crate::value::{DlispValue, ValueType};
use crate::{dlisp_call_closure, dlisp_is_truthy, dlisp_make_nil, dlisp_throw_sentinel};
use std::ffi::CStr;
use std::sync::atomic::{AtomicPtr, Ordering};

pub const OPERATORS: &[&str] = &["+", "-", "*", "/", "=", "<", ">", "<=", ">="];
type Ptr = *mut DlispValue;

// Two pointer-sized fields in the same order as compile_callback_eval.
#[repr(C)]
pub struct Binding {
    name: Ptr,
    slot: *const AtomicPtr<DlispValue>,
}

impl Binding {
    unsafe fn read(&self) -> Ptr {
        let value = unsafe { (*self.slot).load(Ordering::Acquire) };
        if value.is_null() || unsafe { (*value).type_ } == crate::gc::TraceMarker::TAG {
            return raise_message("callback eval binding requires the interpreter");
        }
        value
    }
}

// Validate syntax before executing even the first operator. Resolve
// values later so that writes by earlier calls are visible.
enum Expr<'a> {
    // Only pointers reachable from the original form may live in this
    // untraced tree. Allocate nil for an empty call when it executes.
    Nil,
    Literal(Ptr),
    Read(&'a Binding),
    If(Box<Self>, Box<Self>, Option<Box<Self>>),
    Call(&'a Binding, Vec<Self>),
}

unsafe fn lookup<'a>(env: &'a [Binding], name: &CStr) -> Result<&'a Binding, String> {
    env.iter()
        .find(|binding| unsafe { CStr::from_ptr((*binding.name).payload.str_val) == name })
        .ok_or_else(|| format!("Unsupported eval binding: {}", name.to_string_lossy()))
}

impl<'a> Expr<'a> {
    unsafe fn parse(
        form: Ptr,
        env: &'a [Binding],
        depth: usize,
        budget: &mut usize,
    ) -> Result<Self, String> {
        if depth == 0 || *budget == 0 {
            return Err("callback eval expression too large".into());
        }
        *budget -= 1;
        unsafe {
            let Some(input) = form.as_ref() else {
                return Err("Missing callback eval value".into());
            };
            match input.type_ {
                ValueType::Symbol => {
                    return lookup(env, CStr::from_ptr((*form).payload.str_val)).map(Self::Read);
                }
                ValueType::List => {}
                ValueType::Int
                | ValueType::Float
                | ValueType::Bool
                | ValueType::String
                | ValueType::Nil
                | ValueType::Keyword => return Ok(Self::Literal(form)),
                _ => return Err("Unsupported callback eval value".into()),
            }
            let Some((op, mut rest)) = list_cell(form) else {
                return Ok(Self::Nil);
            };
            if !op.as_ref().is_some_and(|v| v.type_ == ValueType::Symbol) {
                return Err("Expected a symbol in callback eval".into());
            }
            let name = CStr::from_ptr((*op).payload.str_val);
            let mut args = Vec::new();
            while let Some((arg, tail)) = list_cell(rest) {
                if arg.is_null() {
                    return Err("Missing callback eval argument".into());
                }
                if args.len() >= *budget {
                    return Err("callback eval expression too large".into());
                }
                args.push(arg);
                rest = tail;
            }
            if !rest
                .as_ref()
                .is_some_and(|v| matches!(v.type_, ValueType::Nil | ValueType::List))
            {
                return Err("Improper list in callback eval".into());
            }
            let mut parse = |v| Self::parse(v, env, depth - 1, budget);
            match (name.to_str(), args.as_slice()) {
                (Ok("quote"), [value]) => Ok(Self::Literal(*value)),
                (Ok("if"), [test, yes, no @ ..]) if no.len() <= 1 => Ok(Self::If(
                    Box::new(parse(*test)?),
                    Box::new(parse(*yes)?),
                    no.first().copied().map(parse).transpose()?.map(Box::new),
                )),
                (Ok(op), _) if OPERATORS.contains(&op) => Ok(Self::Call(
                    lookup(env, name)?,
                    args.into_iter().map(parse).collect::<Result<_, _>>()?,
                )),
                _ => Err(format!(
                    "Unsupported callback eval form: {}",
                    name.to_string_lossy()
                )),
            }
        }
    }

    unsafe fn run(&self) -> Ptr {
        unsafe {
            match self {
                Self::Nil => dlisp_make_nil(),
                Self::Literal(value) => *value,
                Self::Read(binding) => binding.read(),
                Self::If(test, yes, no) => {
                    let value = test.run();
                    if value == dlisp_throw_sentinel() {
                        return value;
                    }
                    if dlisp_is_truthy(value) != 0 {
                        yes.run()
                    } else if let Some(no) = no {
                        no.run()
                    } else {
                        dlisp_make_nil()
                    }
                }
                Self::Call(binding, args) => {
                    let func = binding.read();
                    if func == dlisp_throw_sentinel() {
                        return func;
                    }
                    // An argument may replace even the current callee.
                    let func = Root::new(func);
                    // Rust vectors aren't traced by the runtime GC.
                    let mut roots = Vec::with_capacity(args.len());
                    for arg in args {
                        let value = arg.run();
                        if value == dlisp_throw_sentinel() {
                            return value;
                        }
                        roots.push(Root::new(value));
                    }
                    let values: Vec<_> = roots.iter().map(Root::ptr).collect();
                    let list = build_list(&values);
                    if list == dlisp_throw_sentinel() {
                        return list;
                    }
                    dlisp_call_closure(func.ptr(), list, args.len() as i64)
                }
            }
        }
    }
}

/// # Safety
/// Generated code passes a live Lisp form or null and a traced array of `count`
/// bindings. Each name is a Lisp string and each slot is an aligned
/// atomic word containing a live value, pending marker, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_callback_eval(
    form: *mut DlispValue,
    env: *const Binding,
    count: i64,
) -> *mut DlispValue {
    let mut budget = 1024;
    let result = unsafe {
        let bindings = std::slice::from_raw_parts(env, count as usize);
        match Expr::parse(form, bindings, 64, &mut budget) {
            Ok(expr) => expr.run(),
            Err(message) => raise_message(&message),
        }
    };
    std::hint::black_box((form, env));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_form_raises_a_catchable_error() {
        let bindings: [Binding; 0] = [];
        let result = unsafe { dlisp_callback_eval(std::ptr::null_mut(), bindings.as_ptr(), 0) };
        assert_eq!(result, dlisp_throw_sentinel());
        assert!(!crate::dlisp_take_thrown().is_null());
    }
}
