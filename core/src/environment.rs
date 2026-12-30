use crate::ast::Value;
use crate::parser::SourceSpan;
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

/// Per-environment links for unresolved definitions. Rebinding removes
/// outgoing edges only: callers still need to observe the new binding.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PendingJit {
    dependencies: HashMap<String, Vec<String>>,
    callers: HashMap<String, HashSet<String>>,
    changed_slots: HashSet<String>,
}

impl PendingJit {
    pub fn insert(&mut self, name: String, dependencies: Vec<String>) {
        for dep in &dependencies {
            self.callers
                .entry(dep.clone())
                .or_default()
                .insert(name.clone());
        }
        self.dependencies.insert(name, dependencies);
    }

    pub fn remove(&mut self, name: &str) {
        if let Some(dependencies) = self.dependencies.remove(name) {
            for dep in dependencies {
                if let Some(callers) = self.callers.get_mut(&dep) {
                    callers.remove(name);
                    if callers.is_empty() {
                        self.callers.remove(&dep);
                    }
                }
            }
        }
    }

    pub fn waiting_for(&self, name: &str) -> bool {
        self.callers.contains_key(name)
    }

    // Global publication can resolve a pending binding
    // before the next defun, even under an unrelated name.
    pub fn slot_changed(&mut self, name: &str) {
        if self.waiting_for(name) {
            self.changed_slots.insert(name.to_owned());
        }
    }

    pub fn take_affected(
        &mut self,
        changed: &str,
        transitive: bool,
        explain: bool,
    ) -> HashSet<String> {
        let mut affected = HashSet::new();
        let slots = std::mem::take(&mut self.changed_slots);
        let mut work: Vec<_> = slots.iter().map(String::as_str).collect();
        if transitive {
            work.push(changed);
        }
        while let Some(name) = work.pop() {
            if let Some(callers) = self.callers.get(name) {
                for caller in callers {
                    if affected.insert(caller.clone()) {
                        work.push(caller);
                    }
                }
            }
        }
        // Only direct callers change from unresolved to uncompiled
        // when a new definition is itself waiting for a missing name.
        if !transitive
            && explain
            && let Some(callers) = self.callers.get(changed)
        {
            affected.extend(callers.iter().cloned());
        }
        affected
    }
}

type Scope = Rc<RefCell<Environment>>;

// Function keys use the identity of their lexical environment. Equal
// captures in one frame must share an identity, without keeping siblings
// alive or making this lookup cache part of structural equality.
#[derive(Default, Debug)]
struct Captures {
    views: RefCell<HashMap<Vec<String>, Weak<RefCell<Environment>>>>,
}

// Ordinary calls that never form a closure need no cache allocation.
#[derive(Clone, Default, Debug)]
struct CaptureCache(OnceCell<Rc<Captures>>);

impl CaptureCache {
    fn get(&self) -> &Captures {
        self.0.get_or_init(Default::default)
    }
}

impl PartialEq for CaptureCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Environment {
    pub parent: Option<Rc<RefCell<Environment>>>,
    captures: CaptureCache,
    pub(crate) live: crate::jit::LiveBindings,
    pub(crate) globals: HashMap<String, crate::jit::Global>,
    pub values: HashMap<String, Value>,
    // A macro may shadow a function in syntax without replacing
    // the run-time binding used by already expanded code.
    pub(crate) macro_overrides: HashMap<String, Value>,
    pub(crate) imports: crate::forms::modules::Imports,
    pub loaded_modules: HashSet<String>,
    pub(crate) loading_files: Rc<RefCell<HashSet<String>>>,
    pub source_dirs: Vec<PathBuf>,
    pub(crate) compilation_sources: Option<Rc<RefCell<BTreeSet<PathBuf>>>>,
    pub(crate) interpret_library_definitions: bool,
    // Only unresolved defun bindings may join a forward compilation batch.
    pub(crate) pending_jit: PendingJit,
    // Allocate a permanent JIT slot only if compiled code needs this variable.
    pub(crate) jit_variables: HashSet<String>,
    // Only literal defun bindings have reliable body locations.
    pub(crate) function_sources: HashMap<String, Rc<[SourceSpan]>>,
}

