//! Recover the lexical definition of a function crossing the JIT boundary.
//! Machine addresses are identities, never substitutes for current bindings.
mod cycles;
use super::{CallContext, JIT};
use crate::ast::{CompiledClosure, Value};
use crate::codegen::context::ClosureForm;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
pub(crate) use cycles::Candidates;
use dlisp_runtime::{
    gc::{Root, TraceMarker, WeakLink},
    value::DlispValue,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicPtr, Ordering};

type Scope = Rc<RefCell<Environment>>;

#[derive(Debug)]
pub(crate) struct Guard {
    pub(crate) owner: usize,
    pub(crate) scope: Weak<RefCell<Environment>>,
    entry: usize,
    form: Vec<Value>,
    captures: Vec<(String, bool)>,
}

// bind_local allocates one traced, pointer-sized word per mutable binding.
// A recovered evaluator scope owns the same word as the generated code.
#[derive(Clone, Debug)]
pub(crate) struct SharedSlot {
    root: Root,
    owner: LiveBindings,
}

impl CompiledClosure {
    pub(crate) fn cell_slot(&self) -> Option<*mut AtomicPtr<DlispValue>> {
        // SAFETY: the rooted closure was checked by the decoder. Only the
        // runtime cell entry has an environment with this exact layout.
        let data = unsafe { &*(*self.0.ptr()).payload.closure_val };
        dlisp_runtime::builtin_values::local_cell_slot(data)
    }

    pub(crate) fn pending_cell(&self) -> bool {
        self.cell_slot().is_some_and(|slot| {
            // SAFETY: the closure roots its slot and the slot traces its value.
            unsafe { (*(*slot).load(Ordering::Acquire)).type_ == TraceMarker::TAG }
        })
    }

    pub(crate) fn shared_cell(&self, owner: &LiveBindings) -> Option<SharedSlot> {
        let slot = self.cell_slot()?;
        Some(SharedSlot {
            // SAFETY: a cell slot is a separate traced allocation.
            root: unsafe { Root::new(slot.cast()) },
            owner: owner.clone(),
        })
    }
}

impl SharedSlot {
    fn slot(&self) -> &AtomicPtr<DlispValue> {
        // SAFETY: constructed only for a shared capture in a checked layout.
        // The root pins the aligned word for the lifetime of the reference.
        unsafe { &*self.root.ptr().cast() }
    }

    pub(crate) fn read(&self, scope: &Environment) -> Option<Value> {
        let ptr = self.slot().load(Ordering::Acquire);
        // A compiled setq can replace a pending marker before the next GC.
        if let Some(value) = self
            .owner
            .0
            .borrow()
            .pending_value(self.root.address(), ptr)
        {
            return Some(value.clone());
        }
        // SAFETY: the root keeps the slot and its traced value alive.
        unsafe { crate::jit_runner::decode_global(ptr, scope) }
    }

