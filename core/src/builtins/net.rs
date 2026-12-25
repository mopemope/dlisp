use crate::ast::Value;
use dlisp_runtime::net::{Arg, Output, call};
use futures::future::LocalBoxFuture;

fn invoke(name: &'static str, args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args: Vec<_> = args
        .iter()
        .map(|v| match v {
            Value::Integer(n) => Arg::Int(*n),
            Value::String(s) => Arg::Text(s.clone()),
            _ => Arg::Other,
        })
        .collect();
    Box::pin(async move {
        let result = if matches!(
            name,
            "tcp-accept" | "tcp-read-line" | "tcp-write" | "tcp-write-line"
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
