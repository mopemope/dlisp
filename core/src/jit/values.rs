//! Interpreter/JIT bindings for the closure bridge.
use super::{CallContext, JIT};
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
    original: Option<Root>,
    linked: Option<usize>,
}

impl PartialEq for Global {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.slot, other.slot)
    }
}

impl Global {
    // The evaluator retains the original function identity. A compiled
    // reader checks the dependencies of the actual entry held in the slot.
    pub(super) fn linked_code(&self) -> Option<usize> {
        let code = self.linked?;
        (self.slot.load(Ordering::Acquire) == self.original.as_ref()?.ptr()).then_some(code)
    }

    pub(crate) fn read(&self, env: &Environment) -> Option<Value> {
        let ptr = self.slot.load(Ordering::Acquire);
        if ptr.is_null() || self.original.as_ref().is_some_and(|v| ptr == v.ptr()) {
            return None;
        }
        unsafe { crate::jit_runner::decode_global(ptr, env) }
    }

    // An already returned closure may still contain the slot address.
    // Never call the old function if the replacement is interpreter-only.
    pub(crate) fn active(&self) -> bool {
        !self.slot.load(Ordering::Acquire).is_null()
    }

    pub(crate) fn invalidate(&mut self) {
        self.original = None;
        self.slot.store(std::ptr::null_mut(), Ordering::Release);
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
        self.script_io_bindings.user_code(name) == Some(code)
    }

    pub(crate) fn prepare_redefinition(
        &mut self,
        name: &str,
        env: &mut Environment,
    ) -> Result<(), String> {
        if !self.declared_slot(name)
            && let Some(code) = self.script_io_bindings.user_code(name)
        {
            self.publish_function(name, name, code, env)?;
        }
        Ok(())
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
        self.bind_slot(name, root, env);
        env.pending_jit.slot_changed(name);
        Ok(())
    }

    // A method can capture this slot without changing how subsequent
    // functions lower the builtin or track its effects.
    fn bind_slot(
        &self,
        name: &str,
        root: Root,
        env: &mut Environment,
    ) -> &'static AtomicPtr<DlispValue> {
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
                original: Some(root),
                linked: None,
            },
        );
        slot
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
        let f = self.function_adapter(symbol, code)?;
        self.publish(name, f.0, env)
    }

    pub(crate) fn wide_adapter(&mut self, code: usize) -> Option<crate::ast::CompiledClosure> {
        if let Some(f) = self.adapters.get(&code) {
            return Some(crate::ast::CompiledClosure(f.clone(), None));
        }
        let symbol = self.script_io_bindings.name(code)?.to_owned();
        self.function_adapter(&symbol, code).ok()
    }

    fn function_adapter(
        &mut self,
        symbol: &str,
        code: usize,
    ) -> Result<crate::ast::CompiledClosure, String> {
        let wrapper = self.fresh_name();
        let entry = self.compile(&wrapper, &[], &[Value::Symbol(symbol.into())])?;
        let call = unsafe { crate::jit_runner::invoke_jit_function(entry, 0, false, &[]) };
        let crate::jit_runner::JitCall::Returned(Value::Compiled(f)) = call else {
            return Err(format!("failed to adapt {symbol}"));
        };
        self.adapters.insert(code, f.0.clone());
        Ok(f)
    }
}

impl Environment {
    pub(super) fn linked_code(&self, name: &str) -> Option<usize> {
        if self.values.contains_key(name) {
            self.globals.get(name)?.linked_code()
        } else {
            self.parent.as_ref()?.borrow().linked_code(name)
        }
    }

    pub(crate) fn has_slot(&self, name: &str, slot: &AtomicPtr<DlispValue>) -> bool {
        if self.values.contains_key(name) {
            self.globals
                .get(name)
                .is_some_and(|g| g.active() && std::ptr::eq(g.slot, slot))
        } else {
            self.parent
                .as_ref()
                .is_some_and(|p| p.borrow().has_slot(name, slot))
        }
    }
}

