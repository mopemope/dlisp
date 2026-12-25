use crate::ast::Value;
use dlisp_runtime::net::{Arg, Output, call};
use futures::future::LocalBoxFuture;

fn invoke(name: &'static str, args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args: Vec<_> = args
        .iter()
        .map(|v| match v {
            Value::Integer(n) => Arg::Int(*n),
            Value::String(s) => Arg::Text(s.clone()),
            Value::Vector(items) if matches!(name, "tcp-write-bytes" | "http-write-chunk") => items
                .iter()
                .map(|v| match v {
                    Value::Integer(n) => u8::try_from(*n).ok(),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
                .map_or(Arg::Other, Arg::Bytes),
            _ => Arg::Other,
        })
        .collect();
    Box::pin(async move {
        let result = if matches!(
            name,
            "tcp-accept"
                | "tcp-read-bytes"
                | "tcp-write-bytes"
                | "tcp-read-line"
                | "tls-listen"
                | "tcp-close"
                | "http-read-line"
                | "http-read-chunks"
                | "http-write-chunk"
                | "tcp-write"
                | "tcp-write-line"
        ) {
            tokio::task::spawn_blocking(move || call(name, &args))
                .await
                .map_err(|e| e.to_string())??
        } else {
            call(name, &args)?
        };
        Ok(match result {
            Output::Int(n) => Value::Integer(n),
            Output::Text(s) => Value::String(s),
            Output::Bytes(data) => {
                Value::Vector(data.into_iter().map(|b| Value::Integer(b.into())).collect())
            }
            Output::Success => Value::Bool(true),
            Output::Eof => Value::Nil,
        })
    })
}

pub fn tcp_listen(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tcp-listen", args)
}

pub fn tcp_local_addr(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tcp-local-addr", args)
}

pub fn tcp_accept(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tcp-accept", args)
}

pub fn tcp_read_line(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tcp-read-line", args)
}
pub fn tls_listen(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tls-listen", args)
}
pub fn http_read_line(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-read-line", args)
}
pub fn http_read_chunks(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-read-chunks", args)
}
pub fn http_write_chunk(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-write-chunk", args)
}
pub fn tcp_read_bytes(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tcp-read-bytes", args)
}
pub fn tcp_write_bytes(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tcp-write-bytes", args)
}

pub fn tcp_write(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tcp-write", args)
}

pub fn tcp_write_line(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tcp-write-line", args)
}

pub fn tcp_close(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tcp-close", args)
}

pub fn string_byte_length(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("string-byte-length", args)
}
