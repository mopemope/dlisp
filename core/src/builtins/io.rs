use crate::ast::Value;
use futures::future::LocalBoxFuture;
use tokio::fs;

pub fn read_line(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let no_args = args.is_empty();
    Box::pin(async move {
        if !no_args {
            return Err("read-line requires no arguments".to_string());
        }
        let line = tokio::task::spawn_blocking(dlisp_runtime::io::read_line)
            .await
            .map_err(|error| format!("read-line error: {error}"))??;
        Ok(line.map_or(Value::Nil, Value::String))
    })
}

pub fn read_stdin(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let no_args = args.is_empty();
    Box::pin(async move {
        if !no_args {
            return Err("read-stdin requires no arguments".to_string());
        }
        let content = tokio::task::spawn_blocking(dlisp_runtime::io::read_stdin)
            .await
            .map_err(|error| format!("read-stdin error: {error}"))??;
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

        let result = tokio::task::spawn_blocking(dlisp_runtime::http_cancel::blocking(move || {
            dlisp_runtime::io::read_file(&path)
        }))
        .await
        .map_err(|e| format!("read-file error: {e}"))??;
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

        tokio::task::spawn_blocking(dlisp_runtime::http_cancel::blocking(move || {
            dlisp_runtime::io::write_file(&path, &content)
        }))
        .await
        .map_err(|e| format!("write-file error: {e}"))??;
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

        match fs::try_exists(&path).await {
            Ok(exists) => Ok(Value::Bool(exists)),
            Err(e) => Err(format!("file-exists? error: {}", e)),
        }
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

        match fs::metadata(&path).await {
            Ok(metadata) => Ok(Value::Bool(metadata.is_dir())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Bool(false)),
            Err(e) => Err(format!("is-dir? error: {}", e)),
        }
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

        match fs::metadata(&path).await {
            Ok(metadata) => Ok(Value::Bool(metadata.is_file())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Bool(false)),
            Err(e) => Err(format!("is-file? error: {}", e)),
        }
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

        match fs::metadata(&path).await {
            Ok(metadata) => {
                let res = if metadata.is_dir() {
                    fs::remove_dir_all(&path).await
                } else {
                    fs::remove_file(&path).await
                };
                match res {
                    Ok(_) => Ok(Value::Bool(true)),
                    Err(e) => Err(format!("delete-file error: {}", e)),
                }
            }
            // If it doesn't exist, return false or nil to indicate it wasn't there
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Bool(false)),
            Err(e) => Err(format!("delete-file error: {}", e)),
        }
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

        match fs::read_dir(&path).await {
            Ok(mut entries) => {
                let mut results = Vec::new();
                let mut ticks = 0;
                loop {
                    dlisp_runtime::http_cancel::loop_checkpoint(&mut ticks).await?;
                    match entries.next_entry().await {
                        Ok(Some(entry)) => {
                            if let Ok(name) = entry.file_name().into_string() {
                                results.push(Value::String(name));
                            }
                        }
                        Ok(None) => break,
                        Err(e) => return Err(format!("list-dir error reading entry: {}", e)),
                    }
                }
                Ok(Value::List(results))
            }
            Err(e) => Err(format!("list-dir error for path '{}': {}", path, e)),
        }
    })
}
