use crate::ast::Value;
use crate::builtins::TRACKED_COMPILED_BUILTINS;
use crate::environment::Environment;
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
        functions: impl IntoIterator<Item = (&'a str, &'a [Value], *const u8)>,
    ) {
        let functions: Vec<_> = functions
            .into_iter()
            .map(|(name, body, code)| {
                let mut symbols = HashSet::new();
                for expr in body {
                    collect_symbols(expr, &mut symbols);
                }
                (name, symbols, code)
            })
            .collect();
        let mut dependencies: HashMap<_, HashSet<_>> = functions
            .iter()
            .map(|(name, ..)| (*name, HashSet::new()))
            .collect();

        loop {
            let mut changed = false;
            for (name, symbols, _) in &functions {
                let mut used = HashSet::new();
                for symbol in symbols {
                    if let Some(callee) = dependencies.get(symbol) {
                        used.extend(callee);
                    } else if let Some(callee) = self.by_name.get(*symbol) {
                        used.extend(callee);
                    } else if let Some((builtin, _)) = TRACKED_COMPILED_BUILTINS
                        .iter()
                        .find(|(builtin, _)| builtin == symbol)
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

    pub(super) fn may_block(&self, code: usize) -> bool {
        // Compiled code from outside this session has no dependency metadata.
        self.by_address.lock().get(&code).is_none_or(|used| {
            used.iter()
                .any(|&name| matches!(name, "read-line" | "read-stdin" | "write-file"))
        })
    }
}

fn collect_symbols<'a>(expr: &'a Value, symbols: &mut HashSet<&'a str>) {
    match expr {
        Value::Symbol(name) => {
            symbols.insert(name);
        }
        Value::List(items) if matches!(items.first(), Some(Value::Symbol(op)) if op == "quote") => {
        }
        Value::List(items) | Value::Vector(items) => {
            for item in items {
                collect_symbols(item, symbols);
            }
        }
        Value::Map(items) => {
            for (key, value) in items {
                collect_symbols(key, symbols);
                collect_symbols(value, symbols);
            }
        }
        _ => {}
    }
}
