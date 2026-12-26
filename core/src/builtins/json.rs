use crate::ast::Value;
use dlisp_runtime::http_cancel::{CANCELLED, NativeLoop};
use dlisp_runtime::json::{self, check_nesting, check_string, float_number};
use futures::future::LocalBoxFuture;
use serde_json::Value as JsonValue;

fn json_error(name: &str, error: String) -> String {
    if error == CANCELLED {
        error
    } else {
        format!("{name}: {error}")
    }
}

pub(crate) fn parse(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let input = match args {
        [Value::String(text)] => Ok(text.clone()),
        [_] => Err("json-parse argument must be a string"),
        _ => Err("json-parse requires exactly 1 argument"),
    };
    Box::pin(async move {
        let text = input?;
        dlisp_runtime::native::evaluate(move || json::parse(&text))
            .await
            .and_then(|v| from_json(v, &mut NativeLoop::default()))
            .map_err(|error| json_error("json-parse", error))
    })
}

pub(crate) fn stringify(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let [value] = args else {
        return Box::pin(async { Err("json-stringify requires exactly 1 argument".into()) });
    };
    let input = to_json(value, 0, &mut NativeLoop::default());
    Box::pin(async move {
        let value = input.map_err(|error| json_error("json-stringify", error))?;
        dlisp_runtime::native::evaluate(move || json::stringify(&value))
            .await
            .map(Value::String)
            .map_err(|error| json_error("json-stringify", error))
    })
}

pub(crate) fn from_json(value: JsonValue, ticks: &mut NativeLoop) -> Result<Value, String> {
    ticks.step()?;
    Ok(match value {
        JsonValue::Null => Value::Nil,
        JsonValue::Bool(value) => Value::Bool(value),
        JsonValue::Number(value) => match value.as_i64() {
            Some(value) => Value::Integer(value),
            None => Value::Float(value.as_f64().expect("validated JSON float")),
        },
        JsonValue::String(value) => Value::String(value),
        JsonValue::Array(items) => Value::Vector(
            items
                .into_iter()
                .map(|item| from_json(item, ticks))
                .collect::<Result<_, _>>()?,
        ),
        JsonValue::Object(entries) => Value::Map(
            entries
                .into_iter()
                .map(|(key, value)| Ok::<_, String>((Value::String(key), from_json(value, ticks)?)))
                .collect::<Result<_, _>>()?,
        ),
    })
}

pub(crate) fn to_json(
    value: &Value,
    depth: usize,
    ticks: &mut NativeLoop,
) -> Result<JsonValue, String> {
    ticks.step()?;
    match value {
        Value::Nil => Ok(JsonValue::Null),
        Value::Bool(value) => Ok(JsonValue::Bool(*value)),
        Value::Integer(value) => Ok((*value).into()),
        Value::Float(value) => float_number(*value).map(JsonValue::Number),
        Value::String(value) => {
            check_string(value)?;
            Ok(JsonValue::String(value.clone()))
        }
        Value::Vector(items) => {
            check_nesting(depth)?;
            items
                .iter()
                .map(|item| to_json(item, depth + 1, ticks))
                .collect::<Result<_, _>>()
                .map(JsonValue::Array)
        }
        Value::MapLiteral(_) => to_json(value.map_view().as_ref(), depth, ticks),
        Value::Map(entries) => {
            check_nesting(depth)?;
            entries
                .iter()
                .map(|(key, item)| {
                    let Value::String(key) = key else {
                        return Err("map keys must be strings".into());
                    };
                    check_string(key)?;
                    Ok((key.clone(), to_json(item, depth + 1, ticks)?))
                })
                .collect::<Result<_, _>>()
                .map(JsonValue::Object)
        }
        _ => Err("unsupported value type".into()),
    }
}
