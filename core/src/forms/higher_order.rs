use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::interpreter::Interpreter;
use futures::future::LocalBoxFuture;
use std::cell::RefCell;
use std::rc::Rc;

/// Higher-order forms validate arity before evaluating any operand.
pub(crate) fn arity_error(op: &str) -> String {
    match op {
        "update" => "update requires at least 3 arguments: (update map key func arg1 ...)".into(),
        "reduce" => "reduce requires exactly 3 arguments: (reduce func init list)".into(),
        "sort-by" => "sort-by requires exactly 2 arguments".into(),
        "map-keys" | "map-vals" => format!("{op} requires exactly 2 arguments: ({op} func map)"),
        _ => format!("{op} requires exactly 2 arguments: ({op} func list)"),
    }
}

// Compiled callbacks run after the input was collected, which checks
// cancellation for each full batch. Match that first check even when
// some/every/find could short-circuit on the first element.
fn check_input(len: usize) -> Result<(), String> {
    if len >= 256 {
        dlisp_runtime::http_cancel::check()?;
    }
    Ok(())
}

pub fn map_form<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.len() != 2 {
            return Err(arity_error("map").into());
        }

        let func = interpreter.eval(args[0].clone(), env).await?;
        let list_val = interpreter.eval(args[1].clone(), env).await?;

        match list_val {
            Value::List(list) => {
                let mut result = Vec::with_capacity(list.len());
                check_input(list.len())?;
                let mut ticks = 0;
                for item in list {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    let val = interpreter.apply(func.clone(), vec![item], env).await?;
                    result.push(val);
                }
                Ok(Some(Value::List(result.into())))
            }
            Value::Vector(list) => {
                let mut result = Vec::with_capacity(list.len());
                check_input(list.len())?;
                let mut ticks = 0;
                for item in list {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    let val = interpreter.apply(func.clone(), vec![item], env).await?;
                    result.push(val);
                }
                Ok(Some(Value::Vector(result.into())))
            }
            Value::Nil => Ok(Some(Value::Nil)),
            val => Err(format!(
                "map expects a list or vector as the second argument, got: {}",
                val
            )
            .into()),
        }
    })
}

pub fn filter_form<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.len() != 2 {
            return Err(arity_error("filter").into());
        }

        let func = interpreter.eval(args[0].clone(), env).await?;
        let list_val = interpreter.eval(args[1].clone(), env).await?;

        match list_val {
            Value::List(list) => {
                let mut result = Vec::with_capacity(list.len());
                check_input(list.len())?;
                let mut ticks = 0;
                for item in list {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    let val = interpreter
                        .apply(func.clone(), vec![item.clone()], env)
                        .await?;
                    if val.is_truthy() {
                        result.push(item);
                    }
                }
                Ok(Some(Value::List(result.into())))
            }
            Value::Vector(list) => {
                let mut result = Vec::with_capacity(list.len());
                check_input(list.len())?;
                let mut ticks = 0;
                for item in list {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    let val = interpreter
                        .apply(func.clone(), vec![item.clone()], env)
                        .await?;
                    if val.is_truthy() {
                        result.push(item);
                    }
                }
                Ok(Some(Value::Vector(result.into())))
            }
            Value::Nil => Ok(Some(Value::Nil)),
            val => Err(format!(
                "filter expects a list or vector as the second argument, got: {}",
                val
            )
            .into()),
        }
    })
}

pub fn reduce_form<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.len() != 3 {
            return Err(arity_error("reduce").into());
        }

        let func = interpreter.eval(args[0].clone(), env).await?;
        let mut acc = interpreter.eval(args[1].clone(), env).await?;
        let list_val = interpreter.eval(args[2].clone(), env).await?;

        match list_val {
            Value::List(list) | Value::Vector(list) => {
                check_input(list.len())?;
                let mut ticks = 0;
                for item in list {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    acc = interpreter
                        .apply(func.clone(), vec![acc, item], env)
                        .await?;
                }
                Ok(Some(acc))
            }
            Value::Nil => Ok(Some(acc)),
            val => Err(format!(
                "reduce expects a list or vector as the third argument, got: {}",
                val
            )
            .into()),
        }
    })
}

