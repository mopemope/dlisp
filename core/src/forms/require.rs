use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::interpreter::Interpreter;
use crate::parser::LocatedForm;
use crate::parser::diagnostics::parse_located_with_diagnostics;
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

// Scope source paths to the future evaluating the file. Other tasks may
// share its Environment, but must not inherit a suspended load's directory.
struct Source {
    env: std::rc::Weak<RefCell<Environment>>,
    dir: PathBuf,
    outer: Option<Rc<Source>>,
}

tokio::task_local! { static SOURCE: Rc<Source>; }

// Snapshot at launch, before the parent can return or enter another file.
pub(crate) fn spawn_with_source(work: impl Future<Output = ()> + 'static) {
    if let Ok(source) = SOURCE.try_with(Rc::clone) {
        tokio::task::spawn_local(SOURCE.scope(source, work));
    } else {
        tokio::task::spawn_local(work);
    }
}

pub(crate) fn active_source_dir(env: &Environment) -> Option<PathBuf> {
    SOURCE
        .try_with(|source| {
            let mut current = Some(source.as_ref());
            while let Some(file) = current {
                if file
                    .env
                    .upgrade()
                    .is_some_and(|owner| std::ptr::eq(owner.as_ptr(), env))
                {
                    return Some(file.dir.clone());
                }
                current = file.outer.as_deref();
            }
            None
        })
        .ok()
        .flatten()
}

pub(super) async fn eval_file(
    interpreter: &mut Interpreter,
    env: &mut Rc<RefCell<Environment>>,
    canonical: &Path,
    forms: Vec<LocatedForm>,
) -> Result<Value, EvalFailure> {
    let Some(dir) = canonical.parent() else {
        return interpreter.eval_module(forms, env).await;
    };
    let source = Rc::new(Source {
        env: Rc::downgrade(env),
        dir: normalize_source_dir(dir),
        outer: SOURCE.try_with(Rc::clone).ok(),
    });
    SOURCE
        .scope(source, interpreter.eval_module(forms, env))
        .await
}

// Recursion must see an in-progress require. Only a successful evaluation
// enters the durable cache. A dropped future releases its reservation too.
struct LoadingFile {
    files: Rc<RefCell<std::collections::HashSet<String>>>,
    key: String,
}

impl Drop for LoadingFile {
    fn drop(&mut self) {
        self.files.borrow_mut().remove(&self.key);
    }
}

pub fn module_forms(module: &str) -> Result<Vec<Value>, String> {
    Ok(located_module_forms(module)?
        .into_iter()
        .map(|form| form.value)
        .collect())
}

pub(crate) fn located_module_forms(module: &str) -> Result<Vec<LocatedForm>, String> {
    let source = dlisp_stdlib::get_module(module).ok_or_else(|| {
        let available = dlisp_stdlib::module_names().join(", ");
        format!(
            "Unknown stdlib module '{}'. Available modules: {}",
            module, available
        )
    })?;

    parse_located_with_diagnostics(format!("<stdlib:{module}>"), source)
        .map_err(|diagnostic| format!("Parse error in stdlib module\n{diagnostic}"))
}

pub(crate) const DISTINCT_OPS: &str = "*distinct-ops*";

/// A comparison that was replaced before require must never be recorded as
/// the default. The AOT compiler also tracks definitions not yet evaluated.
pub(crate) fn library_forms(
    module: &str,
    env: &Environment,
    redefined: impl Fn(&str) -> bool,
) -> Result<Vec<LocatedForm>, String> {
    let mut forms = located_module_forms(module)?;
    if module == "core"
        && crate::builtins::TRACKED_COMPILED_BUILTINS
            .iter()
            .any(|(name, original)| {
                matches!(*name, "=" | "+" | "get" | "assoc")
                    && (redefined(name) || env.get(name) != Some(Value::NativeFunc(*original)))
            })
    {
        for form in &mut forms {
            if let Value::List(xs) = &form.value
                && let [Value::Symbol(op), Value::Symbol(name), _] = xs.as_slice()
                && op == "defvar"
                && name == DISTINCT_OPS
            {
                form.value = Value::list(vec![
                    xs[0].clone(),
                    xs[1].clone(),
                    Value::Map(Default::default()),
                ]);
                break;
            }
        }
    }
    Ok(forms)
}

pub fn is_file_module_name(module: &str) -> bool {
    let path = Path::new(module);
    path.is_absolute()
        || module.starts_with("./")
        || module.starts_with("../")
        || module.contains(".lisp")
}

pub fn normalize_source_dir(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };

    fs::canonicalize(&absolute).unwrap_or(absolute)
}

pub fn resolve_source_path(path: &str, env: &Environment) -> PathBuf {
    let requested = Path::new(path);
    if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        env.current_source_dir().join(requested)
    }
}