    pub(crate) fn write(&self, value: &Value) {
        let raw = unsafe { crate::jit_runner::value_to_runtime(value) };
        let mut registry = self.owner.0.borrow_mut();
        let key = self.root.address();
        if let Some(ptr) = raw {
            self.slot().store(ptr, Ordering::Release);
            registry.pending.remove(&key);
        } else {
            // An evaluator-only value must remain visible to all siblings.
            // Only the slot itself determines liveness, including siblings
            // still in the GC heap that have never crossed into Rust.
            // The marker carries GC edges during cycle collection.
            let (marker, pending) = TraceMarker::allocate();
            // SAFETY: bind_local allocates each shared word separately.
            let slot = unsafe { WeakLink::new(&self.root) };
            registry.pending.insert(
                key,
                Pending {
                    slot,
                    marker,
                    address: pending.address(),
                    value: value.clone(),
                },
            );
            self.slot().store(pending.ptr(), Ordering::Release);
        }
    }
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
        // f roots the array and all values or shared slots it references.
        let data = unsafe { &*(*f.0.ptr()).payload.closure_val };
        if data.func_ptr as usize != self.entry || data.env.is_null() {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts(data.env.cast(), self.captures.len()) })
    }

    pub(crate) fn stable_captures(&self, f: &CompiledClosure) -> bool {
        use dlisp_runtime::value::ValueType;
        if self.scope.upgrade().is_none() {
            return false;
        }
        self.cells(f).is_some_and(|cells| {
            cells
                .iter()
                .zip(&self.captures)
                .all(|(&slot, (_, shared))| {
                    // SAFETY: the exact lambda entry selects the layout. Only
                    // shared captures add a level of atomic indirection.
                    let ptr = if *shared {
                        if slot.is_null() {
                            return false;
                        }
                        unsafe { &*slot.cast::<AtomicPtr<DlispValue>>() }.load(Ordering::Acquire)
                    } else {
                        slot
                    };
                    !ptr.is_null()
                        && matches!(
                            unsafe { (*ptr).type_ },
                            ValueType::Int
                                | ValueType::Float
                                | ValueType::Bool
                                | ValueType::Nil
                                | ValueType::String
                                | ValueType::Symbol
                                | ValueType::Keyword
                                // Capture the handle itself. Its contents are
                                // read at call time, never frozen in the guard.
                                | ValueType::Atom
                        )
                })
        })
    }

    pub(crate) fn valid(&self, f: &CompiledClosure, jit: &JIT, retained: bool) -> bool {
        (jit.live(self.owner) || jit.guarded_atom(self.owner))
            && (!retained || jit.stable_registry_callback(self.owner))
            && self.stable_captures(f)
            && self.scope.upgrade().is_some_and(|scope| {
                jit.check_bindings(self.owner, &scope.borrow(), retained, &[])
                    .is_none()
            })
    }

    // Called only before entering the closure. Recover captures
    // from this instance, never from a previous invocation of the factory.
    pub(crate) fn recover(&self, f: &CompiledClosure) -> Result<Value, EvalFailure> {
        let parent = self
            .scope
            .upgrade()
            .ok_or("missing closure scope".to_owned())?;
        let mut local = Environment::new(Some(parent.clone()));
        let cells = self.cells(f).ok_or("invalid closure layout".to_owned())?;
        for ((name, shared), &cell) in self.captures.iter().zip(cells) {
            // SAFETY: cells is borrowed from the rooted closure above.
            if *shared {
                if cell.is_null() {
                    return Err("missing shared capture".to_owned().into());
                }
                let slot = SharedSlot {
                    root: unsafe { Root::new(cell) },
                    owner: parent.borrow().live.clone(),
                };
                local.live.0.borrow_mut().shared.insert(name.clone(), slot);
                local.set(name.clone(), Value::Nil);
            } else {
                let value = unsafe { crate::jit_runner::decode_global(cell, &parent.borrow()) }
                    .ok_or("unsupported closure capture".to_owned())?;
                local.set(name.clone(), value);
            }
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
    library_lambdas: HashMap<usize, Rc<Guard>>,
    shared: HashMap<String, SharedSlot>,
    pending: HashMap<u64, Pending>,
}

#[derive(Debug)]
struct Pending {
    slot: WeakLink,
    marker: TraceMarker,
    address: u64,
    value: Value,
}

impl Pending {
    fn alive(&self) -> bool {
        self.slot.is_alive() && self.marker.alive()
    }
}

impl Registry {
    fn pending_value(&self, key: u64, current: *mut DlispValue) -> Option<&Value> {
        let entry = self.pending.get(&key)?;
        (entry.address == current as u64 && entry.alive()).then_some(&entry.value)
    }
}

impl Environment {
    // A registered method and the evaluator must observe the same local
    // after either side writes it. Adopt the fresh factory's traced slot
    // in the defining frame, keeping pending evaluator values at the root.
    fn share_local(&self, name: &str, root: Root) -> Option<()> {
        let parent = self.parent.as_ref()?.borrow();
        if !self.values.contains_key(name) {
            return parent.share_local(name, root);
        }
        let owner = parent.root_live();
        self.live
            .0
            .borrow_mut()
            .shared
            .insert(name.to_owned(), SharedSlot { root, owner });
        Some(())
    }

    fn root_live(&self) -> LiveBindings {
        match &self.parent {
            Some(parent) => parent.borrow().root_live(),
            None => self.live.clone(),
        }
    }

    fn shared_binding(&self, name: &str) -> Option<SharedSlot> {
        if self.values.contains_key(name) {
            self.live.shared(name)
        } else {
            self.parent.as_ref()?.borrow().shared_binding(name)
        }
    }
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
    pub(crate) fn shared(&self, name: &str) -> Option<SharedSlot> {
        self.0.borrow().shared.get(name).cloned()
    }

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
    // Library callbacks normally remain native. Only recover an evaluator
    // body if argument conversion failed before any code was executed.
    pub(crate) fn library_lambda(&self, f: &CompiledClosure) -> Option<Rc<Guard>> {
        // SAFETY: f roots a decoded Closure and its immutable entry.
        let entry = unsafe { (*(*f.0.ptr()).payload.closure_val).func_ptr } as usize;
        self.live
            .0
            .borrow()
            .library_lambdas
            .get(&entry)
            .cloned()
            .or_else(|| self.parent.as_ref()?.borrow().library_lambda(f))
    }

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

fn tail_expression(body: &[Value]) -> Option<&Value> {
    let mut result = body.last();
    while let Some(Value::List(items)) = result
        && matches!(items.first(), Some(Value::Symbol(op)) if matches!(op.as_str(), "let" | "let*" | "do" | "progn"))
    {
        result = items.last();
    }
    result
}

// A function obtained by deref may be a writer. Checking arguments
// at the bridge is sufficient only when every generated lambda is
// returned directly, never passed to that writer inside the factory.
fn returns_all_lambdas(def: &Value, forms: &[ClosureForm]) -> bool {
    let Value::UserFunc { body, .. } = def else {
        return false;
    };
    if forms.is_empty() || forms.iter().any(|f| !f.nested.is_empty()) {
        return false;
    }
    let result = tail_expression(body);
    let returned = match result {
        Some(Value::Vector(xs)) => xs.as_slice(),
        Some(expr) => std::slice::from_ref(expr),
        None => return false,
    };
    let lambdas = returned.iter().filter_map(|expr| match expr {
        Value::List(xs) if matches!(xs.first(), Some(Value::Symbol(op)) if op == "lambda") => {
            Some(xs.as_slice())
        }
        _ => None,
    });
    lambdas.eq(forms.iter().map(|f| f.form.as_slice()))
}

impl JIT {
    pub(super) fn is_imported_function(&self, scope: &Environment, name: &str) -> bool {
        !scope.has_local_binding(name)
            && scope.with_imports(|imports| imports.published.contains(name))
            && matches!(scope.get(name), Some(Value::UserFunc { jit_code: Some(code), .. })
                if self.has_compiled_binding(name, code) && !self.stores_in_registry(code))
    }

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
        let library = self.is_loading_library();
        if env.parent.is_some()
            || env.compilation_sources.is_some()
            || (!library && env.has_loaded_module("clojure"))
        {
            return;
        }
        if !library {
            env.live.remember(code, def, scope);
            if !self.can_enter(code, CallContext::Direct) {
                return;
            }
        }
        let direct_lambdas = returns_all_lambdas(def, &forms);
        let mut guards = Vec::new();
        while let Some(ClosureForm {
            entry,
            form,
            captures,
            lexical,
            nested,
            ..
        }) = forms.pop()
        {
            if library {
                // A transducer factory returns a new reducing function.
                // Its evaluator instance can own all newly allocated state.
                // Never recover a writer into an existing compiled registry:
                // its siblings cannot read evaluator-only method bodies.
                if captures.iter().any(|(_, shared)| *shared)
                    || !matches!(tail_expression(&form[2..]), Some(Value::List(xs))
                        if matches!(xs.first(), Some(Value::Symbol(op)) if op == "lambda"))
                {
                    continue;
                }
            } else {
                if !lexical {
                    return;
                }
                forms.extend(nested);
            }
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
        if library {
            env.live.0.borrow_mut().library_lambdas.extend(guards);
            return;
        }
        env.live.0.borrow_mut().lambdas.extend(guards);
        self.script_io_bindings.mark_live(code, direct_lambdas);
    }
}

pub(super) fn scalar(v: &Value) -> bool {
    matches!(
        v,
        Value::Integer(_)
            | Value::Float(_)
            | Value::String(_)
            | Value::Keyword(_)
            | Value::Bool(_)
            | Value::Nil
    )
}

// An adapter is private to one invocation. Neither a return value nor an
// argument to another function may expose its identity. A collection of
// adapters is valid only as the source of a lookup in callee position.
struct CalleeUse<'a> {
    name: &'a str,
    collection: bool,
    scope: &'a Environment,
    params: &'a [String],
    rest: Option<&'a String>,
}

impl CalleeUse<'_> {
    fn head(&self, expr: &Value) -> bool {
        if !self.collection {
            return matches!(expr, Value::Symbol(s) if s == self.name);
        }
        let Value::List(items) = expr else {
            return false;
        };
        let [Value::Symbol(op), Value::Symbol(name), args @ ..] = items.as_slice() else {
            return false;
        };
        if name != self.name
            || self.params.contains(op)
            || self.rest == Some(op)
            || !matches!(
                (op.as_str(), args.len()),
                ("nth" | "get", 1) | ("first" | "last", 0)
            )
        {
            return false;
        }
        crate::builtins::TRACKED_COMPILED_BUILTINS
            .iter()
            .any(|(n, original)| op == n && self.scope.get(n) == Some(Value::NativeFunc(*original)))
            && args.iter().all(|v| self.check(v))
    }

    fn check(&self, expr: &Value) -> bool {
        match expr {
            Value::Symbol(s) => s != self.name,
            Value::List(items) => {
                if let Some(Value::Symbol(op)) = items.first() {
                    // A list in a binding or clause position is not a call.
                    if op == "cond" {
                        return items[1..].iter().all(|clause| {
                            matches!(clause, Value::List(exprs) if exprs.iter().all(|v| self.check(v)))
                        });
                    }
                    if op == "apply" && items.len() >= 3 && self.head(&items[1]) {
                        return items[2..].iter().all(|v| self.check(v));
                    }
                    if crate::forms::defun::is_codegen_special_form(op)
                        && !matches!(
                            op.as_str(),
                            "if" | "do"
                                | "progn"
                                | "and"
                                | "or"
                                | "when"
                                | "unless"
                                | "while"
                                | "setq"
                        )
                    {
                        return false;
                    }
                }
                let skip = usize::from(items.first().is_some_and(|v| self.head(v)));
                items[skip..].iter().all(|v| self.check(v))
            }
            Value::Vector(items) => items.iter().all(|v| self.check(v)),
            Value::Map(_) | Value::MapLiteral(_) => expr
                .map_entries()
                .all(|(k, v)| self.check(k) && self.check(v)),
            _ => true,
        }
    }
}