pub fn some_form<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.len() != 2 {
            return Err(arity_error("some").into());
        }

        let func = interpreter.eval(args[0].clone(), env).await?;
        let list_val = interpreter.eval(args[1].clone(), env).await?;

        match list_val {
            Value::List(list) | Value::Vector(list) => {
                check_input(list.len())?;
                let mut ticks = 0;
                for item in list {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    let val = interpreter.apply(func.clone(), vec![item], env).await?;
                    if val.is_truthy() {
                        return Ok(Some(val));
                    }
                }
                Ok(Some(Value::Nil))
            }
            Value::Nil => Ok(Some(Value::Nil)),
            val => Err(format!(
                "some expects a list or vector as the second argument, got: {}",
                val
            )
            .into()),
        }
    })
}

pub fn every_form<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.len() != 2 {
            return Err(arity_error("every").into());
        }

        let func = interpreter.eval(args[0].clone(), env).await?;
        let list_val = interpreter.eval(args[1].clone(), env).await?;

        match list_val {
            Value::List(list) | Value::Vector(list) => {
                check_input(list.len())?;
                let mut ticks = 0;
                for item in list {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    let val = interpreter.apply(func.clone(), vec![item], env).await?;
                    if !val.is_truthy() {
                        return Ok(Some(Value::Bool(false)));
                    }
                }
                Ok(Some(Value::Bool(true)))
            }
            Value::Nil => Ok(Some(Value::Bool(true))),
            val => Err(format!(
                "every expects a list or vector as the second argument, got: {}",
                val
            )
            .into()),
        }
    })
}

pub fn find_form<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.len() != 2 {
            return Err(arity_error("find").into());
        }

        let func = interpreter.eval(args[0].clone(), env).await?;
        let list_val = interpreter.eval(args[1].clone(), env).await?;

        match list_val {
            Value::List(list) | Value::Vector(list) => {
                check_input(list.len())?;
                let mut ticks = 0;
                for item in list {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    let val = interpreter
                        .apply(func.clone(), vec![item.clone()], env)
                        .await?;
                    if val.is_truthy() {
                        return Ok(Some(item));
                    }
                }
                Ok(Some(Value::Nil))
            }
            Value::Nil => Ok(Some(Value::Nil)),
            val => Err(format!(
                "find expects a list or vector as the second argument, got: {}",
                val
            )
            .into()),
        }
    })
}

pub fn for_each_form<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.len() != 2 {
            return Err(arity_error("for-each").into());
        }

        let func = interpreter.eval(args[0].clone(), env).await?;
        let list_val = interpreter.eval(args[1].clone(), env).await?;

        match list_val {
            Value::List(list) | Value::Vector(list) => {
                check_input(list.len())?;
                let mut ticks = 0;
                for item in list {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    interpreter.apply(func.clone(), vec![item], env).await?;
                }
                Ok(Some(Value::Nil))
            }
            Value::Nil => Ok(Some(Value::Nil)),
            val => Err(format!(
                "for-each expects a list or vector as the second argument, got: {}",
                val
            )
            .into()),
        }
    })
}

pub fn map_indexed_form<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.len() != 2 {
            return Err(arity_error("map-indexed").into());
        }

        let func = interpreter.eval(args[0].clone(), env).await?;
        let list_val = interpreter.eval(args[1].clone(), env).await?;

        match list_val {
            Value::List(list) => {
                let mut result = Vec::with_capacity(list.len());
                check_input(list.len())?;
                let mut ticks = 0;
                for (i, item) in list.into_iter().enumerate() {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    let val = interpreter
                        .apply(func.clone(), vec![Value::Integer(i as i64), item], env)
                        .await?;
                    result.push(val);
                }
                Ok(Some(Value::List(result.into())))
            }
            Value::Vector(list) => {
                let mut result = Vec::with_capacity(list.len());
                check_input(list.len())?;
                let mut ticks = 0;
                for (i, item) in list.into_iter().enumerate() {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    let val = interpreter
                        .apply(func.clone(), vec![Value::Integer(i as i64), item], env)
                        .await?;
                    result.push(val);
                }
                Ok(Some(Value::Vector(result.into())))
            }
            Value::Nil => Ok(Some(Value::Nil)),
            val => Err(format!(
                "map-indexed expects a list or vector as the second argument, got: {}",
                val
            )
            .into()),
        }
    })
}

// Map higher-order functions

