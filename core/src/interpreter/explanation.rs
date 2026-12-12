use crate::environment::Environment;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::io::{self, Write};
use std::rc::{Rc, Weak};

use crate::jit::JIT;

pub(crate) enum Compilation {
    Compiled { code: usize, retried: bool },
    Blocked(String),
    Failed(String),
    BatchFailed,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Fallback {
    LocalTasks,
    ClosureReturn,
    ChangedBindings,
    UnsupportedCall,
}

impl Fallback {
    fn description(self) -> &'static str {
        match self {
            Self::LocalTasks => "blocking script I/O with local tasks",
            Self::ClosureReturn => "closure-bearing return",
            Self::ChangedBindings => "changed builtin bindings",
            Self::UnsupportedCall => "unsupported arguments or arity",
        }
    }
}

struct Scope {
    // Keep the environment address unique for this report without retaining
    // its bindings or changing the lifetime of any function.
    _env: Weak<RefCell<Environment>>,
    definitions: HashMap<String, Compilation>,
}

#[derive(Default)]
pub(crate) struct JitExplanation {
    scopes: HashMap<*const RefCell<Environment>, Scope>,
    fallbacks: HashMap<usize, BTreeSet<Fallback>>,
}

impl JitExplanation {
    pub(crate) fn record(
        &mut self,
        env: &Rc<RefCell<Environment>>,
        name: &str,
        compilation: Compilation,
    ) {
        let scope = self.scopes.entry(Rc::as_ptr(env)).or_insert_with(|| Scope {
            _env: Rc::downgrade(env),
            definitions: HashMap::new(),
        });
        // A single-definition error is more precise than a later batch error.
        if matches!(compilation, Compilation::BatchFailed)
            && matches!(scope.definitions.get(name), Some(Compilation::Failed(_)))
        {
            return;
        }
        scope.definitions.insert(name.to_owned(), compilation);
    }

    pub(crate) fn fallback(&mut self, code: usize, reason: Fallback) {
        self.fallbacks.entry(code).or_default().insert(reason);
    }

    pub(super) fn write(&self, jit: &JIT, mut output: impl Write) -> io::Result<()> {
        let mut rows = BTreeSet::new();
        for scope in self.scopes.values() {
            for (name, compilation) in &scope.definitions {
                let status = match compilation {
                    Compilation::Compiled { code, retried } => {
                        let mut status = if *retried {
                            String::from("compiled after retry")
                        } else {
                            String::from("compiled")
                        };
                        let mut fallbacks = self.fallbacks.get(code).cloned().unwrap_or_default();
                        if jit.returns_closure(*code) {
                            fallbacks.insert(Fallback::ClosureReturn);
                        }
                        if !fallbacks.is_empty() {
                            status.push_str(" (interpreter boundary: ");
                            let descriptions: Vec<_> =
                                fallbacks.into_iter().map(Fallback::description).collect();
                            status.push_str(&descriptions.join(", "));
                            status.push(')');
                        }
                        status
                    }
                    Compilation::Blocked(reason) => reason.clone(),
                    Compilation::Failed(error) => format!("compilation failed: {error}"),
                    Compilation::BatchFailed => "batch compilation failed".to_owned(),
                };
                rows.insert((name, status));
            }
        }
        for (name, status) in rows {
            writeln!(output, "JIT {name}: {status}")?;
        }
        Ok(())
    }
}
