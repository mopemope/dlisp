//! Compile-time bindings of a local file. Its macros evaluate in the defining
//! file, while the syntax they return is resolved at the call site.
use super::{Binding, Bindings, Environment, Interpreter, LocatedForm, Rc, RefCell, Value};

pub(super) type MacroScope = Rc<RefCell<Environment>>;

/// Aliased macros have an explicit owner. For a local macro, walk back
/// past the caller's arguments without storing a cycle on the module root.
pub(crate) fn macro_parent(env: &MacroScope, name: &str) -> Option<MacroScope> {
    let (owner, local) = env.borrow().with_imports(|imports| {
        (
            imports.macro_scopes.get(name).cloned(),
            imports.module_expansion,
        )
    });
    if !local || owner.is_some() {
        return owner;
    }
    let mut scope = env.clone();
    while !scope.borrow().values.contains_key(name) {
        let parent = scope.borrow().parent.clone()?;
        scope = parent;
    }
    Some(scope)
}

pub(super) struct Expansion {
    pub scope: MacroScope,
    pub libraries: super::libraries::Libraries,
    pub bindings: Bindings,
    pub aliases: super::HashMap<String, usize>,
}

impl Expansion {
    pub async fn expand(
        &mut self,
        interpreter: &mut Interpreter,
        forms: &mut [LocatedForm],
    ) -> Result<(), String> {
        // Install interpreted helpers only. No JIT names or mutable runtime
        // bindings are shared with the entry script during macro expansion.
        let root = self.scope.borrow().parent.clone().unwrap();
        if self.libraries.clojure.is_some() {
            let ops = std::mem::take(&mut self.libraries.operations);
            let table = Value::LocalCell(crate::ast::LocalCell::new(Value::Map(
                ops.into_iter().collect(),
            )));
            let mut scope = self.scope.borrow_mut();
            scope.set("*clojure-ops*".into(), table);
            scope.imports.aliases.insert("*clojure-ops*".into());
        }
        for (key, binding) in &self.bindings {
            let value = match binding {
                Binding::Macro(value, parent) => {
                    if !Rc::ptr_eq(parent, &self.scope) {
                        root.borrow_mut()
                            .imports
                            .macro_scopes
                            .insert(key.clone(), parent.clone());
                    }
                    value.clone()
                }
                Binding::Private(..) => continue,
                Binding::Constant(v) => v.clone(),
                Binding::Function(_, _, helper) => helper.as_ref().clone(),
            };
            let mut scope = self.scope.borrow_mut();
            // Assignment may change a shadowing local, never a declaration.
            scope.imports.aliases.insert(key.clone());
            scope.set(key.clone(), value);
        }
        interpreter
            .local_session
            .cycles
            .borrow_mut()
            .scope(&self.scope);
        for form in forms {
            let kind = super::resolve::Kind::of(form, &self.libraries);
            let core = self.libraries.core.as_ref() == Some(&form.span.source_id);
            // A macro can return another macro call. Hide macros from later
            // imports so their names survive until the order check below.
            let mut visible = Environment::new(Some(self.scope.clone()));
            if core && self.libraries.clojure.is_some() {
                // Core was defined before the three sequence macros.
                for key in ["map", "filter", "reduce"] {
                    visible.set(key.into(), Value::Nil);
                }
            }
            for key in root.borrow().imports.macro_scopes.keys() {
                if super::resolve::check_order(&self.aliases, form.span.range.start, key).is_err() {
                    visible.set(key.clone(), Value::Nil);
                }
            }
            form.value = interpreter
                .expand(
                    std::mem::replace(&mut form.value, Value::Nil),
                    &mut Rc::new(RefCell::new(visible)),
                )
                .await
                .map_err(|e| e.to_string())?;
            super::resolve::form(
                &mut form.value,
                form.span.range.start,
                &self.bindings,
                &self.aliases,
                kind,
                false,
            )?;
        }
        Ok(())
    }
}

/// An executable value may capture a whole environment, including itself.
/// It cannot be embedded as source, even under quote.
pub(crate) fn validate_syntax(value: &Value) -> Result<(), &'static str> {
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::Symbol(_)
            | Value::Nil
            | Value::Bool(_)
            | Value::Integer(_)
            | Value::Float(_)
            | Value::Keyword(_)
            | Value::String(_) => {}
            Value::List(xs) | Value::Vector(xs) => pending.extend(xs.iter()),
            Value::Set(xs) => pending.extend(xs.iter()),
            Value::Map(_) | Value::MapLiteral(_) => {
                for (key, value) in value.map_entries() {
                    pending.extend([key, value]);
                }
            }
            _ => return Err("module macro must return syntax, not a runtime value"),
        }
    }
    Ok(())
}
