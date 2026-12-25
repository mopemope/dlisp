//! Adapters for builtins used as Lisp values. Direct calls still use their
//! normal lowering. Each adapter takes (environment, list of Lisp arguments).
use crate::errors::{gc_string, raise_message};
use crate::lists::list_cell;
use crate::value::{ClosureData, DlispValue};

type Ptr = *mut DlispValue;
type Entry = unsafe extern "C" fn(Ptr, Ptr) -> Ptr;

// Use the builtin's own argument error, including on indirect calls.
macro_rules! unary {
    ($name:literal, $handler:ident) => {
        ($name, {
            unsafe extern "C" fn apply(_: Ptr, args: Ptr) -> Ptr {
                unsafe {
                    if let Some((item, tail)) = list_cell(args)
                        && list_cell(tail).is_none()
                    {
                        return crate::$handler(item);
                    }
                    raise_message(concat!($name, " requires exactly 1 argument"))
                }
            }
            apply
        })
    };
}

static FUNCTIONS: &[(&str, Entry)] = &[
    ("+", add),
    ("-", subtract),
    ("*", multiply),
    ("str", stringify),
    ("zip", zip),
    ("list", list),
    ("vector", vector),
    ("append", append),
    unary!("count", dlisp_vector_count),
    unary!("string-upper", dlisp_string_upper),
    unary!("string-lower", dlisp_string_lower),
    unary!("string-trim", dlisp_string_trim),
    unary!("nil?", dlisp_nil_p),
    unary!("string?", dlisp_string_p),
    unary!("number?", dlisp_number_p),
];

pub fn id(name: &str) -> Option<i64> {
    FUNCTIONS
        .iter()
        .position(|(n, _)| *n == name)
        .map(|i| i as i64)
}

pub fn name(closure: &ClosureData) -> Option<&'static str> {
    if let Some(kind) = crate::json::JsonFunction::from_closure(closure) {
        return Some(match kind {
            crate::json::JsonFunction::Parse => "json-parse",
            crate::json::JsonFunction::Stringify => "json-stringify",
        });
    }
    FUNCTIONS
        .iter()
        .find_map(|(name, entry)| (closure.func_ptr == *entry as *const _).then_some(*name))
}

/// The closure has zero fixed parameters and a single rest list. This gives
/// both entries the same ABI and keeps each builtin's map-key identity stable.
#[unsafe(no_mangle)]
pub extern "C" fn dlisp_builtin_function(id: i64) -> *mut DlispValue {
    let Some(&(_, entry)) = FUNCTIONS.get(id as usize) else {
        return raise_message("Unknown builtin function");
    };
    unsafe {
        crate::dlisp_make_compiled_closure(
            std::ptr::null_mut(),
            entry as *const _,
            0,
            std::ptr::null(),
            entry as *const _,
            0,
            true,
        )
    }
}

unsafe fn fold(mut args: Ptr, mut acc: Ptr, op: unsafe extern "C" fn(Ptr, Ptr) -> Ptr) -> Ptr {
    unsafe {
        while let Some((x, tail)) = list_cell(args) {
            acc = op(acc, x);
            if acc == crate::dlisp_throw_sentinel() {
                return acc;
            }
            args = tail;
        }
        acc
    }
}

unsafe extern "C" fn add(_: Ptr, args: Ptr) -> Ptr {
    unsafe { fold(args, crate::dlisp_make_int(0), crate::dlisp_add) }
}

unsafe extern "C" fn multiply(_: Ptr, args: Ptr) -> Ptr {
    unsafe { fold(args, crate::dlisp_make_int(1), crate::dlisp_mul) }
}

unsafe extern "C" fn subtract(_: Ptr, args: Ptr) -> Ptr {
    unsafe {
        let Some((first, rest)) = list_cell(args) else {
            return raise_message("Expected at least one argument");
        };
        if list_cell(rest).is_none() {
            return crate::dlisp_mul(crate::dlisp_make_int(-1), first);
        }
        fold(rest, first, crate::dlisp_sub)
    }
}

unsafe extern "C" fn stringify(_: Ptr, mut args: Ptr) -> Ptr {
    let mut result = String::new();
    unsafe {
        while let Some((x, tail)) = list_cell(args) {
            result.push_str(&crate::print::format_lisp_value(x));
            args = tail;
        }
    }
    gc_string(&result)
}

unsafe extern "C" fn zip(_: Ptr, args: Ptr) -> Ptr {
    unsafe { crate::dlisp_zip(args) }
}

unsafe extern "C" fn list(_: Ptr, args: Ptr) -> Ptr {
    if unsafe { list_cell(args) }.is_none() {
        crate::dlisp_make_empty_list()
    } else {
        args
    }
}

unsafe extern "C" fn vector(_: Ptr, args: Ptr) -> Ptr {
    unsafe {
        let items = crate::lists::list_to_vec(args).unwrap_or_default();
        let result = crate::dlisp_make_vector(items.len());
        for item in items {
            crate::dlisp_vector_push(result, item);
        }
        std::hint::black_box(args);
        result
    }
}

unsafe extern "C" fn append(_: Ptr, args: Ptr) -> Ptr {
    unsafe {
        let mut items = Vec::new();
        let mut tail = args;
        while let Some((value, rest)) = list_cell(tail) {
            if (*value).type_ == crate::value::ValueType::Vector {
                items.extend(crate::lists::vector_to_vec(value));
            } else if let Some(values) = crate::lists::list_to_vec(value) {
                items.extend(values);
            } else {
                return raise_message("append requires lists or vectors");
            }
            tail = rest;
        }
        let result = crate::lists::build_list(&items);
        std::hint::black_box(args);
        result
    }
}
