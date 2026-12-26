use crate::{
    ast::Value,
    jit_runner::{runtime_to_value, value_to_runtime},
};
use dlisp_runtime::{db, gc::Root, http_cancel};
use futures::future::LocalBoxFuture;

type Response = LocalBoxFuture<'static, Result<Value, String>>;

fn request(name: &str, args: &[Value]) -> Result<db::Request, String> {
    let mut inputs = Vec::with_capacity(args.len());
    unsafe {
        let keep = Root::new(dlisp_runtime::dlisp_make_vector(args.len()));
        for arg in args {
            let p = value_to_runtime(arg).ok_or("db: invalid arguments")?;
            dlisp_runtime::dlisp_vector_push(keep.ptr(), p);
            inputs.push(p);
        }
        db::parse(name, &inputs)
    }
}

fn invoke(name: &str, args: &[Value]) -> Response {
    let parsed = request(name, args);
    Box::pin(async move {
        let req = parsed?;
        // Wait for the worker's transaction to finish even on cancellation.
        let reply = tokio::task::spawn_blocking(http_cancel::blocking(move || req.run()))
            .await
            .map_err(|_| "db: worker unavailable")??;
        unsafe { runtime_to_value(reply.into_runtime()) }.ok_or_else(|| "db: invalid result".into())
    })
}

pub fn open(args: &[Value]) -> Response {
    invoke("db-open", args)
}
pub fn close(args: &[Value]) -> Response {
    invoke("db-close", args)
}
pub fn execute(args: &[Value]) -> Response {
    invoke("db-execute", args)
}
pub fn query(args: &[Value]) -> Response {
    invoke("db-query", args)
}
pub fn transaction(args: &[Value]) -> Response {
    invoke("db-transaction", args)
}
