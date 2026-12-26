use crate::ast::Value;
use dlisp_runtime::net::{Arg, Output, call};
use futures::future::LocalBoxFuture;

fn argument(v: &Value) -> Arg {
    match v {
        Value::Integer(n) => Arg::Int(*n),
        Value::String(s) => Arg::Text(s.clone()),
        Value::Vector(items) => items
            .iter()
            .map(|item| match item {
                Value::Integer(n) => u8::try_from(*n).ok(),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .map_or(Arg::Other, Arg::Bytes),
        _ => Arg::Other,
    }
}

fn bytes(data: Vec<u8>) -> Value {
    Value::Vector(data.into_iter().map(|b| Value::Integer(b.into())).collect())
}

fn invoke(name: &'static str, args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    let args: Vec<_> = args
        .iter()
        .enumerate()
        .map(|(i, v)| match (name, i, v) {
            ("http-format-headers", 0, Value::Map(fields))
            | ("http2-reply", 3, Value::Map(fields)) => fields
                .iter()
                .map(|(key, value)| match (key, value) {
                    (Value::String(key), Value::String(value)) => {
                        Some((key.clone(), value.clone()))
                    }
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
                .map_or(Arg::Other, Arg::Headers),
            ("http2-reply", 2, Value::Vector(items)) => {
                Arg::Parts(items.iter().map(argument).collect())
            }
            _ => argument(v),
        })
        .collect();
    Box::pin(async move {
        let result = if matches!(
            name,
            "tcp-accept"
                | "tcp-connect"
                | "tcp-read-bytes"
                | "tcp-write-bytes"
                | "tcp-read-line"
                | "http-negotiate"
                | "http2-next"
                | "http3-listen"
                | "http-settings"
                | "http-pool"
                | "http-timeouts"
                | "http-draining"
                | "http-shutdown"
                | "http-alt-svc"
                | "https-listen"
                | "http-stream-open"
                | "websocket-write-part"
                | "websocket-read-part"
                | "http-stream-write"
                | "websocket-write"
                | "websocket-read"
                | "websocket-open"
                | "http-body-next"
                | "http-body-open"
                | "http2-reply"
                | "tls-listen"
                | "tcp-close"
                | "http-read-line"
                | "http-read-chunks"
                | "http-write-chunk"
                | "tcp-write"
                | "tcp-write-line"
        ) || (name == "http-cancel"
            && matches!(args.as_slice(), [_,Arg::Int(ms)] if *ms>0))
        {
            tokio::task::spawn_blocking(dlisp_runtime::http_cancel::blocking(move || {
                call(name, &args)
            }))
            .await
            .map_err(|e| e.to_string())??
        } else {
            call(name, &args)?
        };
        Ok(match result {
            Output::Int(n) => Value::Integer(n),
            Output::Text(s) => Value::String(s),
            Output::Bytes(data) => bytes(data),
            Output::Part(kind, data, boundary) => Value::vector(vec![
                Value::String(kind.into()),
                bytes(data),
                Value::String(boundary.into()),
            ]),
            Output::Request(req) => Value::vector(vec![
                Value::String(req.method),
                Value::String(req.target),
                Value::Map(
                    req.headers
                        .into_iter()
                        .map(|(k, v)| (Value::String(k), Value::String(v)))
                        .collect(),
                ),
                if req.streaming {
                    Value::Nil
                } else {
                    bytes(req.body)
                },
            ]),
            Output::Success => Value::Bool(true),
            Output::Eof => Value::Nil,
        })
    })
}

pub fn tcp_listen(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tcp-listen", args)
}

pub fn tcp_connect(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("tcp-connect", args)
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
pub fn http_negotiate(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-negotiate", args)
}
pub fn http_body_open(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-body-open", args)
}
pub fn http_body_next(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-body-next", args)
}
pub fn websocket_open(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("websocket-open", args)
}
pub fn websocket_read(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("websocket-read", args)
}
pub fn websocket_write(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("websocket-write", args)
}
pub fn http_stream_write(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-stream-write", args)
}
pub fn websocket_read_part(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("websocket-read-part", args)
}
pub fn websocket_write_part(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("websocket-write-part", args)
}
pub fn http_stream_open(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-stream-open", args)
}
pub fn http3_listen(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http3-listen", args)
}
pub fn http_settings(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-settings", args)
}
pub fn http_pool(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-pool", args)
}
pub fn http_cancel(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-cancel", args)
}
pub fn http_timeouts(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-timeouts", args)
}
pub fn http_draining(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-draining", args)
}
pub fn http_shutdown(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-shutdown", args)
}
pub fn http_alt_svc(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-alt-svc", args)
}
pub fn https_listen(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("https-listen", args)
}
pub fn http2_next(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http2-next", args)
}
pub fn http2_reply(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http2-reply", args)
}
pub fn http_format_headers(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
    invoke("http-format-headers", args)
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