impl crate::interpreter::Interpreter {
    fn prepare_retained_helper(
        &mut self,
        name: &str,
        value: &Value,
        root: &std::rc::Rc<std::cell::RefCell<Environment>>,
        depth: usize,
    ) -> Option<()> {
        if let Value::UserFunc {
            args,
            rest_param,
            body,
            jit_code: Some(code),
            env: Some(scope),
        } = value
            && std::rc::Rc::ptr_eq(scope, root)
            && root.borrow().linked_code(name).is_none()
        {
            let callees = self.jit.script_io_bindings.retained_callees(*code);
            if let Some(callees) = &callees {
                // A global can itself be an adapter with direct builtin
                // links. Check its dependencies even when this edge is live.
                let depth = depth.checked_sub(1)?;
                for callee in callees {
                    let function = root.borrow().get(callee)?;
                    self.prepare_retained_helper(callee, &function, root, depth)?;
                }
            }
            if callees.is_some() && !self.jit.stable_registry_callback(*code) {
                let (f, linked) =
                    self.link_registry_helper(args, rest_param.as_ref(), body, root)?;
                self.jit.publish(name, f, &mut root.borrow_mut()).ok()?;
                root.borrow_mut().globals.get_mut(name)?.linked = Some(linked);
            } else if !root.borrow().published(name) {
                // Library functions usually have a direct entry only.
                // Publish it once so defun can retarget it on redefinition.
                if !self.jit.has_compiled_binding(name, *code)
                    || !self.jit.can_enter(*code, CallContext::Adapter)
                {
                    return None;
                }
                let f = self.jit.wide_adapter(*code)?;
                self.jit.publish(name, f.0, &mut root.borrow_mut()).ok()?;
            }
        }
        Some(())
    }

    pub(super) fn link_atom_callback(
        &mut self,
        function: &Value,
        scope: &std::rc::Rc<std::cell::RefCell<Environment>>,
    ) -> Option<(Root, usize)> {
        let Value::UserFunc {
            args,
            rest_param,
            body,
            ..
        } = function
        else {
            return None;
        };
        let used = super::script_io::dependencies(args, rest_param.as_ref(), body);
        if used.indirect_call
            || used.may_save_callback
            || used.stores_in_registry
            || used.streams_records
        {
            return None;
        }
        for name in used.names {
            let value = scope.borrow().get(&name)?;
            match value {
                Value::UserFunc {
                    jit_code: Some(code),
                    ..
                } => {
                    self.jit.script_io_bindings.retained_callees(code)?;
                    self.prepare_retained_helper(&name, &value, scope, 16)?;
                }
                Value::NativeFunc(_) => {
                    let (builtin, _) = crate::builtins::TRACKED_COMPILED_BUILTINS
                        .iter()
                        .find(|(_, f)| value == Value::NativeFunc(*f))?;
                    if *builtin == "deref" || super::retains_callback(builtin) {
                        return None;
                    }
                }
                _ if super::live::scalar(&value) && self.jit.has_global(&name, &scope.borrow()) => {
                }
                _ => return None,
            }
        }
        self.link_registry_helper(args, rest_param.as_ref(), body, scope)
    }

    pub(super) fn method_operator(
        &mut self,
        name: &str,
        value: &Value,
        root: &std::rc::Rc<std::cell::RefCell<Environment>>,
    ) -> Option<Value> {
        self.prepare_retained_helper(name, value, root, 16)?;
        let mut env = root.borrow_mut();
        // SAFETY: bind_slot uses a GC-traced JIT global. The wrapper loads
        // it on each call, so a later defun can replace the original target.
        unsafe {
            let slot = if let Some(global) = env.globals.get(name) {
                global.slot
            } else if matches!(value, Value::NativeFunc(_)) {
                let root = Root::new(crate::jit_runner::value_to_runtime(value)?);
                self.jit.bind_slot(name, root, &mut env)
            } else {
                return None;
            };
            let op = dlisp_runtime::builtin_values::method::operator(slot, name == "swap!");
            Some(Value::Compiled(crate::ast::CompiledClosure(
                Root::new(op),
                None,
            )))
        }
    }

    pub(crate) fn prepare_globals(
        &mut self,
        definition: &[Value],
        env: &std::cell::RefCell<Environment>,
    ) -> Result<(), String> {
        let [Value::Symbol(_), rest @ ..] = definition else {
            return Ok(());
        };
        self.prepare_callback_globals(rest, env)
    }

    pub(crate) fn prepare_callback_globals(
        &mut self,
        definition: &[Value],
        env: &std::cell::RefCell<Environment>,
    ) -> Result<(), String> {
        let [Value::List(params), body @ ..] = definition else {
            return Ok(());
        };
        let registry = env.borrow().imports.registry_writers;
        if self.jit.is_loading_library()
            || (!registry && env.borrow().jit_variables.is_empty())
            || env.borrow().compilation_sources.is_some()
        {
            return Ok(());
        }
        let mut locals = Vec::new();
        for param in params {
            crate::forms::defun::collect_pattern_names(param, &mut locals);
        }
        self.publish_callback_names(
            crate::codegen::forms::binding_uses::free_variables(body, &locals),
            env,
        )
    }

