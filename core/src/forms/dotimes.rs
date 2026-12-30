use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::interpreter::Interpreter;
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) fn binding(args: &[Value]) -> Result<(&String, &Value), &'static str> {
    let Some(binding) = args.first() else {
        return Err("dotimes requires at least a binding form (var count)");
    };
    let Value::List(pair) = binding else {
        return Err("dotimes first argument must be (var count)");
    };
    let [name, init] = pair.as_slice() else {
        return Err("dotimes binding must be (var count)");
    };
    let Value::Symbol(name) = name else {
        return Err("dotimes variable must be a symbol");
    };
    Ok((name, init))
}

/// `dotimes` special form: iterate a fixed number of times.
///
/// Syntax: `(dotimes (var count) body...)`
/// Binds `var` to 0, 1, ..., count-1 and evaluates body for each.
/// Returns Nil.
pub async fn dotimes_form(
    interpreter: &mut Interpreter,
    args: &[Value],
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Option<Value>, EvalFailure> {
    let (var_name, init) = binding(args).map_err(EvalFailure::message)?;
    let count_val = interpreter.eval(init.clone(), env).await?;
    let count = match count_val {
        Value::Integer(n) => {
            if n < 0 {
                return Err("dotimes count must be non-negative".to_string().into());
            }
            n
        }
        _ => return Err("dotimes count must be an integer".to_string().into()),
    };

    let body = &args[1..];
    let mut loop_env = Rc::new(RefCell::new(Environment::iteration(env.clone())));

    let mut ticks = 0;
    for i in 0..count {
        dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
        loop_env
            .borrow_mut()
            .set(var_name.clone(), Value::Integer(i));
        for expr in body {
            interpreter.eval(expr.clone(), &mut loop_env).await?;
        }
    }

    Ok(Some(Value::Nil))
}
