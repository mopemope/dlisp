use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::forms::require::{normalize_source_dir, resolve_source_path};
use crate::interpreter::Interpreter;
use crate::parser::diagnostics::parse_located_with_diagnostics;
use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

pub async fn load_form(
    interpreter: &mut Interpreter,
    args: &[Value],
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Option<Value>, EvalFailure> {
    if args.is_empty() {
        return Err("load requires a string argument representing the file path"
            .to_string()
            .into());
    }

    let path_val = interpreter.eval(args[0].clone(), env).await?;

    let path = match path_val {
        Value::String(s) => s,
        _ => return Err("load requires a string file path".to_string().into()),
    };

    let resolved = {
        let borrowed = env.borrow();
        resolve_source_path(&path, &borrowed)
    };

    let content = match fs::read_to_string(&resolved) {
        Ok(c) => c,
        Err(e) => {
            return Err(EvalFailure::message(format!(
                "Failed to read file '{}': {}",
                resolved.display(),
                e
            )));
        }
    };
    let canonical = fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
    env.borrow().record_source(&canonical);
    let forms =
        parse_located_with_diagnostics(resolved.display(), &content).map_err(|diagnostic| {
            EvalFailure::message(format!("Parse error in loaded file\n{diagnostic}"))
        })?;

    if let Some(parent) = canonical.parent() {
        env.borrow_mut()
            .push_source_dir(normalize_source_dir(parent));
    }
    let result = interpreter.eval_module(forms, env).await;
    if canonical.parent().is_some() {
        env.borrow_mut().pop_source_dir();
    }
    result.map(Some)
}
