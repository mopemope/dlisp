//! Recover the lexical definition of a function crossing the JIT boundary.
//! Machine addresses are identities, never substitutes for current bindings.
use super::JIT;
use crate::ast::{CompiledClosure, Value};
use crate::codegen::context::ClosureForm;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

type Scope = Rc<RefCell<Environment>>;

#[derive(Debug)]
pub(crate) struct Guard {
    pub(crate) owner: usize,
    pub(crate) scope: Weak<RefCell<Environment>>,
    entry: usize,
    form: Vec<Value>,
    captures: Vec<String>,
}

impl Guard {
    fn cells<'a>(
        &self,
        f: &'a CompiledClosure,
    ) -> Option<&'a [*mut dlisp_runtime::value::DlispValue]> {
        if self.captures.is_empty() {
            return Some(&[]);
        }
        // SAFETY: only decode constructs CompiledClosure, from a checked
        // Closure tag. Match the exact finalized entry, not just its Map
        // key. compile_lambda emits an immutable array in free_vars order.
        // f roots the array and all its values. Shared cells are excluded.
        let data = unsafe { &*(*f.0.ptr()).payload.closure_val };
        if data.func_ptr as usize != self.entry || data.env.is_null() {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts(data.env.cast(), self.captures.len()) })
    }

    pub(crate) fn scalar_captures(&self, f: &CompiledClosure) -> bool {
        use dlisp_runtime::value::ValueType;
        self.cells(f).is_some_and(|cells| {
            cells.iter().all(|ptr| {
                // SAFETY: every non-null immutable cell is a rooted DlispValue.
                !ptr.is_null()
                    && matches!(
                        unsafe { (**ptr).type_ },
                        ValueType::Int
                            | ValueType::Float
                            | ValueType::Bool
                            | ValueType::Nil
                            | ValueType::String
                            | ValueType::Symbol
                            | ValueType::Keyword
                    )
            })
        })
    }

    pub(crate) fn valid(&self, f: &CompiledClosure, jit: &JIT) -> bool {
        jit.live(self.owner)
            && self.scalar_captures(f)
            && self
                .scope
                .upgrade()
                .is_some_and(|scope| jit.binding_fallback(self.owner, &scope.borrow()).is_none())
    }

    // Called only before entering the closure. Recover immutable captures
    // from this instance, never from a previous invocation of the factory.
    pub(crate) fn recover(&self, f: &CompiledClosure) -> Result<Value, EvalFailure> {
        let parent = self
            .scope
            .upgrade()
            .ok_or("missing closure scope".to_owned())?;
        let mut local = Environment::new(Some(parent.clone()));
        let cells = self.cells(f).ok_or("invalid closure layout".to_owned())?;
        for (name, cell) in self.captures.iter().zip(cells) {
            // SAFETY: cells is borrowed from the rooted closure above.
            let value = unsafe { crate::jit_runner::decode_global(*cell, &parent.borrow()) }
                .ok_or("unsupported closure capture".to_owned())?;
            local.set(name.clone(), value);
        }
        crate::forms::lambda::lambda(&self.form[1..], &mut Rc::new(RefCell::new(local)))?
            .ok_or_else(|| "missing lambda".to_owned().into())
    }
}

// A scope owns its definitions, not one entry per closure instance. Use
// weak backreferences so caching a callback cannot keep the scope alive.
#[derive(Default, Debug)]
struct Registry {
    originals: HashMap<usize, (Value, Weak<RefCell<Environment>>)>,
    anonymous: HashMap<Value, usize>,
    lambdas: HashMap<usize, Rc<Guard>>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LiveBindings(Rc<RefCell<Registry>>);

impl PartialEq for LiveBindings {
    fn eq(&self, _: &Self) -> bool {
        // Like the other JIT caches this is not a language binding.
        true
    }
}

impl LiveBindings {
    pub(crate) fn original(&self, code: usize) -> Option<Value> {
        let registry = self.0.borrow();
        let (value, owner) = registry.originals.get(&code)?;
        let mut value = value.clone();
        let Value::UserFunc { env, .. } = &mut value else {
            return None;
        };
        *env = Some(owner.upgrade()?);
        Some(value)
    }