// The layout belongs to this exact factory entry. The captured values
// themselves are never cached, including pointers to mutable variables.
pub(crate) struct Factory {
    code: usize,
    entry: usize,
    shared: Vec<(usize, String)>,
}

impl Factory {
    fn instantiate(
        &self,
        values: &[Value],
        scope: &Environment,
        persistent: bool,
    ) -> Option<CompiledClosure> {
        use crate::jit_runner::{JitCall, invoke_with_adapters};
        // SAFETY: the cache key includes the exact fixed capture list.
        let result = unsafe {
            invoke_with_adapters(
                self.code as *const u8,
                values.len(),
                false,
                values,
                None,
                None,
            )
        };
        let JitCall::Returned(Value::Compiled(f)) = result else {
            return None;
        };
        if !self.shared.is_empty() {
            // SAFETY: the factory only creates a fresh lambda. Its private
            // capture array has not been published or invoked. Check the
            // actual entry and patch only fields emitted as slot pointers.
            let data = unsafe { &*(*f.0.ptr()).payload.closure_val };
            if data.func_ptr as usize != self.entry || data.env.is_null() {
                return None;
            }
            for (index, name) in &self.shared {
                // SAFETY: the exact entry and the compiler's shared capture
                // layout above identify a traced pointer to a mutable cell.
                let cell = unsafe { data.env.cast::<*mut DlispValue>().add(*index) };
                if let Some(slot) = scope.shared_binding(name) {
                    unsafe { cell.write(slot.root.ptr()) };
                } else if persistent {
                    scope.share_local(name, unsafe { Root::new(cell.read()) })?;
                } else {
                    return None;
                }
            }
        }
        Some(f)
    }
}

