use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::interpreter::Interpreter;
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) const INVALID_COLLECTION_ERROR: &str =
    "dolist requires a list or vector to iterate over";

pub(crate) fn binding(args: &[Value]) -> Result<(&String, &Value), &'static str> {
    let Some(binding) = args.first() else {
        return Err("dolist requires at least a binding form (var list-expr)");
    };
    let Value::List(pair) = binding else {
        return Err("dolist first argument must be (var list-expr)");
    };
    let [name, init] = pair.as_slice() else {
        return Err("dolist binding must be (var list-expr)");
    };
    let Value::Symbol(name) = name else {
        return Err("dolist variable must be a symbol");
    };
    Ok((name, init))
}

/// `dolist` special form: iterate over elements of a list.
///
/// Syntax: `(dolist (var list-expr) body...)`
/// Binds `var` to each element of the list and evaluates body for each.
/// Returns Nil.
pub async fn dolist_form(
    interpreter: &mut Interpreter,
    args: &[Value],
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Option<Value>, EvalFailure> {
    let (var_name, init) = binding(args).map_err(EvalFailure::message)?;
    let list_val = interpreter.eval(init.clone(), env).await?;
    let elements = match list_val {
        Value::List(l) => l,
        Value::Vector(v) => v,
        Value::Nil => Vec::new().into(),
        _ => return Err(INVALID_COLLECTION_ERROR.to_string().into()),
    };

    let body = &args[1..];

    let mut ticks = 0;
    for elem in elements {
        dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
        let mut scope = Environment::new(Some(env.clone()));
        scope.set(var_name.clone(), elem);
        let mut loop_env = Rc::new(RefCell::new(scope));
        for expr in body {
            interpreter.eval(expr.clone(), &mut loop_env).await?;
        }
    }

    Ok(Some(Value::Nil))
}