pub fn file_module_key(path: &Path) -> String {
    // A symlink may resolve to a non-UTF-8 path. Lossy display would alias
    // distinct inputs and omit one from the compiler's overwrite checks.
    match path.to_str() {
        Some(name) => format!("file:{name}"),
        None => format!("file-bytes:{:x?}", path.as_os_str().as_encoded_bytes()),
    }
}

pub fn file_module_forms(
    module: &str,
    env: &Environment,
) -> Result<(PathBuf, String, Vec<Value>), String> {
    let (path, key) = resolve_file_module(module, env)?;
    let forms = read_file_module(&path, env)?;
    Ok((
        path,
        key,
        forms.into_iter().map(|form| form.value).collect(),
    ))
}

// Resolve aliases before consulting the cache, but only read and parse on a miss.
pub(crate) fn resolve_file_module(
    module: &str,
    env: &Environment,
) -> Result<(PathBuf, String), String> {
    let resolved = resolve_source_path(module, env);
    let canonical = fs::canonicalize(&resolved).map_err(|e| {
        format!(
            "Failed to resolve required file '{}': {}",
            resolved.display(),
            e
        )
    })?;
    let key = file_module_key(&canonical);
    Ok((canonical, key))
}

pub(crate) fn read_file_module(
    canonical: &Path,
    env: &Environment,
) -> Result<Vec<LocatedForm>, String> {
    let content = fs::read_to_string(canonical).map_err(|e| {
        format!(
            "Failed to read required file '{}': {}",
            canonical.display(),
            e
        )
    })?;
    env.record_source(canonical);
    parse_located_with_diagnostics(canonical.display(), &content)
        .map_err(|diagnostic| format!("Parse error in required file\n{diagnostic}"))
}

pub fn literal_module_name(args: &[Value]) -> Result<String, String> {
    if args.len() != 1 {
        return Err("require requires exactly 1 module name argument".to_string());
    }

    match &args[0] {
        Value::String(module) => Ok(module.clone()),
        _ => Err("require requires a string module name".to_string()),
    }
}

pub fn required_module_from_expr(expr: &Value) -> Result<Option<String>, String> {
    let Value::List(list) = expr else {
        return Ok(None);
    };
    if !matches!(list.first(), Some(Value::Symbol(s)) if s == "require") {
        return Ok(None);
    }
    literal_module_name(&list[1..]).map(Some)
}

pub async fn require_form(
    interpreter: &mut Interpreter,
    args: &[Value],
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Option<Value>, EvalFailure> {
    if args.len() != 1 {
        return Err(EvalFailure::message(
            "require requires exactly 1 module name argument",
        ));
    }

    let module_val = interpreter.eval(args[0].clone(), env).await?;
    let module = match module_val {
        Value::String(module) => module,
        _ => return Err("require requires a string module name".to_string().into()),
    };

    if is_file_module_name(&module) {
        let (canonical, key) = resolve_file_module(&module, &env.borrow())?;
        if env.borrow().has_loaded_module(&key) {
            return Ok(Some(Value::String(module)));
        }

        let forms = read_file_module(&canonical, &env.borrow())?;
        let loading = LoadingFile {
            files: env.borrow().loading_files.clone(),
            key,
        };
        loading.files.borrow_mut().insert(loading.key.clone());
        let result = eval_file(interpreter, env, &canonical, forms).await?;
        env.borrow_mut().mark_loaded_module(&loading.key);
        return Ok(Some(result));
    }

    if env.borrow().has_loaded_module(&module) {
        return Ok(Some(Value::String(module)));
    }

    let forms = library_forms(&module, &env.borrow(), |_| false)?;
    let result = interpreter.eval_library(&module, forms, env).await?;

    // Publishing a child frame would replace any same-named global JIT
    // slot with the caller's lexical value, even after the frame exits.
    if module == "clojure"
        && env.borrow().parent.is_none()
        && env.borrow().compilation_sources.is_none()
    {
        // Include earlier user definitions as well as the module's data.
        // Keep the standard library's own direct call bindings intact.
        let pending: Vec<_> = env
            .borrow()
            .values
            .iter()
            .filter(|(name, _)| !env.borrow().published(name))
            .filter(|(name, v)| match v {
                Value::UserFunc {
                    jit_code: Some(code),
                    ..
                } => interpreter.jit.is_user_definition(name, *code),
                Value::NativeFunc(_) | Value::UserFunc { .. } | Value::Macro { .. } => false,
                _ => name.as_str() != "*clojure-ops*",
            })
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        for (name, value) in pending {
            if let Value::UserFunc {
                jit_code: Some(code),
                ..
            } = value
            {
                interpreter
                    .jit
                    .publish_function(&name, &name, code, &mut env.borrow_mut())?;
            } else if let Some(root) = interpreter.global_value(&value) {
                interpreter
                    .jit
                    .publish(&name, root, &mut env.borrow_mut())?;
            }
        }
    }
    env.borrow_mut().mark_loaded_module(&module);
    Ok(Some(result))
}
