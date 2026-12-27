//! Interpreter/JIT bindings for the opt-in closure bridge.
use super::JIT;
use crate::ast::Value;
use crate::environment::Environment;

use dlisp_runtime::gc::Root;
use dlisp_runtime::value::DlispValue;
use std::sync::atomic::{AtomicPtr, Ordering};

// Environment and generated code share one mutable word. Keep the
// evaluator's original value (e.g. a named function) until JIT code writes
// a replacement. Rooting the original also prevents address reuse.
#[derive(Clone, Debug)]
pub(crate) struct Global {
    slot: &'static AtomicPtr<DlispValue>,
    original: Root,
}

impl PartialEq for Global {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.slot, other.slot)
    }
}

impl Global {
    pub(crate) fn read(&self, env: &Environment) -> Option<Value> {
        let ptr = self.slot.load(Ordering::Acquire);
        if ptr.is_null() || ptr == self.original.ptr() {
            return None;
        }
        unsafe { crate::jit_runner::decode_global(ptr, env) }
    }

    // An already returned closure may still contain the slot address.
    // Never call the old function if the replacement is interpreter-only.
    pub(crate) fn invalidate(&self) {
        self.slot
            .store(dlisp_runtime::dlisp_make_nil(), Ordering::Release);
    }

    pub(crate) fn store(&mut self, value: Root) {
        self.slot.store(value.ptr(), Ordering::Release);
        self.original = value;
    }
}

pub(super) type Slots = std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Slot>>>;

pub(super) fn install_slots(builder: &mut cranelift_jit::JITBuilder) -> Slots {
    let globals = Slots::default();
    let slots = globals.clone();
    builder.symbol_lookup_fn(Box::new(move |symbol| {
        let name = symbol.strip_prefix("dlisp_global_")?;
        Some(slots.lock().ok()?.get(name)?.0.as_ptr().cast())
    }));
    globals
}

pub(super) struct Slot(&'static AtomicPtr<DlispValue>);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.store(std::ptr::null_mut(), Ordering::Release);
    }
}

impl JIT {
    pub(crate) fn declared_slot(&self, name: &str) -> bool {
        self.codegen.global_variables.contains_key(name)
    }

    pub(crate) fn is_user_definition(&self, name: &str, code: usize) -> bool {
        self.script_io_bindings.is_user_definition(name, code)
    }

    pub(crate) fn has_global(&self, name: &str, env: &Environment) -> bool {
        self.codegen.global_variables.contains_key(name)
            && self
                .globals
                .lock()
                .unwrap()
                .get(name)
                .is_some_and(|slot| env.has_slot(name, slot.0))
    }

    pub(crate) fn publish(
        &mut self,
        name: &str,
        root: Root,
        env: &mut Environment,
    ) -> Result<(), String> {
        use cranelift_module::{Linkage, Module};
        // Resolve the global as an external symbol. Its storage must be
        // traced by Boehm and outlive the module's writable data pages.
        let id = self
            .module
            .declare_data(
                &format!("dlisp_global_{name}"),
                Linkage::Import,
                true,
                false,
            )
            .map_err(|e| e.to_string())?;
        self.codegen.global_variables.insert(name.to_owned(), id);
        self.script_io_bindings.globals.insert(name.to_owned());
        let slot = self
            .globals
            .lock()
            .unwrap()
            .entry(name.to_owned())
            .or_insert_with(|| Slot(dlisp_runtime::gc::jit_global_slot()))
            .0;
        slot.store(root.ptr(), Ordering::Release);
        env.globals.insert(
            name.to_owned(),
            Global {
                slot,
                original: root,
            },
        );
        Ok(())
    }

    pub(crate) fn fresh_name(&mut self) -> String {
        let name = format!("#jit-adapter-{}", self.next_adapter);
        self.next_adapter += 1;
        name
    }

