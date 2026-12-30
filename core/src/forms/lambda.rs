use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) fn parameters(args: &[Value]) -> Result<(Vec<String>, Option<String>), &'static str> {
    let params = match args.first().ok_or("lambda requires argument list")? {
        Value::List(l) => l,
        _ => return Err("lambda args must be a list"),
    };

    let mut arg_names = Vec::new();
    let mut rest_param = None;
    let mut i = 0;
    while i < params.len() {
        match &params[i] {
            Value::Symbol(n) if n == "&rest" => {
                if i + 1 >= params.len() {
                    return Err("&rest requires a parameter name");
                }
                match &params[i + 1] {
                    Value::Symbol(rest_name) => {
                        rest_param = Some(rest_name.clone());
                    }
                    _ => return Err("&rest parameter must be a symbol"),
                }
                if i + 2 < params.len() {
                    return Err("&rest parameter must be last in the parameter list");
                }
                break;
            }
            Value::Symbol(n) => arg_names.push(n.clone()),
            _ => return Err("lambda arg must be a symbol"),
        }
        i += 1;
    }

    Ok((arg_names, rest_param))
}

pub fn lambda(
    args: &[Value],
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Option<Value>, EvalFailure> {
    make_function(args, env, true)
}

pub(crate) fn capture(
    env: &Rc<RefCell<Environment>>,
    params: &[String],
    body: &[Value],
) -> Rc<RefCell<Environment>> {
    if env.borrow().parent.is_none() {
        return env.clone();
    }
    let uses = crate::codegen::forms::binding_uses::symbols(body, params);
    if uses.dynamic_scope {
        return env.clone();
    }
    Environment::capture(env, uses.names, &uses.free_calls)
}

fn make_function(
    args: &[Value],
    env: &Rc<RefCell<Environment>>,
    compact: bool,
) -> Result<Option<Value>, EvalFailure> {
    let (arg_names, rest_param) = parameters(args).map_err(EvalFailure::message)?;
    let body = args[1..].to_vec();
    let captured = if compact {
        if let Some(rest) = &rest_param {
            let mut bound = arg_names.clone();
            bound.push(rest.clone());
            capture(env, &bound, &body)
        } else {
            capture(env, &arg_names, &body)
        }
    } else {
        env.clone()
    };
    Ok(Some(Value::UserFunc {
        args: arg_names,
        rest_param,
        body,
        jit_code: None,
        env: Some(captured),
    }))
}

// Module expansion supplies its own live namespace, and the JIT already
// reconstructs the precise captures of compiled closures.
pub(crate) fn with_scope(
    args: &[Value],
    env: &Rc<RefCell<Environment>>,
) -> Result<Option<Value>, EvalFailure> {
    make_function(args, env, false)
}