impl Drop for Environment {
    fn drop(&mut self) {
        // A closure can retain the previous iteration through a let,
        // a collection or a factory whose parent is unrelated to the
        // loop. Drain all nested Rc drops on this thread iteratively.
        type Edges = (
            HashMap<String, Value>,
            HashMap<String, Value>,
            Option<Scope>,
        );
        thread_local! {
            static DROPS: RefCell<Option<Vec<Edges>>> = const { RefCell::new(None) };
        }
        // During TLS teardown leave the fields for normal drop glue.
        let _ = DROPS.try_with(|drops| {
            let mut edges = (
                std::mem::take(&mut self.values),
                std::mem::take(&mut self.macro_overrides),
                self.parent.take(),
            );
            if let Some(queue) = drops.borrow_mut().as_mut() {
                queue.push(edges);
                return;
            }
            *drops.borrow_mut() = Some(Vec::new());
            loop {
                // Nested drops enqueue their edges. Never borrow across drop.
                drop(edges);
                let Some(next) = drops.borrow_mut().as_mut().unwrap().pop() else {
                    break;
                };
                edges = next;
            }
            *drops.borrow_mut() = None;
        });
    }
}

impl Environment {
    pub fn new(parent: Option<Rc<RefCell<Environment>>>) -> Self {
        Environment {
            parent,
            captures: Default::default(),
            live: Default::default(),
            globals: HashMap::new(),
            values: HashMap::new(),
            macro_overrides: HashMap::new(),
            imports: Default::default(),
            loaded_modules: HashSet::new(),
            loading_files: Default::default(),
            source_dirs: Vec::new(),
            compilation_sources: None,
            interpret_library_definitions: false,
            pending_jit: PendingJit::default(),
            jit_variables: HashSet::new(),
            function_sources: HashMap::new(),
        }
    }

    /// Preserve the live root and project lexical frames onto the sorted
    /// free names. Stop looking for a name at its innermost binding.
    pub(crate) fn capture(scope: &Scope, mut names: Vec<String>) -> Scope {
        let mut frames = Vec::new();
        let mut current = scope.clone();
        let mut parent = loop {
            let frame = current.borrow();
            let Some(outer) = frame.parent.clone() else {
                break current.clone();
            };
            if let Some(cached) = frame
                .captures
                .get()
                .views
                .borrow()
                .get(&names)
                .and_then(Weak::upgrade)
            {
                break cached;
            }
            if names.is_empty() && !frames.is_empty() && frame.loaded_modules.is_empty() {
                drop(frame);
                current = outer;
                continue;
            }
            let remaining = names
                .iter()
                .filter(|n| !frame.values.contains_key(*n))
                .cloned()
                .collect();
            drop(frame);
            frames.push((current, names));
            names = remaining;
            current = outer;
        };
        for (original, names) in frames.into_iter().rev() {
            let frame = original.borrow();
            let mut captured = Self::new(Some(parent.clone()));
            // Projections of a projection also subscribe to the original
            // frame, even after an intermediate closure factory is dropped.
            captured.captures = frame.captures.clone();
            captured.loaded_modules.clone_from(&frame.loaded_modules);
            for name in &names {
                if let Some(value) = frame.values.get(name) {
                    captured.values.insert(name.clone(), value.clone());
                }
            }
            parent = Rc::new(RefCell::new(captured));
            let mut cache = frame.captures.get().views.borrow_mut();
            cache.retain(|_, weak| weak.strong_count() != 0);
            cache.insert(names, Rc::downgrade(&parent));
        }
        parent
    }