impl crate::interpreter::Interpreter {
    fn target(&mut self, value: &Value, budget: &mut usize) -> Option<Value> {
        match value {
            Value::NativeFunc(_)
                if super::ScriptIoBindings::callback_effect(
                    &Default::default(),
                    std::slice::from_ref(value),
                )
                .is_none() =>
            {
                Some(value.clone())
            }
            Value::Compiled(f) => {
                let original = f.1.as_ref()?.recover(f).ok()?;
                Some(Value::Compiled(self.relink(&original, budget)?))
            }
            Value::UserFunc {
                jit_code,
                env: Some(owner),
                ..
            } => {
                let original = jit_code.and_then(|code| owner.borrow().live.original(code));
                Some(Value::Compiled(
                    self.relink(original.as_ref().unwrap_or(value), budget)?,
                ))
            }
            _ if scalar(value) => Some(value.clone()),
            _ => None,
        }
    }

    fn relink_input(
        &mut self,
        function: &Value,
        name: &str,
        value: &Value,
        budget: &mut usize,
    ) -> Option<Value> {
        if scalar(value) {
            return Some(value.clone());
        }
        let Value::UserFunc {
            env: Some(owner),
            args,
            rest_param,
            body,
            ..
        } = function
        else {
            return None;
        };
        let usage = CalleeUse {
            name,
            scope: &owner.borrow(),
            params: args,
            rest: rest_param.as_ref(),
            collection: matches!(value, Value::Vector(_) | Value::List(_) | Value::Map(_)),
        };
        if !body.iter().all(|v| usage.check(v)) {
            return None;
        }
        match value {
            Value::Vector(xs) | Value::List(xs) => {
                let items = xs
                    .iter()
                    .map(|v| self.target(v, budget))
                    .collect::<Option<Vec<_>>>()?;
                Some(if matches!(value, Value::Vector(_)) {
                    Value::vector(items)
                } else {
                    Value::list(items)
                })
            }
            Value::Map(map) => {
                let mut linked = imbl::HashMap::new();
                for (k, v) in map {
                    if !scalar(k) {
                        return None;
                    }
                    linked.insert(k.clone(), self.target(v, budget)?);
                }
                Some(Value::Map(linked))
            }
            _ => self.target(value, budget),
        }
    }

