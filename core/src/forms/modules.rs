//! Experimental file imports. Resolve a closed graph before running any
//! initializers. Only completed units enter the environment's persistent cache.
use crate::ast::Value;
use crate::codegen::forms::binding_uses::free_variables;
use crate::environment::Environment;
use crate::forms::registry::{FormFuture, SpecialForm};
use crate::forms::require::resolve_source_path;
use crate::interpreter::{Interpreter, default_env};
use crate::parser::LocatedForm;
use crate::parser::diagnostics::parse_located_with_diagnostics;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

mod resolve;
type Bindings = BTreeMap<String, Binding>;

#[derive(Clone, Debug, PartialEq)]
enum Binding {
    Function(String, Vec<Value>),
    Constant(Value),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Imports {
    loaded: HashMap<PathBuf, Bindings>,
    functions: HashMap<String, Value>,
    aliases: HashSet<String>,
    pub(crate) published: HashSet<String>,
}

impl Imports {
    pub(crate) fn has_aliases(&self) -> bool {
        !self.aliases.is_empty()
    }

    pub(crate) fn reserved(&self, name: &str) -> bool {
        self.aliases.contains(name)
            || name
                .split_once('/')
                .is_some_and(|(a, _)| self.aliases.contains(a))
    }
    pub(crate) fn validate(
        &self,
        op: &str,
        args: &[Value],
        is_local: impl Fn(&str) -> bool,
    ) -> Result<(), String> {
        if self.aliases.is_empty() {
            return Ok(());
        }
        let stride = match op {
            "setq" => 2,
            "defun" | "defvar" | "defmacro" => args.len().max(1),
            _ => return Ok(()),
        };
        for target in args.iter().step_by(stride) {
            if let Value::Symbol(key) = target
                && self.reserved(key)
                && !(op == "setq" && is_local(key))
            {
                return Err(format!("cannot redefine imported name '{key}'"));
            }
        }
        Ok(())
    }
}

fn declaration(expr: &Value) -> Option<(&str, &[Value])> {
    if let Value::List(items) = expr
        && let [Value::Symbol(op), args @ ..] = items.as_slice()
    {
        Some((op, args))
    } else {
        None
    }
}

pub(crate) fn import_args(expr: &Value) -> Option<&[Value]> {
    declaration(expr).and_then(|(op, args)| (op == "import").then_some(args))
}

fn name(value: &Value) -> Result<&str, String> {
    match value {
        Value::Symbol(s) if !s.contains('/') && s != "&rest" => Ok(s),
        _ => Err(format!("expected an unqualified module name, got {value}")),
    }
}

fn local_name(value: &Value) -> Result<&str, String> {
    match value {
        Value::Symbol(s) if s != "&rest" => Ok(s),
        _ => Err(format!("expected a local binding name, got {value}")),
    }
}

fn request(args: &[Value]) -> Result<(&str, &str), String> {
    let [Value::String(path), Value::Keyword(keyword), alias] = args else {
        return Err("expected (import \"local-file\" :as alias)".into());
    };
    if keyword != "as" || path.is_empty() || path.contains("://") {
        return Err("import requires a literal local path and :as alias".into());
    }
    Ok((path, name(alias)?))
}

pub(crate) const INTERNAL_PREFIX: &str = "dlisp.mod.";

struct Unit {
    id: usize,
    path: PathBuf,
    exports: Bindings,
    dependencies: Vec<String>,
    forms: Vec<LocatedForm>,
}

struct Graph<'a> {
    loaded: &'a HashMap<PathBuf, Bindings>,
    visiting: Vec<PathBuf>,
    ready: HashMap<PathBuf, Bindings>,
    units: Vec<Unit>,
}

