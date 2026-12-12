use crate::ast::Value;
use crate::builtins::TRACKED_COMPILED_BUILTINS;
use crate::environment::Environment;
use crate::interpreter::explanation::Fallback;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

type FunctionBindings = HashMap<usize, HashSet<&'static str>>;

/// Code identities are shared by all interpreters in the same local session.
#[derive(Clone, Default)]
pub(crate) struct ScriptIoRegistry(Arc<Mutex<FunctionBindings>>);

impl ScriptIoRegistry {
    fn lock(&self) -> MutexGuard<'_, FunctionBindings> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Builtin bindings that compiled calls rely on, including through callees.
pub(super) struct ScriptIoBindings {
    by_name: HashMap<String, HashSet<&'static str>>,
    by_address: ScriptIoRegistry,
}

impl ScriptIoBindings {
    pub(super) fn new(by_address: ScriptIoRegistry) -> Self {
        Self {
            by_name: HashMap::new(),
            by_address,
        }
    }

    pub(super) fn record<'a>(
        &mut self,
        functions: impl IntoIterator<Item = (&'a str, Vec<String>, *const u8)>,
    ) {
        let functions: Vec<_> = functions.into_iter().collect();
        let mut dependencies: HashMap<_, HashSet<_>> = functions
            .iter()
            .map(|(name, ..)| (*name, HashSet::new()))
            .collect();

        loop {
            let mut changed = false;
            for (name, symbols, _) in &functions {
                let mut used = HashSet::new();
                for name in symbols {
                    let symbol = name.as_str();
                    if let Some(callee) = dependencies.get(symbol) {
                        used.extend(callee);
                    } else if let Some(callee) = self.by_name.get(symbol) {
                        used.extend(callee);
                    } else if symbol == "recv" {
                        used.insert("recv");
                    } else if let Some((builtin, _)) = TRACKED_COMPILED_BUILTINS
                        .iter()
                        .find(|(builtin, _)| *builtin == symbol)
                    {
                        used.insert(*builtin);
                    }
                }
                let previous = dependencies.get_mut(name).unwrap();
                if used.len() > previous.len() {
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
            let used = dependencies.remove(name).unwrap();
            self.by_name.insert(name.to_string(), used.clone());
            by_address.insert(code as usize, used);
        }
    }

    pub(super) fn changed(&self, code: usize, env: &Environment) -> bool {
        self.by_address.lock().get(&code).is_some_and(|used| {
            TRACKED_COMPILED_BUILTINS.iter().any(|(name, original)| {
                used.contains(name) && env.get(name).as_ref() != Some(original)
            })
        })
    }

    pub(super) fn local_task_fallback(&self, code: usize) -> Option<Fallback> {
        let registry = self.by_address.lock();
        // Compiled code from outside this session has no dependency metadata.
        let Some(used) = registry.get(&code) else {
            return Some(Fallback::LocalTasks);
        };
        if used.contains("recv") {
            Some(Fallback::LocalReceive)
        } else if used
            .iter()
            .any(|&name| matches!(name, "read-line" | "read-stdin" | "write-file"))
        {
            Some(Fallback::LocalTasks)
        } else {
            None
        }
    }
}

/// Use the same lexical scopes as the compiler, including binding
/// initializers whose target happens to be named `quote`.
pub(super) fn dependencies(args: &[String], rest: Option<&String>, body: &[Value]) -> Vec<String> {
    let mut names = crate::codegen::forms::binding_uses::free_variables(body, args);
    if let Some(rest) = rest {
        names.retain(|name| name != rest);
    }
    names
}
