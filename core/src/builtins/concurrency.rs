use crate::ast::Value;
use dlisp_runtime::value::DlispValue;
use futures::future::LocalBoxFuture;

use crate::jit_runner::{runtime_to_value, value_to_runtime};

type BuiltinResult = Result<Value, String>;

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Integer(_) => "integer",
        Value::Float(_) => "float",
        Value::Bool(_) => "boolean",
        Value::Symbol(_) => "symbol",
        Value::Keyword(_) => "keyword",
        Value::String(_) => "string",
        Value::List(_) => "list",
        Value::Vector(_) => "vector",
        Value::Map(_) | Value::MapLiteral(_) => "map",
        Value::Nil => "nil",
        Value::Channel(_) => "channel",
        Value::Set(_) => "set",
        Value::Task(_) => "task",
        Value::Ref(_) => "ref",
        Value::Atom(_) => "atom",
        _ => "value",
    }
}

/// Converts an interpreter `Value` into a runtime `DlispValue` pointer.
unsafe fn to_runtime(value: &Value) -> Result<*mut DlispValue, String> {
    unsafe { value_to_runtime(value) }.ok_or_else(|| {
        format!(
            "cannot pass a {} through the concurrency builtins",
            type_name(value)
        )
    })
}

unsafe fn from_runtime(ptr: *mut DlispValue) -> Result<Value, String> {
    unsafe { runtime_to_value(ptr) }.ok_or_else(|| "unsupported runtime value".to_string())
}

fn handle_ptr(addr: u64) -> *mut DlispValue {
    addr as *mut DlispValue
}

fn require_channel(arg: &Value, op: &str) -> Result<u64, String> {
    match arg {
        Value::Channel(addr) => Ok(addr.address()),
        other => Err(format!(
            "{op} requires a channel as argument 1, got {}",
            type_name(other)
        )),
    }
}

fn require_atom(arg: &Value, op: &str) -> Result<u64, String> {
    match arg {
        Value::Atom(addr) => Ok(addr.address()),
        other => Err(format!(
            "{op} requires an atom as argument 1, got {}",
            type_name(other)
        )),
    }
}

fn channel(name: &'static str, args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    let args = args.to_vec();
    Box::pin(async move {
        // Futures are not scanned by Boehm. Keep the converted arguments,
        // including a blocked sender's payload, alive until completion.
        let roots =
            unsafe { dlisp_runtime::gc::Root::new(dlisp_runtime::dlisp_make_vector(args.len())) };
        let mut pointers = Vec::with_capacity(args.len());
        for arg in &args {
            let ptr = unsafe { to_runtime(arg)? };
            unsafe { dlisp_runtime::dlisp_vector_push(roots.ptr(), ptr) };
            pointers.push(ptr);
        }
        let begin = std::time::Instant::now();
        let mut started = None;
        loop {
            let result = unsafe {
                dlisp_runtime::concurrency::poll_channel_op(name, &pointers, started, true)?
            };
            if let Some(value) = result {
                return unsafe { from_runtime(value) };
            }
            started = Some(begin);
            tokio::task::yield_now().await;
        }
    })
}

pub fn chan(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    channel("chan", args)
}

pub fn send(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    channel("send", args)
}

pub fn try_send(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    channel("try-send", args)
}

pub fn send_timeout(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    channel("send-timeout", args)
}

pub fn recv_timeout(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    channel("recv-timeout", args)
}

pub fn select(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    channel("select", args)
}

pub fn chan_count(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    channel("chan-count", args)
}

pub fn try_recv(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("try-recv requires exactly 1 argument (channel)".to_string());
        }
        let addr = require_channel(&args[0], "try-recv")?;
        let got = unsafe { dlisp_runtime::dlisp_chan_try_recv(handle_ptr(addr)) };
        unsafe { from_runtime(got) }
    })
}

pub fn recv(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("recv requires exactly 1 argument (channel)".to_string());
        }
        let addr = require_channel(&args[0], "recv")?;
        // Yield only on timeout so a queued nil is delivered exactly once.
        loop {
            dlisp_runtime::http_cancel::check()?;
            let received = unsafe { dlisp_runtime::concurrency::poll_recv(handle_ptr(addr), 1) };
            if let Some((value, _)) = received {
                return unsafe { from_runtime(value) };
            }
            tokio::task::yield_now().await;
        }
    })
}

pub fn close(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("close requires exactly 1 argument (channel)".to_string());
        }
        let addr = require_channel(&args[0], "close")?;
        unsafe { dlisp_runtime::dlisp_chan_close(handle_ptr(addr)) };
        Ok(Value::Nil)
    })
}

pub fn channel_p(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("channel? requires exactly 1 argument".to_string());
        }
        Ok(Value::Bool(matches!(args[0], Value::Channel(_))))
    })
}

pub fn atom_new(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("atom requires exactly 1 argument".to_string());
        }
        let val = unsafe { to_runtime(&args[0])? };
        unsafe { from_runtime(dlisp_runtime::dlisp_atom_new(val)) }
    })
}

pub fn deref(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("deref requires exactly 1 argument (atom)".to_string());
        }
        let addr = if let Value::Ref(addr) = &args[0] {
            addr.address()
        } else {
            require_atom(&args[0], "deref")?
        };
        let val = unsafe { dlisp_runtime::dlisp_atom_deref(handle_ptr(addr)) };
        unsafe { from_runtime(val) }
    })
}

pub fn reset(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 2 {
            return Err("reset! requires exactly 2 arguments (atom value)".to_string());
        }
        let addr = require_atom(&args[0], "reset!")?;
        let val = unsafe { to_runtime(&args[1])? };
        let stored = unsafe { dlisp_runtime::dlisp_atom_reset(handle_ptr(addr), val) };
        unsafe { from_runtime(stored) }
    })
}

pub fn atom_p(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    let args = args.to_vec();
    Box::pin(async move {
        if args.len() != 1 {
            return Err("atom? requires exactly 1 argument".to_string());
        }
        Ok(Value::Bool(matches!(args[0], Value::Atom(_))))
    })
}

fn transaction(name: &'static str, args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    let args = args.to_vec();
    Box::pin(async move {
        unsafe {
            // A runtime vector keeps converted inputs visible to the collector.
            let roots = dlisp_runtime::dlisp_make_vector(args.len());
            let mut pointers = Vec::with_capacity(args.len());
            for arg in &args {
                let ptr = to_runtime(arg)?;
                dlisp_runtime::dlisp_vector_push(roots, ptr);
                pointers.push(ptr);
            }
            let result =
                dlisp_runtime::concurrency::transaction(name, &pointers).map_err(str::to_owned)?;
            std::hint::black_box(roots);
            from_runtime(result)
        }
    })
}
pub fn ref_new(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    transaction("ref", args)
}
pub fn ref_p(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    Box::pin(futures::future::ready(match args {
        [v] => Ok(Value::Bool(matches!(v, Value::Ref(_)))),
        _ => Err("ref and ref? require exactly 1 argument".into()),
    }))
}
pub fn snapshot(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    transaction("txn-snapshot", args)
}
pub fn commit(args: &[Value]) -> LocalBoxFuture<'static, BuiltinResult> {
    transaction("txn-commit!", args)
}
