use crate::ast::Value;
use crate::builtins::TRACKED_COMPILED_BUILTINS;
use crate::codegen::forms::binding_uses::{self, Symbols};
use crate::environment::Environment;
use crate::interpreter::explanation::Fallback;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CallContext {
    Direct,
    Adapter,
    LocalTasks,
}

#[derive(Clone, Default)]
struct Dependencies {
    defined_in_library: bool,
    live: bool,
    // An atom-writing factory may return guarded closures, but must
    // never receive call-local adapters that it could store in a cell.
    guarded_atom: bool,
    // User code can pass a writer obtained via deref or a fresh local
    // cell to an arbitrary caller. Keep that distinct from library state.
    user_deref: bool,
    user_cell: bool,
    library: bool,
    globals: HashSet<String>,
    streams_records: bool,
    lambda_needs_scope: bool,
    may_save_callback: bool,
    spawns: bool,
    stores_in_registry: bool,
    atom_inputs: Vec<usize>,
    module: bool,
    exported: bool,
    touches_globals: bool,
    // Effects propagate to callers, but bindings belong to the callee's scope.
    builtins: HashSet<&'static str>,
    direct_builtins: HashSet<&'static str>,
    functions: HashSet<(String, usize)>,
}

pub(crate) fn retains_callback(name: &str) -> bool {
    matches!(
        name,
        "atom" | "ref" | "local-cell" | "reset!" | "ref-set" | "send" | "send-timeout" | "try-send"
    )
}

impl Dependencies {
    fn writes_atom_argument(&self) -> bool {
        !self.defined_in_library && !self.atom_inputs.is_empty()
    }

    fn user_mutable_callback(&self) -> bool {
        self.user_deref || self.user_cell
    }

    // Persistent callbacks do not get another evaluator preflight. They
    // must read mutable names through live slots, not direct links.
    fn stable_callback(&self, registry: &FunctionBindings) -> bool {
        self.direct_builtins.is_empty()
            // A successful import permanently binds the wrapper to this
            // exact entry. Ordinary direct links could become stale.
            && self.functions.iter().all(|(_, code)| {
                registry.get(code).is_some_and(|callee| callee.exported)
            })
            && !self.stores_in_registry
            && !self.retains_in_runtime()
            && !self.streams_records
    }

    // Mutable runtime handles and spawned tasks cannot restore an
    // evaluator callback from the owning environment's registry.
    fn retains_in_runtime(&self) -> bool {
        // A dereferenced value can itself be reset! or another writer.
        self.spawns
            || self.builtins.contains("deref")
            || self.user_cell
            || self
                .builtins
                .iter()
                .any(|name| *name != "local-cell" && retains_callback(name))
    }

    fn include(&mut self, name: &str, code: usize, nested: &Self) {
        self.functions.insert((name.to_owned(), code));
        self.library |= nested.library;
        self.user_deref |= nested.user_deref;
        self.user_cell |= nested.user_cell;
        self.spawns |= nested.spawns;
        self.touches_globals |= nested.touches_globals;
        self.stores_in_registry |= nested.stores_in_registry;
        // Effects and library use are transitive. Function names must be
        // resolved in the lexical environment of each direct caller.
        self.builtins.extend(&nested.builtins);
        self.streams_records |= nested.streams_records;
    }
}

type FunctionBindings = HashMap<usize, Dependencies>;

/// Code identities are shared by all interpreters in the same local session.
#[derive(Clone, Default)]
pub(crate) struct ScriptIoRegistry(Arc<Mutex<FunctionBindings>>);

impl ScriptIoRegistry {
    fn lock(&self) -> MutexGuard<'_, FunctionBindings> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Function and builtin bindings that compiled calls rely on, including through callees.
pub(super) struct ScriptIoBindings {
    pub(super) loading_library: bool,
    pub(super) globals: HashSet<String>,
    by_name: HashMap<String, (usize, Dependencies)>,
    by_address: ScriptIoRegistry,
}

impl ScriptIoBindings {
    pub(super) fn new(by_address: ScriptIoRegistry) -> Self {
        Self {
            loading_library: false,
            globals: HashSet::new(),
            by_name: HashMap::new(),
            by_address,
        }
    }