    pub(super) fn publish_callback_names(
        &mut self,
        names: Vec<String>,
        env: &std::cell::RefCell<Environment>,
    ) -> Result<(), String> {
        let registry = env.borrow().imports.registry_writers;
        for name in names {
            let published = env.borrow().published(&name);
            if !registry && (published || !env.borrow().jit_variables.contains(&name)) {
                continue;
            }
            let value = env.borrow().get(&name);
            if env.borrow().imports.reserved(&name)
                && !(registry && value.as_ref().is_some_and(super::live::scalar))
            {
                continue;
            }
            // A method can call this code long after the bridge has gone.
            // Use the same traced slots as defun, including for
            // builtins, rather than embedding today's target in a lambda.
            if registry
                && let Some(
                    function @ Value::UserFunc {
                        jit_code,
                        args,
                        rest_param,
                        body,
                        env: Some(owner),
                    },
                ) = &value
                && std::ptr::eq(owner.as_ref(), env)
                && let Some(code) =
                    jit_code.or_else(|| owner.borrow().live.anonymous_code(function))
            {
                // Slots published before the import may contain direct links
                // to functions that can be replaced after registration.
                if published && env.borrow().linked_code(&name).is_some() {
                    continue;
                }
                if self.jit.stable_registry_callback(code) {
                    if !published && let Some(f) = self.jit.wide_adapter(code) {
                        self.jit.publish(&name, f.0, &mut env.borrow_mut())?;
                    }
                } else if let Some(linked) =
                    self.link_registry_helper(args, rest_param.as_ref(), body, env)
                {
                    self.jit.publish(&name, linked.0, &mut env.borrow_mut())?;
                    env.borrow_mut().globals.get_mut(&name).unwrap().linked = Some(linked.1);
                }
                continue;
            }
            if !published && let Some(root) = value.as_ref().and_then(|v| self.global_value(v)) {
                self.jit.publish(&name, root, &mut env.borrow_mut())?;
                env.borrow_mut().jit_variables.remove(&name);
            }
        }
        Ok(())
    }

    // A helper compiled before the import (including core functions) may
    // call builtins directly. Recompile leaf helpers with live bindings.
    // Never follow a recursive graph or turn a registry writer into an
    // opaque global, which would hide the storage effect from its callers.
    fn link_registry_helper(
        &mut self,
        args: &[String],
        rest: Option<&String>,
        body: &[Value],
        env: &std::cell::RefCell<Environment>,
    ) -> Option<(Root, usize)> {
        let used = super::script_io::dependencies(args, rest, body);
        if body.is_empty()
            || used.may_save_callback
            || used.stores_in_registry
            || used.streams_records
        {
            return None;
        }
        for name in used.names {
            if self.jit.has_global(&name, &env.borrow()) {
                continue;
            }
            let value = env.borrow().get(&name)?;
            let root = match &value {
                Value::NativeFunc(_) => self.global_value(&value)?,
                Value::UserFunc {
                    jit_code: Some(code),
                    env: Some(owner),
                    ..
                } if std::ptr::eq(owner.as_ref(), env)
                    && self.jit.stable_registry_callback(*code) =>
                {
                    self.jit.wide_adapter(*code)?.0
                }
                _ => return None,
            };
            self.jit.publish(&name, root, &mut env.borrow_mut()).ok()?;
        }
        let name = self.jit.fresh_name();
        let code = self
            .jit
            .compile_with_rest(&name, args, rest.cloned(), body)
            .ok()? as usize;
        if !self.jit.stable_registry_callback(code) {
            return None;
        }
        Some((self.jit.wide_adapter(code)?.0, code))
    }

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

    pub(crate) fn global_callable(&mut self, value: &Value) -> Option<Value> {
        if let Value::UserFunc {
            args,
            rest_param,
            body,
            jit_code,
            env: Some(owner),
        } = value
            && owner.borrow().imports.registry_writers
            && let Some(code) = jit_code.or_else(|| owner.borrow().live.anonymous_code(value))
            && !self.jit.stable_registry_callback(code)
        {
            let (root, _) = self.link_registry_helper(args, rest_param.as_ref(), body, owner)?;
            return Some(Value::Compiled(crate::ast::CompiledClosure(root, None)));
        }
        self.callable(value)
    }

