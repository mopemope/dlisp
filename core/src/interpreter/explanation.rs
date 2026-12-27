use crate::environment::Environment;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};

pub(crate) enum Compilation {
    Compiled { code: usize, retried: bool },
    Blocked(String),
    Failed(String),
    BatchFailed(String),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Fallback {
    LocalTasks,
    LocalReceive,
    MutableCallback,
    ClosureReturn,
    ClosureStorage,
    ChangedBindings,
    ChangedGlobals,
    ChangedFunctions,
    UnsupportedCall,
}

impl Fallback {
    fn description(self) -> &'static str {
        match self {
            Self::LocalReceive => "blocking recv with local tasks",
            Self::MutableCallback => "mutable callback source with local tasks",
            Self::LocalTasks => "blocking script I/O with local tasks",
            Self::ClosureStorage => "possible closure storage in a global or runtime handle",
            Self::ClosureReturn => "closure-bearing return",
            Self::ChangedFunctions => "changed function bindings",
            Self::ChangedGlobals => "changed global bindings",
            Self::ChangedBindings => "changed builtin bindings",
            Self::UnsupportedCall => "unsupported arguments or arity",
        }
    }
}

#[derive(Default)]
pub(crate) struct JitExplanation {
    // Keep the environment address unique for this report without retaining
    // its bindings or changing the lifetime of any function.
    scopes: RefCell<HashMap<usize, Weak<RefCell<Environment>>>>,
    results: Arc<Mutex<Results>>,
}

#[derive(Default)]
struct Results {
    scopes: HashMap<usize, HashMap<String, Compilation>>,
    fallbacks: HashMap<usize, BTreeSet<Fallback>>,
}

impl JitExplanation {
    pub(crate) fn record(
        &self,
        env: &Rc<RefCell<Environment>>,
        name: &str,
        compilation: Compilation,
    ) {
        let scope = Rc::as_ptr(env) as usize;
        self.scopes
            .borrow_mut()
            .entry(scope)
            .or_insert_with(|| Rc::downgrade(env));
        let mut results = self.results.lock().unwrap_or_else(|err| err.into_inner());
        let definitions = results.scopes.entry(scope).or_default();
        // A single-definition error is more precise than a later batch error.
        if matches!(compilation, Compilation::BatchFailed(_))
            && matches!(definitions.get(name), Some(Compilation::Failed(_)))
        {
            return;
        }
        definitions.insert(name.to_owned(), compilation);
    }

    pub(crate) fn fallback(&self, code: usize, reason: Fallback) {
        self.results
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .fallbacks
            .entry(code)
            .or_default()
            .insert(reason);
    }

    pub(super) fn register_exit_report(&self) {
        let results = Arc::clone(&self.results);
        dlisp_runtime::sys::register_script_exit_hook(move || {
            let rows = results.lock().unwrap_or_else(|err| err.into_inner()).rows();
            let mut output = std::io::stderr().lock();
            for (name, status) in rows {
                if writeln!(output, "JIT {name}: {status}").is_err() {
                    break;
                }
            }
        });
    }
}

impl Results {
    fn rows(&self) -> BTreeSet<(String, String)> {
        let mut rows = BTreeSet::new();
        for definitions in self.scopes.values() {
            for (name, compilation) in definitions {
                let status = match compilation {
                    Compilation::Compiled { code, retried } => {
                        let mut status = if *retried {
                            String::from("compiled after retry")
                        } else {
                            String::from("compiled")
                        };
                        if let Some(fallbacks) = self.fallbacks.get(code) {
                            status.push_str(" (interpreter boundary: ");
                            let descriptions: Vec<_> = fallbacks
                                .iter()
                                .copied()
                                .map(Fallback::description)
                                .collect();
                            status.push_str(&descriptions.join(", "));
                            status.push(')');
                        }
                        status
                    }
                    Compilation::Blocked(reason) => reason.clone(),
                    Compilation::Failed(error) => format!("compilation failed: {error}"),
                    Compilation::BatchFailed(error) => format!("batch compilation failed: {error}"),
                };
                rows.insert((name.clone(), status));
            }
        }
        rows
    }
}