    pub(super) fn user_code(&self, name: &str) -> Option<usize> {
        self.by_name
            .get(name)
            .and_then(|(ptr, used)| (!used.defined_in_library).then_some(*ptr))
    }

    pub(super) fn mark_live(&self, code: usize, direct_lambdas: bool) {
        if let Some(used) = self.by_address.lock().get_mut(&code) {
            used.live = !used.retains_in_runtime();
            used.guarded_atom = direct_lambdas
                && !used.spawns
                && !used.touches_globals
                && used.functions.is_empty()
                && used.builtins.contains("deref")
                && used
                    .builtins
                    .iter()
                    .all(|name| !retains_callback(name) || matches!(*name, "atom" | "reset!"));
        }
    }

    pub(super) fn guarded_atom(&self, code: usize) -> bool {
        self.by_address
            .lock()
            .get(&code)
            .is_some_and(|used| used.guarded_atom)
    }

    pub(super) fn accepts_core_callbacks(&self, code: usize) -> bool {
        self.by_address
            .lock()
            .get(&code)
            .is_some_and(|used| used.defined_in_library || !used.retains_in_runtime())
    }

    pub(super) fn live(&self, code: usize) -> bool {
        self.by_address
            .lock()
            .get(&code)
            .is_some_and(|used| used.live)
    }

    // Standalone evaluator callbacks have call-local identities. Don't let
    // a compiled copy outlive the Bridge which can recover the original.
    pub(super) fn accepts_temporary_callbacks(&self, code: usize) -> bool {
        self.by_address.lock().get(&code).is_some_and(|used| {
            !used.may_save_callback
                && !used.touches_globals
                && used.functions.is_empty()
                && !used.retains_in_runtime()
        })
    }

    // Recompile pure helpers from their callees outwards. A pre-existing
    // direct edge (e.g. bump -> inc -> +) must not survive registration.
    pub(super) fn retained_callees(&self, code: usize) -> Option<Vec<String>> {
        let registry = self.by_address.lock();
        let used = registry.get(&code)?;
        if used.may_save_callback
            || used.stores_in_registry
            || used.streams_records
            || used.retains_in_runtime()
        {
            return None;
        }
        Some(
            used.functions
                .iter()
                .map(|(name, _)| name.clone())
                .chain(used.globals.iter().cloned())
                .collect(),
        )
    }

    pub(super) fn has_stable_links(&self, code: usize) -> bool {
        let registry = self.by_address.lock();
        // A returned lambda cannot refresh a directly linked, redefined
        // user function. Keep that lookup in its lexical environment.
        registry.get(&code).is_some_and(|used| {
            (!used.user_mutable_callback() || used.guarded_atom)
                && (used.library
                    || used.live
                    || used.guarded_atom
                    || (!used.touches_globals && !used.lambda_needs_scope))
                && used
                    .functions
                    .iter()
                    .all(|(_, id)| registry.get(id).is_some_and(|f| f.library))
        })
    }

    pub(super) fn name(&self, code: usize) -> Option<&str> {
        self.by_name
            .iter()
            .find_map(|(name, (ptr, _))| (*ptr == code).then_some(name.as_str()))
    }

    pub(super) fn has_code(&self, name: &str, code: usize) -> bool {
        self.by_name
            .get(name)
            .is_some_and(|(registered, _)| *registered == code)
    }

