use crate::ast::Value;
use futures::future::{LocalBoxFuture, ready};
type ResultFuture = LocalBoxFuture<'static, Result<Value, String>>;

pub fn hash_set(args: &[Value]) -> ResultFuture {
    Box::pin(ready(Ok(Value::Set(
        args.iter().cloned().map(Value::into_data).collect(),
    ))))
}
pub fn set(args: &[Value]) -> ResultFuture {
    match args {
        [Value::Set(xs)] => Box::pin(ready(Ok(Value::Set(xs.clone())))),
        [Value::List(xs) | Value::Vector(xs)] => hash_set(xs),
        [Value::Nil] => hash_set(&[]),
        [_] => Box::pin(ready(Err("set requires a list, vector, set or nil".into()))),
        _ => Box::pin(ready(Err("set requires exactly 1 argument".into()))),
    }
}
pub fn set_p(args: &[Value]) -> ResultFuture {
    Box::pin(ready(match args {
        [x] => Ok(Value::Bool(matches!(x, Value::Set(_)))),
        _ => Err("set? requires exactly 1 argument".into()),
    }))
}
pub fn disj(args: &[Value]) -> ResultFuture {
    Box::pin(ready(match args {
        [Value::Set(xs), rest @ ..] => {
            let mut result = xs.clone();
            for item in rest {
                result.remove(item.data_key().as_ref());
            }
            Ok(Value::Set(result))
        }
        _ => Err("disj requires a set".into()),
    }))
}
pub fn items(args: &[Value]) -> ResultFuture {
    Box::pin(ready(match args {
        [Value::Set(xs)] => Ok(Value::Vector(xs.iter().cloned().collect())),
        _ => Err("set-items requires a set".into()),
    }))
}
