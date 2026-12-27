use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::forms::registry::{FormFuture, SpecialForm};
use crate::interpreter::Interpreter;
use std::cell::RefCell;
use std::rc::Rc;

/// Check the entire header before any initializer is evaluated.
pub(crate) fn loop_bindings(args: &[Value]) -> Result<Vec<(&String, &Value)>, &'static str> {
    if args.len() < 2 {
        return Err("loop requires bindings and a body: (loop [name init ...] body...)");
    }
    let (pairs, tail) = match &args[0] {
        Value::List(items) | Value::Vector(items) => items.as_chunks::<2>(),
        _ => return Err("loop bindings must be a list or vector of name/init pairs"),
    };
    if !tail.is_empty() {
        return Err("loop bindings must contain an even number of name/init forms");
    }
    pairs
        .iter()
        .map(|[name, init]| match name {
            Value::Symbol(name) => Ok((name, init)),
            _ => Err("loop binding name must be a symbol"),
        })
        .collect()
}

pub(crate) fn recur_arity_error(expected: usize, actual: usize) -> String {
    format!("recur expects {expected} argument(s), got {actual}")
}

/// `(loop [name init ...] body...)`
///
/// Evaluates `init` expressions in order, binds them in a fresh scope, and
/// evaluates the body. A `(recur expr ...)` anywhere in the body aborts the
/// current iteration, rebinds every name to the corresponding expression
/// value, and restarts the body. The loop yields the last body value of the
/// iteration that did not recur.
pub struct LoopForm;

impl SpecialForm for LoopForm {
    fn call<'a>(
        &self,
        interp: &'a mut Interpreter,
        args: &'a [Value],
        env: &'a mut Rc<RefCell<Environment>>,
    ) -> FormFuture<'a> {
        let args = args.to_vec();
        Box::pin(async move {
            let bindings = loop_bindings(&args).map_err(EvalFailure::message)?;
            let mut loop_env = Environment::new(Some(env.clone()));
            for &(name, init) in &bindings {
                let val = interp.eval(init.clone(), env).await?;
                loop_env.set(name.clone(), val);
            }
            let mut loop_env = Rc::new(RefCell::new(loop_env));
            let body = &args[1..];

            let mut ticks = 0;
            loop {
                dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                let mut last = Value::Nil;
                let mut recurred = false;
                for expr in body {
                    match interp.eval(expr.clone(), &mut loop_env).await {
                        Ok(val) => last = val,
                        Err(EvalFailure::Recur(new_vals)) => {
                            if new_vals.len() != bindings.len() {
                                return Err(EvalFailure::message(recur_arity_error(
                                    bindings.len(),
                                    new_vals.len(),
                                )));
                            }
                            {
                                let mut borrowed = loop_env.borrow_mut();
                                for (&(name, _), val) in bindings.iter().zip(new_vals) {
                                    borrowed.set(name.clone(), val);
                                }
                            }
                            interp.local_session.cycles.borrow_mut().scope(&loop_env);
                            recurred = true;
                            break;
                        }
                        Err(other) => return Err(other),
                    }
                }
                // A pass over the whole body without recur exits the loop.
                if !recurred {
                    return Ok(Some(last));
                }
            }
        })
    }
}

/// `(recur expr ...)`: abort the current iteration and rebind the nearest
/// enclosing `loop`.
pub struct RecurForm;

impl SpecialForm for RecurForm {
    fn call<'a>(
        &self,
        interp: &'a mut Interpreter,
        args: &'a [Value],
        env: &'a mut Rc<RefCell<Environment>>,
    ) -> FormFuture<'a> {
        let args = args.to_vec();
        Box::pin(async move {
            let mut vals = Vec::with_capacity(args.len());
            for arg in &args {
                vals.push(interp.eval(arg.clone(), env).await?);
            }
            Err(EvalFailure::Recur(vals))
        })
    }
}