    // Definitions may introduce a new local name, but cannot replace a
    // binding in a frame that a closure may already have captured.
    pub(crate) fn check_definition(&self, name: &str) -> Result<(), String> {
        if self.has_local_binding(name) {
            return Err(format!("Cannot redefine local binding: {name}"));
        }
        Ok(())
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

    pub(crate) fn macro_binding(&self, name: &str) -> Option<Value> {
        if let Some(value) = self.macro_overrides.get(name) {
            return Some(value.clone());
        }
        match self.values.get(name) {
            Some(value @ Value::Macro { .. }) => Some(value.clone()),
            Some(_) => None,
            None => self.parent.as_ref()?.borrow().macro_binding(name),
        }
    }

    // AOT records a top-level defun without executing it at compile time.
    pub(crate) fn clear_macro(&mut self, name: &str) {
        self.macro_overrides.remove(name);
        if matches!(self.values.get(name), Some(Value::Macro { .. })) {
            self.values.remove(name);
        }
    }

    pub(crate) fn has_local_binding(&self, name: &str) -> bool {
        self.parent.as_ref().is_some_and(|parent| {
            self.values.contains_key(name)
                || self.macro_overrides.contains_key(name)
                || parent.borrow().has_local_binding(name)
        })
    }

    pub(crate) fn function_source(&self, name: &str) -> Option<Rc<[SourceSpan]>> {
        if self.values.contains_key(name) {
            return self.function_sources.get(name).cloned();
        }
        self.parent.as_ref()?.borrow().function_source(name)
    }

    pub fn set(&mut self, name: String, value: Value) {
        self.macro_overrides.remove(&name);
        self.pending_jit.remove(&name);
        self.jit_variables.remove(&name);
        self.function_sources.remove(&name);
        self.values.insert(name, value);
    }

    // A local definition may be introduced after a lambda. Publish it to
    // readers and track the new edges, which can close a recursive cycle
    // even after the original frame itself has gone away.
    pub(crate) fn set_definition(
        &mut self,
        name: &str,
        value: Value,
        mut cycles: Option<&mut crate::jit::Candidates>,
    ) {
        if matches!(value, Value::Macro { .. })
            && matches!(
                self.get(name),
                Some(
                    Value::NativeFunc(_)
                        | Value::UserFunc { .. }
                        | Value::LocalCell(_)
                        | Value::Compiled(_)
                )
            )
        {
            self.macro_overrides.insert(name.to_owned(), value);
            return;
        }
        self.for_each_reader(name, |view| {
            view.borrow_mut()
                .values
                .insert(name.to_owned(), value.clone());
            // The standalone Rust helper has no interpreter session.
            if let Some(cycles) = cycles.as_deref_mut() {
                cycles.scope(view);
            }
        });
        self.set(name.to_owned(), value);
    }

    // A pending definition can acquire code after its first publication.
    // Function identity includes that code, so readers must agree with it.
    pub(crate) fn set_jit_code(&mut self, name: &str, code: usize) {
        let update = |scope: &mut Self| {
            if let Some(Value::UserFunc { jit_code, .. }) = scope.values.get_mut(name) {
                *jit_code = Some(code);
            }
        };
        update(self);
        self.for_each_reader(name, |view| update(&mut view.borrow_mut()));
    }

    fn for_each_reader(&self, name: &str, mut update: impl FnMut(&Scope)) {
        let Some(captures) = self.captures.0.get() else {
            return;
        };
        for (names, view) in captures.views.borrow().iter() {
            if names.binary_search_by(|n| n.as_str().cmp(name)).is_ok()
                && let Some(view) = view.upgrade()
                && !std::ptr::eq(self, view.as_ptr())
            {
                update(&view);
            }
        }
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
        if self.values.contains_key(name) {
            self.globals.get(name).is_some_and(|g| g.active())
        } else {
            self.parent
                .as_ref()
                .is_some_and(|p| p.borrow().published(name))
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