    pub(super) fn record<'a>(
        &mut self,
        functions: impl IntoIterator<Item = (&'a str, Symbols, *const u8)>,
    ) {
        let functions: Vec<_> = functions.into_iter().collect();
        let mut dependencies: HashMap<_, _> = functions
            .iter()
            .map(|(name, _, code)| (*name, (*code as usize, Dependencies::default())))
            .collect();

        loop {
            let mut changed = false;
            for (name, symbols, _) in &functions {
                let prefix = crate::forms::modules::INTERNAL_PREFIX;
                let mut used = Dependencies {
                    defined_in_library: self.loading_library,
                    library: self.loading_library,
                    streams_records: symbols.streams_records,
                    lambda_needs_scope: symbols.lambda_needs_scope,
                    may_save_callback: symbols.may_save_callback,
                    spawns: symbols.spawns,
                    stores_in_registry: symbols.stores_in_registry,
                    atom_inputs: symbols.atom_inputs.clone(),
                    module: name.starts_with(prefix),
                    ..Dependencies::default()
                };
                for symbol in &symbols.names {
                    let symbol = symbol.as_str();
                    if (!name.starts_with(prefix) || symbol.starts_with(prefix))
                        && self.globals.contains(symbol)
                    {
                        used.globals.insert(symbol.into());
                        used.touches_globals = true;
                        used.library |= self
                            .by_name
                            .get(symbol)
                            .is_some_and(|(_, used)| used.library);
                        continue;
                    }
                    // Mirror the isolated name table in module_compile_func.
                    if (!name.starts_with(prefix) || symbol.starts_with(prefix))
                        && let Some((code, callee)) = dependencies
                            .get(symbol)
                            .or_else(|| self.by_name.get(symbol))
                    {
                        used.include(symbol, *code, callee);
                    } else if let Some((builtin, _)) = TRACKED_COMPILED_BUILTINS
                        .iter()
                        .find(|(builtin, _)| *builtin == symbol)
                    {
                        if !used.defined_in_library {
                            used.user_deref |= *builtin == "deref";
                            used.user_cell |= *builtin == "local-cell";
                        }
                        used.builtins.insert(*builtin);
                        used.direct_builtins.insert(*builtin);
                    }
                }
                let (_, previous) = dependencies.get_mut(name).unwrap();
                if used.touches_globals != previous.touches_globals
                    || used.globals.len() > previous.globals.len()
                    || used.library != previous.library
                    || used.user_cell != previous.user_cell
                    || used.user_deref != previous.user_deref
                    || used.streams_records != previous.streams_records
                    || used.lambda_needs_scope != previous.lambda_needs_scope
                    || used.may_save_callback != previous.may_save_callback
                    || used.spawns != previous.spawns
                    || used.stores_in_registry != previous.stores_in_registry
                    || used.module != previous.module
                    || used.builtins.len() > previous.builtins.len()
                    || used.direct_builtins.len() > previous.direct_builtins.len()
                    || used.functions.len() > previous.functions.len()
                {
                    *previous = used;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let mut by_address = self.by_address.lock();
        for (name, _, code) in functions {
            let (_, used) = dependencies.remove(name).unwrap();
            self.by_name
                .insert(name.to_string(), (code as usize, used.clone()));
            by_address.insert(code as usize, used);
        }
    }

    pub(super) fn binding_fallback(
        &self,
        code: usize,
        env: &Environment,
        retained: bool,
        args: &[Value],
    ) -> Option<Fallback> {
        let registry = self.by_address.lock();
        let used = registry.get(&code)?;

        // Check each edge in the environment where the call was compiled.
        // Visit each callee body once, including mutually recursive groups.
        // A cell may be supplied through a global instead of an argument.
        // Registry calls already use persistent adapters with live bindings.
        // Only temporary adapters must be kept out of reachable cells.
        let adapting_callback = !used.stores_in_registry
            && used.touches_globals
            && argument_leaves(args).any(|v| matches!(v, Value::UserFunc { .. }));
        let standalone = !env.has_loaded_module("clojure");
        // The writer itself can be a higher-order argument. As with
        // named forwarding calls below, it needs its own argument bridge.
        if !standalone
            && argument_leaves(args).any(|value| {
                matches!(value, Value::UserFunc { jit_code: Some(entry), .. }
                if registry.get(entry).is_some_and(Dependencies::writes_atom_argument))
            })
        {
            return Some(Fallback::ClosureStorage);
        }
        // A local alias or apply can use a builtin in value position to
        // retain a function read from a global, even through a helper.
        let registry_write = retained || used.stores_in_registry;
        let may_retain_global = used.retains_in_runtime() && standalone;
        let mut seen = HashSet::from([code]);
        let mut pending = Vec::new();
        let mut enqueue = |used: &Dependencies, env: &Environment, pending: &mut Vec<_>| {
            // A module registry cannot recover the caller's lexical bindings,
            // even if the caller also loaded its own copy of clojure.
            let foreign_registry = registry_write && !used.module;
            if foreign_registry && !used.direct_builtins.is_empty() {
                return Some(Fallback::ClosureStorage);
            }
            for name in &used.globals {
                if !env.published(name) {
                    return Some(Fallback::ChangedGlobals);
                }
                // A callback may be nested in a collection. Validate its
                // lexical dependencies before the caller performs any writes.
                if let Some(value) = env.get(name) {
                    for value in argument_leaves(std::slice::from_ref(&value)) {
                        let (code, scope) = match value {
                            Value::NativeFunc(_)
                                if standalone
                                    && TRACKED_COMPILED_BUILTINS.iter().any(|(name, f)| {
                                        retains_callback(name) && *value == Value::NativeFunc(*f)
                                    }) =>
                            {
                                return Some(Fallback::ClosureStorage);
                            }
                            Value::UserFunc {
                                jit_code,
                                env: Some(scope),
                                ..
                            } => {
                                let code = env
                                    .linked_code(name)
                                    .or(*jit_code)
                                    .or_else(|| scope.borrow().live.anonymous_code(value));
                                let Some(code) = code else {
                                    if env.has_loaded_module("clojure") {
                                        continue;
                                    }
                                    return Some(Fallback::ChangedGlobals);
                                };
                                // A function published through a global slot is
                                // an indirect call, even if its name is known.
                                if registry
                                    .get(&code)
                                    .is_some_and(|f| f.user_mutable_callback())
                                    || may_retain_global
                                    || (foreign_registry
                                        && !registry
                                            .get(&code)
                                            .is_some_and(|used| used.stable_callback(&registry)))
                                {
                                    return Some(Fallback::ClosureStorage);
                                }
                                (code, scope.clone())
                            }
                            Value::Compiled(f) if adapting_callback && f.cell_slot().is_some() => {
                                return Some(Fallback::ClosureStorage);
                            }
                            Value::Compiled(f) if f.pending_cell() => {
                                return Some(Fallback::ChangedGlobals);
                            }
                            Value::Compiled(f) if f.1.is_some() => {
                                let guard = f.1.as_ref().unwrap();
                                if may_retain_global
                                    || (foreign_registry
                                        && !registry
                                            .get(&guard.owner)
                                            .is_some_and(|used| used.stable_callback(&registry)))
                                {
                                    return Some(Fallback::ClosureStorage);
                                }
                                if !guard.stable_captures(f) {
                                    return Some(Fallback::ChangedGlobals);
                                }
                                let Some(scope) = guard.scope.upgrade() else {
                                    return Some(Fallback::ChangedGlobals);
                                };
                                (guard.owner, scope)
                            }
                            _ => continue,
                        };
                        if seen.insert(code) {
                            pending.push((code, scope));
                        }
                    }
                }
            }
            if TRACKED_COMPILED_BUILTINS.iter().any(|(name, original)| {
                used.direct_builtins.contains(name)
                    && env.get(name) != Some(Value::NativeFunc(*original))
            }) {
                return Some(Fallback::ChangedBindings);
            }
            for (name, expected) in &used.functions {
                let Some(captured) = callee_env(env, name, *expected) else {
                    return Some(Fallback::ChangedFunctions);
                };
                if seen.insert(*expected) {
                    pending.push((*expected, captured));
                }
            }
            None
        };
        if let Some(reason) = enqueue(used, env, &mut pending) {
            return Some(reason);
        }
        while let Some((code, captured)) = pending.pop() {
            if let Some(callee) = registry.get(&code) {
                // A compiled forwarding call skips the writer's argument
                // bridge. Let the evaluator enter that writer directly,
                // before any caller effects, even for a global function.
                if !standalone && callee.writes_atom_argument() {
                    return Some(Fallback::ClosureStorage);
                }
                if let Some(reason) = enqueue(callee, &captured.borrow(), &mut pending) {
                    return Some(reason);
                }
            }
        }
        None
    }

    pub(super) fn escape_fallback(
        &self,
        code: usize,
        args: &[Value],
        context: CallContext,
    ) -> Option<Fallback> {
        let registry = self.by_address.lock();
        // Compiled code from outside this session has no dependency metadata.
        let Some(used) = registry.get(&code) else {
            return Some(Fallback::LocalTasks);
        };
        if used.streams_records {
            return Some(Fallback::LocalTasks);
        }
        let local_tasks = context == CallContext::LocalTasks;
        // Only direct calls can check the actual arguments before a
        // dereferenced function receives them. It could be a writer.
        if (local_tasks && used.touches_globals)
            || (context == CallContext::Adapter && used.user_mutable_callback())
            || ((local_tasks || used.spawns) && used.builtins.contains("deref"))
        {
            return Some(Fallback::MutableCallback);
        }
        // Prefer a known blocking operation (e.g. pmap) over a
        // conservative fallback for an opaque function argument.
        if let Some(reason) = Self::callback_effect(&used.builtins, args) {
            return Some(reason);
        }
        // A higher-order call can obtain a blocking callback from an
        // atom in a supplied closure, including inside a collection.
        let concurrent = local_tasks || used.spawns;
        if concurrent
            && argument_leaves(args).any(|v| {
                let owner = match v {
                    Value::Compiled(f) => f.1.as_ref().map(|guard| guard.owner),
                    Value::UserFunc { jit_code, .. } => *jit_code,
                    _ => return false,
                };
                owner
                    .and_then(|code| registry.get(&code))
                    .is_none_or(|f| f.touches_globals || f.builtins.contains("deref"))
            })
        {
            return Some(Fallback::MutableCallback);
        }
        None
    }

    pub(super) fn callback_effect(
        builtins: &HashSet<&'static str>,
        args: &[Value],
    ) -> Option<Fallback> {
        // A native callback can be passed by the caller instead of being
        // named in the function body. Check before executing side effects.
        let mut callbacks = Vec::new();
        for arg in argument_leaves(args) {
            if matches!(arg, Value::NativeFunc(_))
                && let Some((name, _)) = TRACKED_COMPILED_BUILTINS
                    .iter()
                    .find(|(_, f)| arg == &Value::NativeFunc(*f))
            {
                callbacks.push(*name);
            }
        }
        if builtins.contains("recv") || callbacks.contains(&"recv") {
            Some(Fallback::LocalReceive)
        } else if callbacks.iter().any(|name| retains_callback(name))
            || callbacks.contains(&"deref")
            || callbacks.contains(&"try-recv")
            || builtins.contains("try-recv")
        {
            // A mutable handle may yield a blocking callback. Reading it
            // here would race with updates or consume a channel message.
            Some(Fallback::MutableCallback)
        } else if builtins.iter().chain(&callbacks).any(|&name| {
            matches!(
                name,
                "send"
                    | "send-timeout"
                    | "recv-timeout"
                    | "select"
                    | "await"
                    | "pmap"
                    | "join"
                    | "tcp-connect"
                    | "db-open"
                    | "db-close"
                    | "db-execute"
                    | "db-query"
                    | "db-transaction"
                    | "http-fetch"
                    | "sleep"
                    | "json-parse"
                    | "exec"
                    | "sh"
                    | "json-stringify"
                    | "read-file"
                    | "list-dir"
                    | "file-exists?"
                    | "is-dir?"
                    | "is-file?"
                    | "delete-file"
                    | "read-line"
                    | "read-stdin"
                    | "write-file"
                    | "convert-records"
                    | "tcp-accept"
                    | "tcp-read-line"
                    | "http-negotiate"
                    | "http2-next"
                    | "http3-listen"
                    | "http-settings"
                    | "http-pool"
                    | "http-cancel"
                    | "http-timeouts"
                    | "http-draining"
                    | "http-shutdown"
                    | "http-alt-svc"
                    | "https-listen"
                    | "http-stream-open"
                    | "websocket-write-part"
                    | "websocket-read-part"
                    | "http-stream-write"
                    | "websocket-write"
                    | "websocket-read"
                    | "websocket-open"
                    | "http-body-next"
                    | "http-body-open"
                    | "http2-reply"
                    | "tls-listen"
                    | "tcp-close"
                    | "http-read-line"
                    | "http-read-chunks"
                    | "http-write-chunk"
                    | "tcp-read-bytes"
                    | "tcp-write-bytes"
                    | "tcp-write"
                    | "tcp-write-line"
            )
        }) {
            Some(Fallback::LocalTasks)
        } else {
            None
        }
    }
}

fn argument_leaves(args: &[Value]) -> impl Iterator<Item = &Value> {
    let mut work: Vec<_> = args.iter().collect();
    std::iter::from_fn(move || {
        loop {
            match work.pop()? {
                Value::Vector(xs) | Value::List(xs) => work.extend(xs),
                Value::Set(xs) => work.extend(xs.iter()),
                map @ (Value::Map(_) | Value::MapLiteral(_)) => {
                    work.extend(map.map_entries().flat_map(|(k, v)| [k, v]))
                }
                Value::Error(inner) => work.push(inner),
                other => return Some(other),
            }
        }
    })
}

impl super::JIT {
    pub(crate) fn atom_arguments<'a>(&self, code: usize, args: &'a [Value]) -> Vec<&'a Value> {
        if !args.iter().any(|v| matches!(v, Value::UserFunc { .. })) {
            return Vec::new();
        }
        let registry = self.script_io_bindings.by_address.lock();
        let Some(used) = registry
            .get(&code)
            .filter(|used| used.writes_atom_argument())
        else {
            return Vec::new();
        };
        used.atom_inputs
            .iter()
            .filter_map(|&i| args.get(i))
            .filter(|v| matches!(v, Value::UserFunc { .. }))
            .collect()
    }

    pub(crate) fn stores_in_registry(&self, code: usize) -> bool {
        self.script_io_bindings
            .by_address
            .lock()
            .get(&code)
            .is_some_and(|used| used.stores_in_registry)
    }

    pub(crate) fn mark_module_export(&self, code: usize) {
        if let Some(used) = self.script_io_bindings.by_address.lock().get_mut(&code) {
            used.exported = true;
        }
    }

    pub(crate) fn stable_registry_callback(&self, code: usize) -> bool {
        let registry = self.script_io_bindings.by_address.lock();
        registry
            .get(&code)
            .is_some_and(|used| used.stable_callback(&registry))
    }
}

/// Use the same lexical scopes as the compiler, including binding
/// initializers whose target happens to be named `quote`.
pub(super) fn dependencies(args: &[String], rest: Option<&String>, body: &[Value]) -> Symbols {
    // Bind &rest before collecting capture and write effects, just like
    // fixed parameters. Filtering its name afterwards leaves stale effects.
    let Some(rest) = rest else {
        return binding_uses::symbols(body, args);
    };
    let mut locals = args.to_vec();
    locals.push(rest.clone());
    binding_uses::symbols(body, &locals)
}

/// Compare code identities without cloning the callee's body on every call.
fn callee_env(env: &Environment, name: &str, expected: usize) -> Option<Rc<RefCell<Environment>>> {
    // Once a direct target has a slot, a preceding JIT write in this
    // same invocation may change it after the preflight check.
    if env.globals.contains_key(name) {
        return None;
    }
    match env.values.get(name) {
        Some(Value::UserFunc {
            jit_code: Some(code),
            env,
            ..
        }) if *code == expected => env.clone(),
        Some(_) => None,
        None => callee_env(&env.parent.as_ref()?.borrow(), name, expected),
    }
}