impl Graph<'_> {
    fn visit(&mut self, path: &Path) -> Result<Bindings, String> {
        let path = fs::canonicalize(path).map_err(|e| format!("import {}: {e}", path.display()))?;
        if let Some(done) = self.loaded.get(&path).or_else(|| self.ready.get(&path)) {
            return Ok(done.clone());
        }
        if self.visiting.contains(&path) {
            let chain = self
                .visiting
                .iter()
                .chain([&path])
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>();
            return Err(format!("import cycle: {}", chain.join(" -> ")));
        }
        if self.visiting.len() >= 128 {
            return Err("import depth exceeds 128".into());
        }
        if !path.is_file() {
            return Err(format!("import requires a local file: {}", path.display()));
        }
        let content =
            fs::read_to_string(&path).map_err(|e| format!("import {}: {e}", path.display()))?;
        let forms =
            parse_located_with_diagnostics(path.display(), &content).map_err(|e| e.to_string())?;
        self.visiting.push(path.clone());
        let unit = self
            .link(&path, forms)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        self.visiting.pop();
        let exports = unit.exports.clone();
        self.ready.insert(path, exports.clone());
        self.units.push(unit);
        Ok(exports)
    }

    fn link(&mut self, path: &Path, forms: Vec<LocatedForm>) -> Result<Unit, String> {
        // A fresh id also isolates compiled definitions from failed attempts.
        // The reader doesn't accept dots in symbols.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut bindings = Bindings::new();
        let mut aliases = HashMap::new();
        let mut public = Vec::new();
        let mut dependencies = Vec::new();
        let mut functions = Vec::new();
        let mut init = Vec::new();
        let builtins = default_env();
        let registry = crate::forms::registry::standard_registry();
        for form in forms {
            match declaration(&form.value) {
                Some(("import", args)) => {
                    let (file, alias) = request(args)?;
                    if aliases
                        .insert(alias.to_owned(), form.span.range.start)
                        .is_some()
                        || bindings.contains_key(alias)
                        || registry.get(alias).is_some()
                        || builtins.borrow().get(alias).is_some()
                    {
                        return Err(format!("duplicate module alias '{alias}'"));
                    }
                    for (key, binding) in self.visit(&path.parent().unwrap().join(file))? {
                        if let Binding::Function(internal, ..) = &binding {
                            dependencies.push(internal.clone())
                        }
                        bindings.insert(format!("{alias}/{key}"), binding);
                    }
                }
                Some(("export", args)) if !args.is_empty() => {
                    for arg in args {
                        public.push(name(arg)?.to_owned())
                    }
                }
                Some((op @ ("defun" | "defvar"), [key, rest @ ..])) => {
                    let key = name(key)?;
                    if aliases.contains_key(key)
                        || bindings.contains_key(key)
                        || registry.get(key).is_some()
                        || builtins.borrow().get(key).is_some()
                    {
                        return Err(format!("duplicate or reserved module binding '{key}'"));
                    }
                    let binding = match (op, rest) {
                        ("defun", [Value::List(params), _, ..]) => {
                            let internal = format!("{INTERNAL_PREFIX}{id}.{key}.");
                            Binding::Function(internal, params.to_vec())
                        }
                        (
                            "defvar",
                            [
                                v @ (Value::Nil
                                | Value::Bool(_)
                                | Value::Integer(_)
                                | Value::Float(_)
                                | Value::String(_)
                                | Value::Keyword(_)),
                            ],
                        ) => Binding::Constant(v.clone()),
                        _ => return Err(format!("unsupported module definition: {}", form.value)),
                    };
                    bindings.insert(key.to_owned(), binding);
                    if op == "defun" {
                        functions.push((key.to_owned(), form));
                    }
                }
                Some(("export" | "defmacro" | "defun" | "defvar", _)) => {
                    return Err(format!("invalid module declaration: {}", form.value));
                }
                _ => init.push(form),
            }
        }
        let mut exports = Bindings::new();
        for key in public {
            let binding = bindings
                .get(&key)
                .ok_or_else(|| format!("undefined export '{key}'"))?;
            if exports.insert(key.clone(), binding.clone()).is_some() {
                return Err(format!("duplicate export '{key}'"));
            }
        }
        if exports.is_empty() {
            return Err("module requires an explicit export".into());
        }
        // Own definitions can refer forward, but each import is visible only
        // from its declaration, even after functions are hoisted above initializers.
        let names_at = |form: &LocatedForm| resolve::Names {
            bindings: &bindings,
            aliases: &aliases,
            position: form.span.range.start,
        };
        let mut output = Vec::new();
        for (key, mut form) in functions {
            let names = names_at(&form);
            let Value::List(items) = &mut form.value else {
                unreachable!()
            };
            let Binding::Function(internal, params) = &bindings[&key] else {
                unreachable!()
            };
            *items.get_mut(1).unwrap() = Value::Symbol(internal.clone());
            let locals = params
                .iter()
                .map(|p| local_name(p).map(str::to_owned))
                .collect::<Result<HashSet<_>, _>>()?;
            if locals.len() != params.len() {
                return Err(format!("duplicate parameter in '{key}'"));
            }
            for expr in items.iter_mut().skip(3) {
                resolve::expression(expr, &names, &locals)?;
            }
            output.push(form);
        }
        for mut expr in init {
            let names = names_at(&expr);
            resolve::expression(&mut expr.value, &names, &HashSet::new())?;
            output.push(expr);
        }
        Ok(Unit {
            id,
            path: path.into(),
            exports,
            dependencies,
            forms: output,
        })
    }
}