    // A callback must resolve a user function by its live binding even if
    // a later defun replaces it. Saved function values keep their old code.
    pub(crate) fn publish_function(
        &mut self,
        name: &str,
        symbol: &str,
        code: usize,
        env: &mut Environment,
    ) -> Result<(), String> {
        if env.parent.is_some()
            || env.compilation_sources.is_some()
            || self.script_io_bindings.loading_library
        {
            return Ok(());
        }
        let wrapper = self.fresh_name();
        let entry = self.compile(&wrapper, &[], &[Value::Symbol(symbol.into())])?;
        let call = unsafe { crate::jit_runner::invoke_jit_function(entry, 0, false, &[]) };
        let crate::jit_runner::JitCall::Returned(Value::Compiled(f)) = call else {
            return Err(format!("failed to adapt {name}"));
        };
        self.adapters.insert(code, f.clone());
        self.publish(name, f.0, env)
    }
}

impl Environment {
    pub(crate) fn has_slot(&self, name: &str, slot: &AtomicPtr<DlispValue>) -> bool {
        if self.values.contains_key(name) {
            self.globals
                .get(name)
                .is_some_and(|g| std::ptr::eq(g.slot, slot))
        } else {
            self.parent
                .as_ref()
                .is_some_and(|p| p.borrow().has_slot(name, slot))
        }
    }
}

impl crate::interpreter::Interpreter {
    pub(crate) fn global_value(&mut self, value: &Value) -> Option<Root> {
        if super::ScriptIoBindings::callback_effect(
            &Default::default(),
            std::slice::from_ref(value),
        )
        .is_some()
        {
            return None;
        }
        let ptr = unsafe { crate::jit_runner::encode_global(self, value) }?;
        Some(unsafe { Root::new(ptr) })
    }

    pub(crate) fn expression(
        &mut self,
        expr: &Value,
        env: &Environment,
    ) -> Option<crate::jit_runner::JitCall> {
        if !crate::forms::defun::can_compile_adapter(&self.jit, env, expr) {
            return None;
        }
        // Reuse the machine code, never the cells of a previous invocation.
        let code = if let Some((name, code)) = self.factories.get(expr)
            && self.jit.has_compiled_binding(name, *code)
        {
            *code as *const u8
        } else {
            let name = self.jit.fresh_name();
            let code = self
                .jit
                .compile(&name, &[], std::slice::from_ref(expr))
                .ok()?;
            self.factories.insert(expr.clone(), (name, code as usize));
            code
        };
        if self.jit.binding_fallback(code as usize, env).is_some()
            || self.jit.requires_cooperation(code as usize, &[])
        {
            return None;
        }
        Some(unsafe { crate::jit_runner::invoke_jit_function(code, 0, false, &[]) })
    }

    /// Materialize a function using exactly the same arity adapter as a
    /// function in value position inside a compiled body.
    pub(crate) fn callable(&mut self, value: &Value) -> Option<Value> {
        let Value::UserFunc {
            jit_code,
            args,
            rest_param,
            body,
            env: Some(scope),
        } = value
        else {
            return None;
        };
        let scope = scope.borrow();
        let expr = if let Some(code) = jit_code {
            if self.jit.binding_fallback(*code, &scope).is_some()
                || self.jit.requires_cooperation(*code, &[])
            {
                return None;
            }
            if let Some(f) = self.jit.adapters.get(code) {
                return Some(Value::Compiled(f.clone()));
            }
            let name = self.jit.script_io_bindings.name(*code)?;
            if !matches!(scope.get(name), Some(Value::UserFunc {jit_code: Some(actual), ..}) if actual == *code)
            {
                return None;
            }
            Value::Symbol(name.to_owned())
        } else {
            let mut params: Vec<_> = args.iter().cloned().map(Value::Symbol).collect();
            if let Some(rest) = rest_param {
                params.extend([Value::Symbol("&rest".into()), Value::Symbol(rest.clone())]);
            }
            let mut items = vec![Value::Symbol("lambda".into()), Value::list(params)];
            items.extend_from_slice(body);
            Value::list(items)
        };
        let body = std::slice::from_ref(&expr);
        // Never snapshot a lexical variable. The evaluator owns those
        // bindings and a compiled copy could lose a subsequent setq.
        for name in crate::codegen::forms::binding_uses::free_variables(body, &[]) {
            if scope.has_local_binding(&name) {
                return None;
            }
        }
        let crate::jit_runner::JitCall::Returned(f) = self.expression(&expr, &scope)? else {
            return None;
        };
        if let (Some(code), Value::Compiled(f)) = (jit_code, &f) {
            self.jit.adapters.insert(*code, f.clone());
        }
        Some(f)
    }
}
