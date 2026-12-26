use crate::ast::Value;

pub fn gt(args: &[Value]) -> futures::future::LocalBoxFuture<'static, Result<Value, String>> {
    super::cmp::compare(args, ">", |a, b| a > b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_gt_integers() {
        assert_eq!(
            gt(&[Value::Integer(2), Value::Integer(1)]).await,
            Ok(Value::Bool(true))
        );
        assert_eq!(
            gt(&[Value::Integer(1), Value::Integer(2)]).await,
            Ok(Value::Bool(false))
        );
        assert_eq!(
            gt(&[Value::Integer(1), Value::Integer(1)]).await,
            Ok(Value::Bool(false))
        );
    }

    #[tokio::test]
    async fn test_gt_floats() {
        assert_eq!(
            gt(&[Value::Float(2.0), Value::Float(1.0)]).await,
            Ok(Value::Bool(true))
        );
        assert_eq!(
            gt(&[Value::Float(1.0), Value::Float(2.0)]).await,
            Ok(Value::Bool(false))
        );
    }

    #[tokio::test]
    async fn test_gt_mixed() {
        assert_eq!(
            gt(&[Value::Integer(2), Value::Float(1.5)]).await,
            Ok(Value::Bool(true))
        );
        assert_eq!(
            gt(&[Value::Float(0.5), Value::Integer(1)]).await,
            Ok(Value::Bool(false))
        );
    }
}