/// Validate literal entry imports in source order. Only cache the graph's
/// exports and aliases. Never expand forms, collect AOT code or run initializers.
pub fn check_imports(
    file: &Path,
    forms: &[LocatedForm],
) -> Result<(), (std::ops::Range<usize>, String)> {
    let env = default_env();
    let mut env = env.borrow_mut();
    if let Some(parent) = file.parent() {
        env.push_source_dir(crate::forms::require::normalize_source_dir(parent));
    }
    let mut defined = HashSet::new();
    for form in forms {
        let Some((op, args)) = declaration(&form.value) else {
            continue;
        };
        let at_form = |message| (form.span.range.clone(), message);
        if op == "import" {
            let plan = plan(args, &env, defined.iter()).map_err(at_form)?;
            for unit in plan.units {
                env.imports.loaded.insert(unit.path, unit.exports);
            }
            env.imports.aliases.insert(plan.alias);
        } else {
            env.imports.validate(op, args, |_| false).map_err(at_form)?;
            if matches!(op, "defun" | "defvar" | "defmacro")
                && let [Value::Symbol(key), _, ..] = args
            {
                defined.insert(key.as_str());
            }
        }
    }
    Ok(())
}

pub(crate) struct Plan {
    units: Vec<Unit>,
    alias: String,
    exports: Bindings,
}

pub(crate) fn plan(
    args: &[Value],
    env: &Environment,
    defined: impl Iterator<Item = impl AsRef<str>>,
) -> Result<Plan, String> {
    let (path, alias) = request(args)?;
    let conflicts = |s: &str| {
        s == alias
            || s.strip_prefix(alias)
                .is_some_and(|suffix| suffix.starts_with('/'))
    };
    if env.imports.reserved(alias)
        || env.values.keys().any(|s| conflicts(s))
        || defined.into_iter().any(|s| conflicts(s.as_ref()))
        || crate::forms::registry::standard_registry()
            .get(alias)
            .is_some()
    {
        return Err(format!("import alias conflict: '{alias}'"));
    }
    let mut graph = Graph {
        loaded: &env.imports.loaded,
        visiting: vec![],
        ready: HashMap::new(),
        units: vec![],
    };
    let exports = graph.visit(&resolve_source_path(path, env))?;
    let exports = exports
        .into_iter()
        .map(|(key, binding)| (format!("{alias}/{key}"), binding))
        .collect();
    let plan = Plan {
        units: graph.units,
        alias: alias.into(),
        exports,
    };
    for value in env.values.values() {
        if let Value::UserFunc {
            args,
            rest_param,
            body,
            ..
        } = value
        {
            let mut params = args.clone();
            params.extend(rest_param.iter().cloned());
            plan.check_prior_uses(body, &params)?;
        }
    }
    Ok(plan)
}

// Each alias gets a callable with its own registered signature. Its only
// dependency is the private, canonical function, shared across imports.
fn wrapper(key: &str, internal: &str, params: &[Value]) -> Value {
    let mut call = vec![Value::Symbol(internal.into())];
    call.extend_from_slice(params);
    Value::list(vec![
        Value::Symbol("defun".into()),
        Value::Symbol(key.into()),
        Value::List(params.to_vec().into()),
        Value::List(call.into()),
    ])
}

impl Plan {
    fn check_prior_uses(&self, body: &[Value], params: &[String]) -> Result<(), String> {
        for used in free_variables(body, params) {
            if self.exports.contains_key(&used) {
                return Err(format!("'{used}' used before import"));
            }
        }
        Ok(())
    }