pub fn update_form<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.len() < 3 {
            return Err(arity_error("update").into());
        }

        let map_val = interpreter
            .eval(args[0].clone(), env)
            .await?
            .into_map_view();
        let key = interpreter.eval(args[1].clone(), env).await?.into_data();
        let func = interpreter.eval(args[2].clone(), env).await?;

        // Build func_args: [old_value, extra_arg1, extra_arg2, ...]
        let old_val = match &map_val {
            Value::Map(m) => m.get(&key).cloned().unwrap_or(Value::Nil),
            Value::Nil => Value::Nil,
            _ => {
                return Err("update first argument must be a map or nil"
                    .to_string()
                    .into());
            }
        };
        let mut func_args = vec![old_val];

        for arg in &args[3..] {
            func_args.push(interpreter.eval(arg.clone(), env).await?);
        }

        let new_val = interpreter.apply(func, func_args, env).await?;

        match map_val {
            Value::Map(mut m) => {
                m.insert(key, new_val);
                Ok(Some(Value::Map(m)))
            }
            Value::Nil => {
                let mut m = std::collections::HashMap::new();
                m.insert(key, new_val);
                Ok(Some(Value::Map(m.into())))
            }
            _ => unreachable!(),
        }
    })
}

pub fn map_keys_form<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.len() != 2 {
            return Err(arity_error("map-keys").into());
        }

        let func = interpreter.eval(args[0].clone(), env).await?;
        let map_val = interpreter
            .eval(args[1].clone(), env)
            .await?
            .into_map_view();

        match map_val {
            Value::Map(m) => {
                let mut new_m = std::collections::HashMap::new();
                let mut ticks = 0;
                for (k, v) in m {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    let new_k = interpreter.apply(func.clone(), vec![k], env).await?;
                    new_m.insert(new_k.into_data(), v);
                }
                Ok(Some(Value::Map(new_m.into())))
            }
            Value::Nil => Ok(Some(Value::Nil)),
            val => Err(format!(
                "map-keys expects a map as the second argument, got: {}",
                val
            )
            .into()),
        }
    })
}

pub fn map_vals_form<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.len() != 2 {
            return Err(arity_error("map-vals").into());
        }

        let func = interpreter.eval(args[0].clone(), env).await?;
        let map_val = interpreter
            .eval(args[1].clone(), env)
            .await?
            .into_map_view();

        match map_val {
            Value::Map(mut m) => {
                // imbl copies shared nodes on write. Keep the existing keys
                // and avoid hashing them into two successive maps.
                let mut ticks = 0;
                for (_, value) in m.iter_mut() {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    let old = std::mem::replace(value, Value::Nil);
                    *value = interpreter.apply(func.clone(), vec![old], env).await?;
                }
                Ok(Some(Value::Map(m)))
            }
            Value::Nil => Ok(Some(Value::Nil)),
            val => Err(format!(
                "map-vals expects a map as the second argument, got: {}",
                val
            )
            .into()),
        }
    })
}

pub async fn sort_by_form(
    interpreter: &mut Interpreter,
    args: &[Value],
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Option<Value>, EvalFailure> {
    use dlisp_runtime::higher_order::{SORT_KEY_ERROR, SortKey, sort_keyed};
    let [key_fn, source] = args else {
        return Err(arity_error("sort-by").into());
    };
    let func = interpreter.eval(key_fn.clone(), env).await?;
    let input = interpreter.eval(source.clone(), env).await?;
    let vector = matches!(input, Value::Vector(_));
    let values = match input {
        Value::Nil => return Ok(Some(Value::Nil)),
        Value::List(xs) | Value::Vector(xs) => xs,
        other => {
            return Err(format!(
                "sort-by expects a list or vector as the second argument, got: {other}"
            )
            .into());
        }
    };
    check_input(values.len())?;
    let mut keyed = Vec::with_capacity(values.len());
    let mut ticks = 0;
    for item in values {
        dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
        let key = match interpreter
            .apply(func.clone(), vec![item.clone()], env)
            .await?
        {
            Value::Integer(i) => SortKey::Integer(i),
            Value::Float(f) => SortKey::Float(f),
            Value::String(s) => SortKey::Text(s),
            _ => return Err(EvalFailure::message(SORT_KEY_ERROR)),
        };
        keyed.push((key, item));
    }
    sort_keyed(&mut keyed).map_err(EvalFailure::message)?;
    check_input(keyed.len())?;
    let sorted = keyed.into_iter().map(|(_, value)| value).collect();
    Ok(Some(if vector {
        Value::Vector(sorted)
    } else {
        Value::List(sorted)
    }))
}
