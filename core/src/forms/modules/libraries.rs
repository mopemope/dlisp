//! Link bundled declarations without evaluating Lisp at check time. Only the
//! bundled clojure source can introduce its operation table and private state.
use super::{HashSet, LocatedForm, Value, declaration, name};
use crate::forms::require;
use crate::parser::SourceId;

// Rewrite only the trusted source, including its backquoted templates. This
// keeps registry slots out of the user namespace and prevents a local of the
// same name from capturing a generated registry call.
fn hide_registries(value: &mut Value) {
    match value {
        Value::Symbol(key) if matches!(key.as_str(), "*hierarchy*" | "*multifns*") => {
            key.insert_str(0, "clojure.state.");
        }
        Value::List(xs) | Value::Vector(xs) => xs.iter_mut().for_each(hide_registries),
        Value::MapLiteral(items) => {
            for (key, value) in items {
                hide_registries(key);
                hide_registries(value);
            }
        }
        _ => {}
    }
}

#[derive(Default)]
pub(super) struct Libraries {
    pub names: HashSet<String>,
    pub core: Option<SourceId>,
    pub clojure: Option<SourceId>,
    pub operations: Vec<(Value, Value)>,
    seen: HashSet<String>,
}

impl Libraries {
    pub fn link(forms: &mut Vec<LocatedForm>) -> Result<Self, String> {
        let mut libs = Self::default();
        let input = std::mem::take(forms);
        libs.collect(input, forms, None)?;
        Ok(libs)
    }

    fn collect(
        &mut self,
        forms: Vec<LocatedForm>,
        output: &mut Vec<LocatedForm>,
        bundled: Option<&str>,
    ) -> Result<(), String> {
        for mut form in forms {
            if let Some(lib) = require::required_module_from_expr(&form.value)? {
                if require::is_file_module_name(&lib) {
                    return Err(
                        "module require only accepts bundled libraries; use import for files"
                            .into(),
                    );
                }
                if self.seen.insert(lib.clone()) {
                    let definitions = require::located_module_forms(&lib)?;
                    self.collect(definitions, output, Some(&lib))
                        .map_err(|e| format!("module require '{lib}': {e}"))?;
                }
                continue;
            }
            if let Some(lib) = bundled {
                if lib == "core" {
                    self.core.get_or_insert_with(|| form.span.source_id.clone());
                    // Closed modules link declarations only. A nil operator
                    // snapshot selects distinct's comparison path without
                    // evaluating the library's runtime initializer.
                    if let Some(("defvar", [Value::Symbol(key), Value::MapLiteral(_)])) =
                        declaration(&form.value)
                        && key == require::DISTINCT_OPS
                    {
                        self.names.insert(key.clone());
                        form.value = Value::list(vec![
                            Value::Symbol("defvar".into()),
                            Value::Symbol(key.clone()),
                            Value::Nil,
                        ]);
                        output.push(form);
                        continue;
                    }
                }
                if lib == "clojure" {
                    self.clojure
                        .get_or_insert_with(|| form.span.source_id.clone());
                    if !self.clojure_declaration(&mut form)? {
                        continue;
                    }
                    hide_registries(&mut form.value);
                }
                let Some((op, [Value::Symbol(key), ..])) = declaration(&form.value) else {
                    return Err("library has runtime initializers".into());
                };
                if !matches!(op, "defun" | "defmacro") && !(lib == "clojure" && op == "defvar") {
                    return Err("library has runtime initializers".into());
                }
                self.names.insert(key.clone());
            }
            output.push(form);
        }
        Ok(())
    }

    // clojure-op normally allocates a gensym and records it for later macros.
    // Use a reader-inaccessible key here. The linker adds a unique file id.
    fn clojure_declaration(&mut self, form: &mut LocatedForm) -> Result<bool, String> {
        match declaration(&form.value) {
            Some(("defvar", [Value::Symbol(key), Value::List(init)])) => {
                match (key.as_str(), init.as_slice()) {
                    ("*clojure-ops*", [Value::Symbol(op), Value::MapLiteral(entries)])
                        if op == "local-cell" && entries.is_empty() =>
                    {
                        self.names.insert(key.clone());
                        return Ok(false);
                    }
                    ("*hierarchy*" | "*multifns*", [Value::Symbol(op)])
                        if op == "make-registry" =>
                    {
                        self.names.insert(key.clone());
                    }
                    _ => return Err("unknown clojure state".into()),
                }
            }
            Some(("defvar", _)) => return Err("unexpected clojure initializer".into()),
            Some(("defmacro", [Value::Symbol(key), ..])) if key == "clojure-op" => {
                self.names.insert(key.clone());
                return Ok(false);
            }
            Some(("clojure-op", [Value::Keyword(key), args @ ..])) => {
                let symbol = Value::Symbol(format!("clojure.op.{key}"));
                self.operations
                    .push((Value::Keyword(key.clone()), symbol.clone()));
                let mut definition = vec![Value::Symbol("defun".into()), symbol];
                definition.extend_from_slice(args);
                form.value = Value::list(definition);
            }
            _ => {}
        }
        Ok(true)
    }

    pub fn overrides(&self, form: &LocatedForm, key: &str) -> bool {
        self.clojure.as_ref() == Some(&form.span.source_id)
            && matches!(
                key,
                "first" | "rest" | "cons" | "take" | "drop" | "map" | "filter" | "reduce"
            )
    }
}

// Only direct declarations introduce these private runtime bindings. The
// protocol and multimethod macros still perform their normal validation.
pub(super) fn dispatch_names(expr: &Value) -> Result<Vec<&str>, String> {
    match declaration(expr) {
        Some(("defmulti", [key, _, ..])) => Ok(vec![name(key)?]),
        Some(("defprotocol", [key, methods @ ..])) if !methods.is_empty() => {
            let mut names = vec![name(key)?];
            for method in methods {
                let Value::List(items) = method else {
                    return Err("expected a protocol method with parameters".into());
                };
                let [key, _, ..] = items.as_slice() else {
                    return Err("expected a protocol method with parameters".into());
                };
                names.push(name(key)?);
            }
            Ok(names)
        }
        Some(("defmulti" | "defprotocol", _)) => Err("invalid clojure declaration".into()),
        _ => Ok(Vec::new()),
    }
}