    fn detached(value: &Value) -> Option<Value> {
        let mut key = value.clone();
        let Value::UserFunc { env, .. } = &mut key else {
            return None;
        };
        *env = None;
        Some(key)
    }

    pub(crate) fn anonymous_code(&self, value: &Value) -> Option<usize> {
        self.0
            .borrow()
            .anonymous
            .get(&Self::detached(value)?)
            .copied()
    }

    pub(crate) fn remember(&self, code: usize, value: &Value, scope: &Scope) {
        let Some(key) = Self::detached(value) else {
            return;
        };
        let mut registry = self.0.borrow_mut();
        if matches!(value, Value::UserFunc { jit_code: None, .. }) {
            registry.anonymous.insert(key.clone(), code);
        }
        registry.originals.insert(code, (key, Rc::downgrade(scope)));
    }
}

impl Environment {
    pub(crate) fn guard(&self, entry: usize) -> Option<Rc<Guard>> {
        self.live
            .0
            .borrow()
            .lambdas
            .get(&entry)
            .cloned()
            .or_else(|| self.parent.as_ref()?.borrow().guard(entry))
    }
}

impl JIT {
    // Finalization must precede address lookup. The initializer and AOT
    // paths never install evaluator metadata.
    pub(crate) fn bind_definition(
        &mut self,
        name: &str,
        code: usize,
        scope: &Scope,
        mut forms: Vec<ClosureForm>,
    ) {
        let env = scope.borrow();
        let Some(def) = env.values.get(name) else {
            return;
        };
        if env.parent.is_some()
            || env.compilation_sources.is_some()
            || self.is_loading_library()
            || env.has_loaded_module("clojure")
        {
            return;
        }
        env.live.remember(code, def, scope);
        if self.requires_cooperation(code, &[]) {
            return;
        }
        let mut guards = Vec::new();
        while let Some(ClosureForm {
            entry,
            form,
            captures,
            nested,
            ..
        }) = forms.pop()
        {
            let Some(captures) = captures else { return };
            forms.extend(nested);
            let entry = self.module.get_finalized_function(entry) as usize;
            guards.push((
                entry,
                Rc::new(Guard {
                    owner: code,
                    scope: Rc::downgrade(scope),
                    entry,
                    form,
                    captures,
                }),
            ));
        }
        env.live.0.borrow_mut().lambdas.extend(guards);
        self.script_io_bindings.mark_live(code);
    }
}

// A replacement may only be used as a callee. Returning a private adapter
// would give the caller a different function key.
fn only_calls(expr: &Value, name: &str) -> bool {
    match expr {
        Value::Symbol(s) => s != name,
        Value::List(items) => {
            if let Some(Value::Symbol(op)) = items.first() {
                // A list in a binding or clause position is not a call.
                // In particular (cond (f)) returns the function itself.
                if op == "cond" {
                    return items[1..].iter().all(|clause| {
                        matches!(clause, Value::List(exprs) if exprs.iter().all(|v| only_calls(v, name)))
                    });
                }
                if crate::forms::defun::is_codegen_special_form(op)
                    && !matches!(
                        op.as_str(),
                        "if" | "do" | "progn" | "and" | "or" | "when" | "unless" | "while"
                    )
                {
                    return false;
                }
            }
            let skip = usize::from(matches!(items.first(), Some(Value::Symbol(s)) if s == name));
            items[skip..].iter().all(|v| only_calls(v, name))
        }
        Value::Vector(items) => items.iter().all(|v| only_calls(v, name)),
        Value::Map(_) | Value::MapLiteral(_) => expr
            .map_entries()
            .all(|(k, v)| only_calls(k, name) && only_calls(v, name)),
        _ => true,
    }
}

impl crate::interpreter::Interpreter {
    /// Build a short-lived closure over the current callees. Cache the
    /// factory by syntax, never the captured targets. No user body runs
    /// until the complete chain has passed the lexical and effect checks.
    pub(crate) fn relink(
        &mut self,
        function: &Value,
        budget: &mut usize,
    ) -> Option<CompiledClosure> {
        use crate::builtins::TRACKED_COMPILED_BUILTINS;
        use crate::jit_runner::{JitCall, invoke_with_adapters};
        *budget = budget.checked_sub(1)?;
        let Value::UserFunc {
            args,
            rest_param,
            body,
            env: Some(scope),
            ..
        } = function
        else {
            return None;
        };
        let scope = scope.borrow();
        let uses = super::script_io::dependencies(args, rest_param.as_ref(), body);
        if uses.writes_free_variable
            || uses.may_save_callback
            || uses.streams_records
            || body.is_empty()
        {
            return None;
        }
        let mut params: Vec<_> = args.iter().cloned().map(Value::Symbol).collect();
        if let Some(rest) = rest_param {
            params.extend([Value::Symbol("&rest".into()), Value::Symbol(rest.clone())]);
        }
        let mut captures = Vec::new();
        let mut values = Vec::new();
        for name in uses.names {
            let value = scope.get(&name)?;
            if TRACKED_COMPILED_BUILTINS
                .iter()
                .any(|(n, original)| name == *n && value == Value::NativeFunc(*original))
            {
                continue;
            }
            if crate::forms::defun::is_codegen_special_form(&name) {
                return None;
            }
            let input = match value {
                Value::NativeFunc(_)
                    if body.iter().all(|v| only_calls(v, &name))
                        && super::ScriptIoBindings::callback_effect(
                            &Default::default(),
                            std::slice::from_ref(&value),
                        )
                        .is_none() =>
                {
                    value
                }
                Value::Compiled(ref f) if body.iter().all(|v| only_calls(v, &name)) => {
                    let original = f.1.as_ref()?.recover(f).ok()?;
                    Value::Compiled(self.relink(&original, budget)?)
                }
                Value::UserFunc {
                    jit_code, ref env, ..
                } if body.iter().all(|v| only_calls(v, &name)) => {
                    let original =
                        jit_code.and_then(|code| env.as_ref()?.borrow().live.original(code));
                    Value::Compiled(self.relink(original.as_ref().unwrap_or(&value), budget)?)
                }
                Value::Integer(_)
                | Value::Float(_)
                | Value::String(_)
                | Value::Bool(_)
                | Value::Keyword(_)
                | Value::Nil => value,
                _ => return None,
            };
            captures.push(name);
            values.push(input);
        }
        if captures.len() > crate::jit_runner::DIRECT_SLOTS {
            return None;
        }
        let mut lambda = vec![Value::Symbol("lambda".into()), Value::list(params)];
        lambda.extend_from_slice(body);
        let expr = Value::list(lambda);
        let key = Value::list(vec![
            Value::Symbol("lambda".into()),
            Value::list(captures.iter().cloned().map(Value::Symbol).collect()),
            expr.clone(),
        ]);
        if !crate::forms::defun::can_compile_adapter(&self.jit, &scope, &key) {
            return None;
        }
        let code = if let Some(code) = self.relinks.get(&key) {
            *code
        } else {
            let name = self.jit.fresh_name();
            let code = self.jit.compile(&name, &captures, &[expr]).ok()? as usize;
            self.relinks.insert(key, code);
            code
        };
        if self.jit.requires_cooperation(code, &[])
            || self.jit.binding_fallback(code, &scope).is_some()
        {
            return None;
        }
        // SAFETY: the cache key includes the exact fixed capture list.
        let result = unsafe {
            invoke_with_adapters(code as *const u8, values.len(), false, &values, None, None)
        };
        match result {
            JitCall::Returned(Value::Compiled(f)) => Some(f),
            _ => None,
        }
    }
}
