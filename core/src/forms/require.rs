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
    format!("file:{}", path.display())
}

pub fn file_module_forms(
    module: &str,
    env: &Environment,
) -> Result<(PathBuf, String, Vec<Value>), String> {
    let (path, key, forms) = located_file_module_forms(module, env)?;
    Ok((
        path,
        key,
        forms.into_iter().map(|form| form.value).collect(),
    ))
}

pub(crate) fn located_file_module_forms(
    module: &str,
    env: &Environment,
) -> Result<(PathBuf, String, Vec<LocatedForm>), String> {
    let resolved = resolve_source_path(module, env);
    let canonical = fs::canonicalize(&resolved).map_err(|e| {
        format!(
            "Failed to resolve required file '{}': {}",
            resolved.display(),
            e
        )
    })?;
    let content = fs::read_to_string(&canonical).map_err(|e| {
        format!(
            "Failed to read required file '{}': {}",
            canonical.display(),
            e
        )
    })?;
    env.record_source(&canonical);
    let forms = parse_located_with_diagnostics(canonical.display(), &content)
        .map_err(|diagnostic| format!("Parse error in required file\n{diagnostic}"))?;
    let key = file_module_key(&canonical);
    Ok((canonical, key, forms))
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
        let (canonical, key, forms) = {
            let borrowed = env.borrow();
            located_file_module_forms(&module, &borrowed)?
        };

        if env.borrow().has_loaded_module(&key) {
            return Ok(Some(Value::String(module)));
        }

        env.borrow_mut().mark_loaded_module(&key);
        if let Some(parent) = canonical.parent() {
            env.borrow_mut()
                .push_source_dir(normalize_source_dir(parent));
        }

        let result = interpreter.eval_module(forms, env).await;

        if canonical.parent().is_some() {
            env.borrow_mut().pop_source_dir();
        }

        if result.is_err() {
            env.borrow_mut().unmark_loaded_module(&key);
        }

        return result.map(Some);
    }

    if env.borrow().has_loaded_module(&module) {
        return Ok(Some(Value::String(module)));
    }

    let forms = located_module_forms(&module)?;
    let previous = interpreter
        .jit
        .loading_library(matches!(module.as_str(), "core" | "clojure"));
    let result = interpreter.eval_module(forms, env).await;
    interpreter.jit.loading_library(previous);
    let result = result?;

    if module == "clojure" && env.borrow().compilation_sources.is_none() {
        // Include earlier user definitions as well as the module's data.
        // Keep the standard library's own direct call bindings intact.
        let pending: Vec<_> = env
            .borrow()
            .values
            .iter()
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
    if module == "core"
        && let Some(report) = interpreter.local_session.jit_explanation.get()
    {
        report.enable_closures();
    }
    env.borrow_mut().mark_loaded_module(&module);
    Ok(Some(result))
}