    pub(crate) fn expression(
        &mut self,
        expr: &Value,
        env: &Environment,
    ) -> Option<crate::jit_runner::JitCall> {
        if !crate::forms::defun::can_compile_adapter(&self.jit, env, expr, false) {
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
            || !self.jit.can_enter(code as usize, CallContext::Adapter)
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
        let owner = scope;
        let scope = scope.borrow();
        if jit_code.is_none()
            && let Some(f) = scope.live.stored_callback(value)
        {
            return Some(Value::Compiled(f));
        }
        // The core library can capture its own already compiled functions
        // before the final form has marked the module as loaded.
        let loading_core_function = self.jit.is_loading_library()
            && jit_code
                .is_some_and(|code| self.jit.script_io_bindings.accepts_core_callbacks(code));
        let standalone = !scope.has_loaded_module("core") && !loading_core_function;
        let lambda = || {
            let mut params: Vec<_> = args.iter().cloned().map(Value::Symbol).collect();
            if let Some(rest) = rest_param {
                params.extend([Value::Symbol("&rest".into()), Value::Symbol(rest.clone())]);
            }
            let mut items = vec![Value::Symbol("lambda".into()), Value::list(params)];
            items.extend_from_slice(body);
            Value::list(items)
        };
        if scope.parent.is_none()
            && jit_code.is_none()
            && (!scope.has_loaded_module("clojure") || scope.live.anonymous_code(value).is_some())
        {
            // One root scope and one lambda form denote one evaluator
            // function key. Reuse its compiled entry across calls and slots.
            let code = if let Some(code) = scope.live.anonymous_code(value) {
                code
            } else {
                let uses = super::script_io::dependencies(args, rest_param.as_ref(), body);
                if !crate::forms::defun::can_compile_adapter(&self.jit, &scope, &lambda(), false)
                    || uses.may_save_callback
                    || uses.names.iter().any(|n| {
                        standalone
                            && !matches!(scope.get(n), Some(Value::NativeFunc(_)))
                            && !(scope.imports.registry_writers
                                && (scope.published(n) || self.jit.is_imported_function(&scope, n)))
                    })
                {
                    return None;
                }
                let name = self.jit.fresh_name();
                let code = self
                    .jit
                    .compile_with_rest(&name, args, rest_param.clone(), body)
                    .ok()? as usize;
                scope.live.remember(code, value, owner);
                code
            };
            if self.jit.binding_fallback(code, &scope).is_some()
                || !self.jit.can_enter(code, CallContext::Adapter)
            {
                return None;
            }
            return self.jit.wide_adapter(code).map(Value::Compiled);
        }
        let expr = if let Some(code) = jit_code {
            // A higher-order caller can hand one argument to another.
            // Check both the caller and any function supplied as a value.
            if standalone
                && !self.jit.accepts_temporary_callbacks(*code)
                && !(scope.imports.registry_writers && self.jit.stable_registry_callback(*code))
            {
                return None;
            }
            if self.jit.binding_fallback(*code, &scope).is_some()
                || !self.jit.can_enter(*code, CallContext::Adapter)
            {
                return None;
            }
            if let Some(f) = self.jit.adapters.get(code) {
                return Some(Value::Compiled(crate::ast::CompiledClosure(
                    f.clone(),
                    None,
                )));
            }
            let name = self.jit.script_io_bindings.name(*code)?;
            if !matches!(scope.get(name), Some(Value::UserFunc {jit_code: Some(actual), ..}) if actual == *code)
            {
                return None;
            }
            Value::Symbol(name.to_owned())
        } else {
            if standalone
                && crate::codegen::forms::binding_uses::symbols(body, args).may_save_callback
            {
                return None;
            }
            lambda()
        };
        let body = std::slice::from_ref(&expr);
        // Never snapshot a lexical variable. The evaluator owns those
        // bindings and a compiled copy could miss an iteration update.
        for name in crate::codegen::forms::binding_uses::free_variables(body, &[]) {
            if scope.has_local_binding(&name)
                || (standalone
                    && jit_code.is_none()
                    && !matches!(scope.get(&name), Some(Value::NativeFunc(_))))
            {
                return None;
            }
        }
        let crate::jit_runner::JitCall::Returned(f) = self.expression(&expr, &scope)? else {
            return None;
        };
        if let (Some(code), Value::Compiled(f)) = (jit_code, &f) {
            self.jit.adapters.insert(*code, f.0.clone());
        }
        Some(f)
    }
}
