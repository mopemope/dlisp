use crate::ast::Value;
use futures::future::{LocalBoxFuture, ready};
type Response = LocalBoxFuture<'static, Result<Value, String>>;

macro_rules! clock {
    ($fn:ident,$name:literal) => {
        pub fn $fn(args: &[Value]) -> Response {
            let arg = match args {
                [] => None,
                [Value::Integer(n)] => Some(*n),
                _ => return Box::pin(ready(Err("invalid clock arguments".into()))),
            };
            Box::pin(ready(
                dlisp_runtime::services::clock($name, arg)
                    .map(Value::Integer)
                    .map_err(str::to_string),
            ))
        }
    };
}
clock!(monotonic_ms, "monotonic-ms");
clock!(unix_ms, "unix-ms");
clock!(deadline_ms, "deadline-ms");
clock!(remaining_ms, "remaining-ms");
clock!(gc_root_count, "gc-root-count");

pub fn utf8_encode(args: &[Value]) -> Response {
    let [Value::String(s)] = args else {
        return Box::pin(ready(Err("utf8-encode requires a string".into())));
    };
    let s = s.clone();
    Box::pin(async move {
        let mut ticks = 0;
        let mut bytes = Vec::with_capacity(s.len());
        for b in s.bytes() {
            dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
            bytes.push(Value::Integer(b as i64));
        }
        Ok(Value::vector(bytes))
    })
}
pub fn utf8_decode(args: &[Value]) -> Response {
    const ERROR: &str = "utf8-decode requires a byte vector";
    let [Value::Vector(xs)] = args else {
        return Box::pin(ready(Err(ERROR.into())));
    };
    let xs = xs.clone();
    Box::pin(async move {
        let mut bytes = Vec::with_capacity(xs.len());
        let mut ticks = 0;
        for v in &xs {
            dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
            let Value::Integer(n) = v else {
                return Err(ERROR.into());
            };
            bytes.push(u8::try_from(*n).map_err(|_| ERROR)?);
        }
        Ok(Value::String(dlisp_runtime::services::decode(bytes)?))
    })
}