    pub(crate) fn collect(
        self,
        env: &mut Environment,
        output: &mut Vec<Value>,
        mut record: impl FnMut(&LocatedForm) -> Result<(), String>,
    ) -> Result<(), String> {
        // AOT normally hoists function declarations. An import must not
        // retroactively resolve uses preceding its initialization.
        for expr in output.iter() {
            if let Some(("defun", [_, params, body @ ..])) = declaration(expr) {
                let mut names = Vec::new();
                crate::forms::defun::collect_pattern_names(params, &mut names);
                self.check_prior_uses(body, &names)?;
            } else {
                self.check_prior_uses(std::slice::from_ref(expr), &[])?;
            }
        }
        for unit in self.units {
            env.record_source(&unit.path);
            env.imports.loaded.insert(unit.path, unit.exports);
            // Compile initializers under the same isolated global scope as
            // module functions, but call them at the import site.
            let init_name = Value::Symbol(format!("{INTERNAL_PREFIX}{}.init..", unit.id));
            let mut init = vec![
                Value::Symbol("defun".into()),
                init_name.clone(),
                Value::list(vec![]),
            ];
            for form in unit.forms {
                record(&form)?;
                if matches!(declaration(&form.value), Some(("defun", _))) {
                    output.push(form.value);
                } else {
                    init.push(form.value);
                }
            }
            if init.len() > 3 {
                output.push(Value::List(init.into()));
                output.push(Value::list(vec![init_name]));
            }
        }
        for (key, binding) in self.exports {
            env.imports.published.insert(key.clone());
            match binding {
                Binding::Function(internal, params) => {
                    output.push(wrapper(&key, &internal, &params))
                }
                Binding::Constant(value) => {
                    output.push(Value::list(vec![
                        Value::Symbol("defvar".into()),
                        Value::Symbol(key.clone()),
                        value.clone(),
                    ]));
                    env.set(key, value);
                }
            }
        }
        env.imports.aliases.insert(self.alias);
        Ok(())
    }
}

pub struct ImportForm;
impl SpecialForm for ImportForm {
    fn call<'a>(
        &self,
        i: &'a mut Interpreter,
        args: &'a [Value],
        env: &'a mut Rc<RefCell<Environment>>,
    ) -> FormFuture<'a> {
        Box::pin(async move {
            let plan = plan(args, &env.borrow(), std::iter::empty::<&str>())?;
            for unit in plan.units {
                let mut scope = default_env();
                for dep in unit.dependencies {
                    let f = env.borrow().imports.functions[&dep].clone();
                    scope.borrow_mut().set(dep, f);
                }
                i.eval_module(unit.forms, &mut scope).await?;
                let mut root = env.borrow_mut();
                for binding in unit.exports.values() {
                    if let Binding::Function(internal, ..) = binding {
                        root.imports
                            .functions
                            .insert(internal.clone(), scope.borrow().get(internal).unwrap());
                    }
                }
                root.imports.loaded.insert(unit.path, unit.exports);
            }
            let mut scope = default_env();
            let mut public = HashMap::new();
            for (key, binding) in plan.exports {
                let value = match binding {
                    Binding::Function(internal, params) => {
                        let f = env.borrow().imports.functions[&internal].clone();
                        scope.borrow_mut().set(internal.clone(), f);
                        i.eval(wrapper(&key, &internal, &params), &mut scope)
                            .await?;
                        scope.borrow().get(&key).unwrap()
                    }
                    Binding::Constant(v) => v,
                };
                public.insert(key, value);
            }
            let mut root = env.borrow_mut();
            root.imports.aliases.insert(plan.alias);
            root.imports.published.extend(public.keys().cloned());
            root.values.extend(public);
            Ok(Some(Value::Nil))
        })
    }
}
pub struct ExportForm;
impl SpecialForm for ExportForm {
    fn call<'a>(
        &self,
        _: &'a mut Interpreter,
        _: &'a [Value],
        _: &'a mut Rc<RefCell<Environment>>,
    ) -> FormFuture<'a> {
        Box::pin(async {
            Err("export is only valid at module top level"
                .to_string()
                .into())
        })
    }
}
