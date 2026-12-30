use crate::ast::Value;
use dlisp_runtime::records::{Argument, Conversion};
use futures::future::LocalBoxFuture;

pub(crate) fn conversion(args: &[Value]) -> Result<Conversion, String> {
    let mut values = Vec::with_capacity(args.len());
    let mut ticks = dlisp_runtime::http_cancel::NativeLoop::default();
    for arg in args {
        values.push(match arg {
            Value::Keyword(name) => Argument::Keyword(name),
            Value::String(s) => Argument::Text(s),
            Value::Integer(n) => Argument::Data((*n).into()),
            Value::Vector(_) | Value::Map(_) | Value::MapLiteral(_) => {
                Argument::Data(super::json::to_json(arg, 0, &mut ticks)?)
            }
            Value::UserFunc { .. }
            | Value::Compiled(_)
            | Value::LocalCell(_)
            | Value::NativeFunc(_) => Argument::Function,
            _ => Argument::Other,
        });
    }
    Conversion::new(&values)
}

pub fn convert_records(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let conversion = conversion(args);
    Box::pin(async move {
        let conversion = conversion?;
        blocking(move || conversion.run()).await.map(Value::Integer)
    })
}

pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(dlisp_runtime::http_cancel::blocking(work))
        .await
        .map_err(|e| e.to_string())?
}

pub fn read_line(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let no_args = args.is_empty();
    Box::pin(async move {
        if !no_args {
            return Err("read-line requires no arguments".to_string());
        }
        let line = blocking(dlisp_runtime::io::read_line).await?;
        Ok(line.map_or(Value::Nil, Value::String))
    })
}

pub fn read_stdin(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let no_args = args.is_empty();
    Box::pin(async move {
        if !no_args {
            return Err("read-stdin requires no arguments".to_string());
        }
        let content = blocking(dlisp_runtime::io::read_stdin).await?;
        Ok(Value::String(content))
    })
}

pub fn read_file(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("read-file requires exactly 1 argument".to_string());
        }

        let path = match &args[0] {
            Value::String(s) => s.clone(),
            _ => return Err("read-file requires a string argument".to_string()),
        };

        let result = blocking(move || dlisp_runtime::io::read_file(&path)).await?;
        Ok(result.map_or(Value::Nil, Value::String))
    })
}

/// (write-file path content)
/// Writes `content` string to the file at `path`.
pub fn write_file(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 2 {
            return Err("write-file requires exactly 2 arguments (path content)".to_string());
        }

        let path = match &args[0] {
            Value::String(s) => s.clone(),
            _ => return Err("write-file first argument must be a string (path)".to_string()),
        };

        let content = match &args[1] {
            Value::String(s) => s.clone(),
            _ => return Err("write-file second argument must be a string (content)".to_string()),
        };

        blocking(move || dlisp_runtime::io::write_file(&path, &content)).await?;
        Ok(Value::Bool(true))
    })
}

pub fn file_exists(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("file-exists? requires exactly 1 argument (path)".to_string());
        }

        let path = match &args[0] {
            Value::String(s) => s.clone(),
            _ => return Err("file-exists? argument must be a string (path)".to_string()),
        };

        blocking(move || dlisp_runtime::io::file_predicate("file-exists?", path))
            .await
            .map(Value::Bool)
    })
}

pub fn is_dir(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("is-dir? requires exactly 1 argument (path)".to_string());
        }

        let path = match &args[0] {
            Value::String(s) => s.clone(),
            _ => return Err("is-dir? argument must be a string (path)".to_string()),
        };

        blocking(move || dlisp_runtime::io::file_predicate("is-dir?", path))
            .await
            .map(Value::Bool)
    })
}

pub fn is_file(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("is-file? requires exactly 1 argument (path)".to_string());
        }

        let path = match &args[0] {
            Value::String(s) => s.clone(),
            _ => return Err("is-file? argument must be a string (path)".to_string()),
        };

        blocking(move || dlisp_runtime::io::file_predicate("is-file?", path))
            .await
            .map(Value::Bool)
    })
}

pub fn delete_file(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("delete-file requires exactly 1 argument (path)".to_string());
        }

        let path = match &args[0] {
            Value::String(s) => s.clone(),
            _ => return Err("delete-file argument must be a string (path)".to_string()),
        };

        blocking(move || dlisp_runtime::io::delete_file(path))
            .await
            .map(Value::Bool)
    })
}

pub fn list_dir(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("list-dir requires exactly 1 argument (path)".to_string());
        }

        let path = match &args[0] {
            Value::String(s) => s.clone(),
            _ => return Err("list-dir argument must be a string (path)".to_string()),
        };

        let files = blocking(move || dlisp_runtime::io::list_dir(path)).await?;
        let mut items = Vec::with_capacity(files.len());
        let mut ticks = 0;
        for file in files {
            dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
            items.push(Value::String(file));
        }
        Ok(Value::List(items.into()))
    })
}
