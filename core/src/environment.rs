use crate::ast::Value;
use crate::parser::SourceSpan;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq)]
pub struct Environment {
    pub parent: Option<Rc<RefCell<Environment>>>,
    pub values: HashMap<String, Value>,
    pub(crate) imports: crate::forms::modules::Imports,
    pub loaded_modules: HashSet<String>,
    pub source_dirs: Vec<PathBuf>,
    // Only literal defun bindings have reliable body locations.
    pub(crate) function_sources: HashMap<String, Rc<[SourceSpan]>>,
}

impl Environment {
    pub fn new(parent: Option<Rc<RefCell<Environment>>>) -> Self {
        Environment {
            parent,
            values: HashMap::new(),
            imports: Default::default(),
            loaded_modules: HashSet::new(),
            source_dirs: Vec::new(),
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
            Some(val.clone())
        } else if let Some(parent) = &self.parent {
            parent.borrow().get(name)
        } else {
            None
        }
    }

    pub(crate) fn function_source(&self, name: &str) -> Option<Rc<[SourceSpan]>> {
        if self.values.contains_key(name) {
            return self.function_sources.get(name).cloned();
        }
        self.parent.as_ref()?.borrow().function_source(name)
    }

    pub fn set(&mut self, name: String, value: Value) {
        self.function_sources.remove(&name);
        self.values.insert(name, value);
    }

    pub fn assign(&mut self, name: &str, value: Value) -> Result<(), String> {
        if self.imports.reserved(name) {
            return Err(format!("cannot assign imported name '{name}'"));
        }
        if self.values.contains_key(name) {
            self.set(name.to_string(), value);
            Ok(())
        } else if let Some(parent) = &self.parent {
            parent.borrow_mut().assign(name, value)
        } else {
            Err(format!("Undefined variable '{}'", name))
        }
    }

    pub fn has_loaded_module(&self, name: &str) -> bool {
        self.loaded_modules.contains(name)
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

    pub fn current_source_dir(&self) -> PathBuf {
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