    pub(crate) fn relink_call(
        &mut self,
        function: &Value,
        args: &[Value],
    ) -> Option<(CompiledClosure, Vec<Value>)> {
        let Value::UserFunc { args: params, .. } = function else {
            return None;
        };
        let mut budget = 16;
        let mut inputs = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            inputs.push(if scalar(arg) {
                arg.clone()
            } else {
                self.relink_input(function, params.get(i)?, arg, &mut budget)?
            });
        }
        Some((self.relink(function, &mut budget)?, inputs))
    }

    /// Build a short-lived closure over the current callees. Cache the
    /// factory by syntax, never the captured targets. No user body runs
    /// until the complete chain has passed the lexical and effect checks.
    fn relink(&mut self, function: &Value, budget: &mut usize) -> Option<CompiledClosure> {
        self.link_callback(function, budget, false)
    }

    pub(crate) fn registry_callback(&mut self, function: &Value) -> Option<CompiledClosure> {
        if let Value::UserFunc {
            jit_code: Some(code),
            env: Some(scope),
            ..
        } = function
            && self.jit.stable_registry_callback(*code)
            && self
                .jit
                .check_bindings(*code, &scope.borrow(), true, &[])
                .is_none()
        {
            return self.jit.wide_adapter(*code);
        }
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
        let mut names = super::script_io::dependencies(args, rest_param.as_ref(), body).names;
        names.retain(|name| !scope.borrow().has_local_binding(name));
        let mut root = scope.clone();
        while let Some(parent) = {
            let scope = root.borrow();
            scope.parent.clone()
        } {
            root = parent;
        }
        self.publish_callback_names(names, &root).ok()?;
        self.link_callback(function, &mut 1, true)
    }

    fn link_callback(
        &mut self,
        function: &Value,
        budget: &mut usize,
        persistent: bool,
    ) -> Option<CompiledClosure> {
        use crate::builtins::TRACKED_COMPILED_BUILTINS;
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
        if !persistent && uses.writes_free_variable {
            let mut locals = args.clone();
            locals.extend(
                uses.names
                    .iter()
                    .filter(|n| scope.shared_binding(n).is_some())
                    .cloned(),
            );
            if super::script_io::dependencies(&locals, rest_param.as_ref(), body)
                .writes_free_variable
            {
                return None;
            }
        }
        // A throw can escape a temporary bridge. A retained callback has
        // no temporary captures, but still cannot create nested closures.
        if uses.creates_closure
            || (!persistent && uses.may_save_callback)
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
        let mut factory_body = Vec::new();
        for name in uses.names {
            let value = scope.get(&name)?;
            let shared = scope.shared_binding(&name);
            if persistent {
                // A retained callback may never capture the current value of
                // a replaceable name. Globals use their actual JIT slots.
                if self.jit.has_global(&name, &scope) {
                    continue;
                }
                // Unlike ordinary globals, imported functions are immutable.
                // Keep the direct edge visible to the effect checker.
                if self.jit.is_imported_function(&scope, &name) {
                    continue;
                }
                if !scope.has_local_binding(&name) || !scalar(&value) {
                    return None;
                }
            } else if shared.is_none()
                && TRACKED_COMPILED_BUILTINS
                    .iter()
                    .any(|(n, original)| name == *n && value == Value::NativeFunc(*original))
            {
                continue;
            }
            if crate::forms::defun::is_codegen_special_form(&name) {
                return None;
            }
            if persistent || shared.is_some() {
                if !scalar(&value)
                    || shared.is_some_and(|slot| {
                        slot.owner
                            .0
                            .borrow()
                            .pending_value(slot.root.address(), slot.slot().load(Ordering::Acquire))
                            .is_some()
                    })
                {
                    return None;
                }
                // Make even a read-only sibling capture a slot. This
                // assignment only touches the factory's fresh parameter.
                factory_body.push(Value::list(vec![
                    Value::Symbol("setq".into()),
                    Value::Symbol(name.clone()),
                    Value::Symbol(name.clone()),
                ]));
            }
            let input = self.relink_input(function, &name, &value, budget)?;
            captures.push(name);
            values.push(input);
        }
        if captures.len() > crate::jit_runner::DIRECT_SLOTS {
            return None;
        }
        let mut lambda = vec![Value::Symbol("lambda".into()), Value::list(params)];
        lambda.extend_from_slice(body);
        let expr = Value::list(lambda);
        factory_body.push(expr);
        let mut syntax = vec![
            Value::Symbol("lambda".into()),
            Value::list(captures.iter().cloned().map(Value::Symbol).collect()),
        ];
        syntax.extend_from_slice(&factory_body);
        let syntax = Value::list(syntax);
        if !crate::forms::defun::can_compile_adapter(&self.jit, &scope, &syntax, persistent) {
            return None;
        }
        // A temporary factory may have been built before the live global
        // slots existed. Never reuse its direct links for a saved method.
        let key = (persistent, syntax);
        if !self.relinks.contains_key(&key) {
            let name = self.jit.fresh_name();
            let (code, mut forms) = self
                .jit
                .compile_definition(&name, &captures, None, &factory_body)
                .ok()?;
            let form = forms.pop()?;
            let entry = self.jit.module.get_finalized_function(form.entry) as usize;
            let mut shared = Vec::new();
            if !persistent && !form.lexical {
                return None;
            }
            for (index, (name, is_shared)) in form.captures.into_iter().enumerate() {
                // Only factory parameters need mutable cells. An immutable
                // imported function is captured directly by the lambda.
                let needs_slot = if persistent {
                    captures.contains(&name)
                } else {
                    scope.shared_binding(&name).is_some()
                };
                if is_shared != needs_slot {
                    return None;
                }
                if is_shared {
                    shared.push((index, name));
                }
            }
            if persistent {
                self.jit.script_io_bindings.mark_live(code as usize, false);
            }
            self.relinks.insert(
                key.clone(),
                Factory {
                    code: code as usize,
                    entry,
                    shared,
                },
            );
        }
        let factory = self.relinks.get(&key)?;
        if !self.jit.can_enter(factory.code, CallContext::Adapter)
            || self
                .jit
                .check_bindings(factory.code, &scope, persistent, &[])
                .is_some()
        {
            return None;
        }
        factory.instantiate(&values, &scope, persistent)
    }
}
