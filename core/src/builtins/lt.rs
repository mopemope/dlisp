use crate::ast::Value;

pub fn lt(args: &[Value]) -> futures::future::LocalBoxFuture<'static, Result<Value, String>> {
    super::cmp::compare(args, "<", |a, b| a < b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_lt_integers() {
        assert_eq!(
            lt(&[Value::Integer(1), Value::Integer(2)]).await,
            Ok(Value::Bool(true))
        );
        assert_eq!(
            lt(&[Value::Integer(2), Value::Integer(1)]).await,
            Ok(Value::Bool(false))
        );
        assert_eq!(
            lt(&[Value::Integer(1), Value::Integer(1)]).await,
            Ok(Value::Bool(false))
        );
    }

    #[tokio::test]
    async fn test_lt_floats() {
        assert_eq!(
            lt(&[Value::Float(1.0), Value::Float(2.0)]).await,
            Ok(Value::Bool(true))
        );
        assert_eq!(
            lt(&[Value::Float(2.0), Value::Float(1.0)]).await,
            Ok(Value::Bool(false))
        );
    }

    #[tokio::test]
    async fn test_lt_mixed() {
        assert_eq!(
            lt(&[Value::Integer(1), Value::Float(1.5)]).await,
            Ok(Value::Bool(true))
        );
        assert_eq!(
            lt(&[Value::Float(2.5), Value::Integer(2)]).await,
            Ok(Value::Bool(false))
        );
    }
}
