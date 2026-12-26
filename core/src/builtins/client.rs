use crate::ast::Value;
use dlisp_runtime::client::{INVALID, OptionValue, Request};
use dlisp_runtime::http_cancel::{self, NativeLoop};
use futures::future::LocalBoxFuture;

type BuiltinResult = Result<Value, String>;

fn parse(args: &[Value]) -> Result<Request, String> {
    let [
        Value::String(url),
        options @ (Value::Map(_) | Value::MapLiteral(_)),
    ] = args
    else {
        return Err(INVALID.into());
    };
    let mut request = Request::new(url)?;
    for (key, value) in options.map_entries() {
        let Value::Keyword(name) = key else {
            return Err(INVALID.into());
        };
        let option = match value {
            Value::Integer(n) => OptionValue::Integer(*n),
            Value::String(text) => OptionValue::Text(text),
            Value::Vector(items) => {
                let mut ticks = NativeLoop::default();
                let mut bytes = Vec::with_capacity(items.len());
                for item in items.iter() {
                    ticks.step()?;
                    let Value::Integer(n) = item else {
                        return Err(INVALID.into());
                    };
                    bytes.push(u8::try_from(*n).map_err(|_| INVALID)?);
                }
                OptionValue::Bytes(bytes)
            }
            Value::Map(_) | Value::MapLiteral(_) => OptionValue::Headers(
                value
                    .map_entries()
                    .map(|(k, v)| match (k, v) {
                        (Value::String(k), Value::String(v)) => Ok((k.as_str(), v.as_str())),
                        _ => Err(INVALID),
                    })
                    .collect::<Result<_, _>>()?,
            ),
            _ => return Err(INVALID.into()),
        };
        request.set(name, option)?;
    }
    Ok(request)
}

pub fn http_fetch(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    let request = parse(args);
    Box::pin(async move {
        let response = request?.send().await?;
        let headers = Value::Map(
            response
                .headers
                .into_iter()
                .map(|(k, v)| (Value::String(k), Value::String(v)))
                .collect(),
        );
        let mut body = crate::sequence::Sequence::default();
        let mut ticks = 0;
        for byte in response.body {
            http_cancel::loop_checkpoint(&mut ticks).await?;
            body.push(Value::Integer(byte.into()));
        }
        Ok(Value::Map(
            [
                (
                    Value::Keyword("status".into()),
                    Value::Integer(response.status),
                ),
                (Value::Keyword("headers".into()), headers),
                (Value::Keyword("body".into()), Value::Vector(body)),
            ]
            .into_iter()
            .collect(),
        ))
    })
}
