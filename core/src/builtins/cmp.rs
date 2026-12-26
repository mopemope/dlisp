use crate::ast::Value;
use dlisp_runtime::cmp::Number;
use futures::future::LocalBoxFuture;

fn number(value: &Value) -> Option<Number> {
    match value {
        Value::Integer(i) => Some(Number::Integer(*i)),
        Value::Float(f) => Some(Number::Float(*f)),
        _ => None,
    }
}

pub(super) fn compare(
    args: &[Value],
    op: &str,
    test: fn(Number, Number) -> bool,
) -> LocalBoxFuture<'static, Result<Value, String>> {
    let result = match args {
        [a, b] => match (number(a), number(b)) {
            (Some(a), Some(b)) => Ok(Value::Bool(test(a, b))),
            _ => Err("Arguments must be numbers".to_string()),
        },
        _ => Err(format!("{op} requires exactly 2 arguments")),
    };
    Box::pin(async move { result })
}

pub fn gte(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    compare(args, ">=", |a, b| a >= b)
}

pub fn lte(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    compare(args, "<=", |a, b| a <= b)
}

/// (/= a b): not equal
pub fn neq(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 2 {
            return Err("/= requires exactly 2 arguments".to_string());
        }
        let is_equal = super::eq::is_equal(&args[0], &args[1]);
        Ok(Value::Bool(!is_equal))
    })
}

fn extreme(
    args: &[Value],
    name: &'static str,
    better: fn(Number, Number) -> bool,
) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args = args.to_vec();
    Box::pin(async move {
        let mut args = args.into_iter();
        let Some(mut best) = args.next() else {
            return Err(format!("{name} requires at least 1 argument"));
        };
        for value in args {
            let (Some(candidate), Some(current)) = (number(&value), number(&best)) else {
                return Err(format!("Arguments to {name} must be numbers"));
            };
            if better(candidate, current) {
                best = value;
            }
        }
        Ok(best)
    })
}

pub fn max(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    extreme(args, "max", |a, b| a > b)
}

pub fn min(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    extreme(args, "min", |a, b| a < b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_gte() {
        assert_eq!(
            gte(&[Value::Integer(3), Value::Integer(3)]).await,
            Ok(Value::Bool(true))
        );
        assert_eq!(
            gte(&[Value::Integer(4), Value::Integer(3)]).await,
            Ok(Value::Bool(true))
        );
        assert_eq!(
            gte(&[Value::Integer(2), Value::Integer(3)]).await,
            Ok(Value::Bool(false))
        );
    }

    #[tokio::test]
    async fn test_lte() {
        assert_eq!(
            lte(&[Value::Integer(3), Value::Integer(3)]).await,
            Ok(Value::Bool(true))
        );
        assert_eq!(
            lte(&[Value::Integer(2), Value::Integer(3)]).await,
            Ok(Value::Bool(true))
        );
        assert_eq!(
            lte(&[Value::Integer(4), Value::Integer(3)]).await,
            Ok(Value::Bool(false))
        );
    }

    #[tokio::test]
    async fn test_neq() {
        assert_eq!(
            neq(&[Value::Integer(1), Value::Integer(2)]).await,
            Ok(Value::Bool(true))
        );
        assert_eq!(
            neq(&[Value::Integer(1), Value::Integer(1)]).await,
            Ok(Value::Bool(false))
        );
    }

    #[tokio::test]
    async fn test_max() {
        assert_eq!(
            max(&[Value::Integer(1), Value::Integer(5), Value::Integer(3)]).await,
            Ok(Value::Integer(5))
        );
        assert_eq!(
            max(&[Value::Integer(1), Value::Float(5.5), Value::Integer(3)]).await,
            Ok(Value::Float(5.5))
        );
    }

    #[tokio::test]
    async fn test_min() {
        assert_eq!(
            min(&[Value::Integer(1), Value::Integer(5), Value::Integer(-3)]).await,
            Ok(Value::Integer(-3))
        );
        assert_eq!(
            min(&[Value::Float(1.1), Value::Float(5.5), Value::Float(0.5)]).await,
            Ok(Value::Float(0.5))
        );
    }
}
