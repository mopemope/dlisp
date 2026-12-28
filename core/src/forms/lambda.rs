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
    let (arg_names, rest_param) = parameters(args).map_err(EvalFailure::message)?;
    let body = args[1..].to_vec();

    // Capture environment
    let captured_env = Some(env.clone());

    // Create the function value
    let func = Value::UserFunc {
        args: arg_names,
        rest_param,
        body,
        jit_code: None,
        env: captured_env,
    };

    Ok(Some(func))
}
