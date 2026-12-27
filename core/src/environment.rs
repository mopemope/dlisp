use crate::ast::Value;
use crate::parser::SourceSpan;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq)]
pub struct Environment {
    pub parent: Option<Rc<RefCell<Environment>>>,
    pub(crate) live: crate::jit::LiveBindings,
    pub(crate) globals: HashMap<String, crate::jit::Global>,
    pub values: HashMap<String, Value>,
    pub(crate) imports: crate::forms::modules::Imports,
    pub loaded_modules: HashSet<String>,
    pub(crate) loading_files: Rc<RefCell<HashSet<String>>>,
    pub source_dirs: Vec<PathBuf>,
    pub(crate) compilation_sources: Option<Rc<RefCell<BTreeSet<PathBuf>>>>,
    // Only unresolved defun bindings may join a forward compilation batch.
    pub(crate) pending_jit: HashSet<String>,
    // Allocate a permanent JIT slot only if compiled code needs this variable.
    pub(crate) jit_variables: HashSet<String>,
    // Only literal defun bindings have reliable body locations.
    pub(crate) function_sources: HashMap<String, Rc<[SourceSpan]>>,
}

impl Environment {
    pub fn new(parent: Option<Rc<RefCell<Environment>>>) -> Self {
        Environment {
            parent,
            live: Default::default(),
            globals: HashMap::new(),
            values: HashMap::new(),
            imports: Default::default(),
            loaded_modules: HashSet::new(),
            loading_files: Default::default(),
            source_dirs: Vec::new(),
            compilation_sources: None,
            pending_jit: HashSet::new(),
            jit_variables: HashSet::new(),
            function_sources: HashMap::new(),
        }
    }

    // Only the root accepts imports. Resolve the namespace there even when
    // eval expands new syntax inside a lexical child of that environment.
    pub(crate) fn with_imports<T>(
        &self,
        f: impl FnOnce(&crate::forms::modules::Imports) -> T,
    ) -> T {
        match &self.parent {
            Some(parent) => parent.borrow().with_imports(f),
            None => f(&self.imports),
        }
    }

    pub fn get(&self, name: &str) -> Option<Value> {
        if let Some(val) = self.values.get(name) {
            if let Some(slot) = self.live.shared(name) {
                return slot.read(self);
            }
            self.globals
                .get(name)
                .and_then(|slot| slot.read(self))
                .or_else(|| Some(val.clone()))
        } else if let Some(parent) = &self.parent {
            parent.borrow().get(name)
        } else {
            None
        }
    }

    pub(crate) fn has_local_binding(&self, name: &str) -> bool {
        self.parent.as_ref().is_some_and(|parent| {
            self.values.contains_key(name) || parent.borrow().has_local_binding(name)
        })
    }

    pub(crate) fn function_source(&self, name: &str) -> Option<Rc<[SourceSpan]>> {
        if self.values.contains_key(name) {
            return self.function_sources.get(name).cloned();
        }
        self.parent.as_ref()?.borrow().function_source(name)
    }

    pub fn set(&mut self, name: String, value: Value) {
        self.pending_jit.remove(&name);
        self.jit_variables.remove(&name);
        self.function_sources.remove(&name);
        self.values.insert(name, value);
    }

    pub(crate) fn function_by_code(&self, code: usize) -> Option<Value> {
        self.live
            .original(code)
            .or_else(|| {
                self.values
                    .values()
                    .find(|v| matches!(v,Value::UserFunc {jit_code:Some(ptr),..} if *ptr==code))
                    .cloned()
            })
            .or_else(|| self.parent.as_ref()?.borrow().function_by_code(code))
    }

    pub(crate) fn unpublish(&mut self, name: &str) {
        if let Some(mut global) = self.globals.remove(name) {
            global.invalidate();
        }
    }

    pub(crate) fn published(&self, name: &str) -> bool {
        self.global_slot(name, true)
    }

    pub(crate) fn global_slot(&self, name: &str, require_active: bool) -> bool {
        if self.values.contains_key(name) {
            self.globals
                .get(name)
                .is_some_and(|g| !require_active || g.active())
        } else {
            self.parent
                .as_ref()
                .is_some_and(|p| p.borrow().global_slot(name, require_active))
        }
    }

    pub fn assign(&mut self, name: &str, value: Value) -> Result<(), String> {
        let root = if self.global_slot(name, false) {
            unsafe {
                crate::jit_runner::value_to_runtime(&value).map(|v| dlisp_runtime::gc::Root::new(v))
            }
        } else {
            None
        };
        self.assign_value(name, value, root)
    }

    pub(crate) fn assign_value(
        &mut self,
        name: &str,
        value: Value,
        root: Option<dlisp_runtime::gc::Root>,
    ) -> Result<(), String> {
        if self.imports.reserved(name) {
            return Err(format!("cannot assign imported name '{name}'"));
        }
        if self.values.contains_key(name) {
            if let Some(slot) = self.live.shared(name) {
                slot.write(&value);
                return Ok(());
            }
            if let Some(slot) = self.globals.get_mut(name) {
                if let Some(root) = root {
                    slot.store(root);
                } else {
                    // Keep the slot so a later representable assignment can
                    // reactivate already-compiled readers.
                    slot.invalidate();
                }
            }
            self.pending_jit.remove(name);
            self.function_sources.remove(name);
            self.values.insert(name.to_string(), value);
            Ok(())
        } else if let Some(parent) = &self.parent {
            parent.borrow_mut().assign_value(name, value, root)
        } else {
            Err(format!("Undefined variable '{}'", name))
        }
    }

    pub fn has_loaded_module(&self, name: &str) -> bool {
        self.loaded_modules.contains(name)
            || self.loading_files.borrow().contains(name)
            || self
                .parent
                .as_ref()
                .is_some_and(|parent| parent.borrow().has_loaded_module(name))
    }

    pub fn mark_loaded_module(&mut self, name: &str) {
        self.loaded_modules.insert(name.to_string());
    }

    pub fn unmark_loaded_module(&mut self, name: &str) {
        self.loaded_modules.remove(name);
    }

    // A macro can read source files from a short-lived child environment.
    // Keep the compilation's inputs on the root, independent of require's cache.
    pub(crate) fn record_source(&self, path: &Path) {
        if let Some(parent) = &self.parent {
            parent.borrow().record_source(path);
        } else if let Some(sources) = &self.compilation_sources {
            sources.borrow_mut().insert(path.to_owned());
        }
    }

    pub fn current_source_dir(&self) -> PathBuf {
        if let Some(dir) = crate::forms::require::active_source_dir(self) {
            return dir;
        }
        if let Some(dir) = self.source_dirs.last() {
            return dir.clone();
        }

        if let Some(parent) = &self.parent {
            return parent.borrow().current_source_dir();
        }

        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }

    pub fn push_source_dir(&mut self, dir: PathBuf) {
        self.source_dirs.push(dir);
    }

    pub fn pop_source_dir(&mut self) {
        self.source_dirs.pop();
    }
}
