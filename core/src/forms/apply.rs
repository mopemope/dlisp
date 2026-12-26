use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::interpreter::Interpreter;
use std::cell::RefCell;
use std::rc::Rc;

pub async fn apply_form(
    interpreter: &mut Interpreter,
    args: &[Value],
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Option<Value>, EvalFailure> {
    apply_scoped(interpreter, args, env, false).await
}

pub(super) async fn apply_scoped(
    interpreter: &mut Interpreter,
    args: &[Value],
    env: &mut Rc<RefCell<Environment>>,
    transactional: bool,
) -> Result<Option<Value>, EvalFailure> {
    if args.len() < 2 {
        return Err(EvalFailure::message(
            "apply requires at least 2 arguments (function and a list of arguments)",
        ));
    }

    // Evaluate the function
    let func_val = interpreter.eval(args[0].clone(), env).await?;

    // Evaluate the rest of the arguments to build the final argument list
    let mut eval_args = Vec::with_capacity(args.len() - 1);

    // For apply, all but the last argument are evaluated and pushed verbatim.
    // The final sequence is spread without re-evaluating its elements.
    for arg in args.iter().take(args.len() - 1).skip(1) {
        eval_args.push(interpreter.eval(arg.clone(), env).await?);
    }

    let last_arg = interpreter.eval(args[args.len() - 1].clone(), env).await?;
    // Compiled apply first traverses the evaluated call, then its spread tail.
    if args.len() >= 256 {
        dlisp_runtime::http_cancel::check()?;
    }
    match last_arg {
        Value::List(items) | Value::Vector(items) => {
            let mut ticks = eval_args.len() as u8;
            eval_args.reserve(items.len());
            for item in items {
                dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                eval_args.push(item);
            }
        }
        Value::Nil => {}
        _ => {
            return Err("apply requires the last argument to be a list or vector"
                .to_string()
                .into());
        }
    }

    let call = interpreter.apply(func_val, eval_args, env);
    let res = if transactional {
        dlisp_runtime::concurrency::in_transaction(call).await?
    } else {
        call.await?
    };
    Ok(Some(res))
}
