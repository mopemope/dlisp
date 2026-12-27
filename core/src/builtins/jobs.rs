use crate::{
    ast::Value,
    environment::Environment,
    eval_failure::EvalFailure,
    interpreter::Interpreter,
    jit_runner::{runtime_to_value, value_to_runtime},
};
use dlisp_runtime::jobs::{Job, Worker, timeout};
use futures::future::{LocalBoxFuture, ready};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
type Response = LocalBoxFuture<'static, Result<Value, String>>;

// Callbacks and rethrowing need the caller's evaluation context. Dispatch
// these by resolved function identity (including aliases) in apply.rs.
pub fn task(_: &[Value]) -> Response {
    Box::pin(ready(Err("task requires an evaluator".into())))
}
pub fn task_timeout(_: &[Value]) -> Response {
    Box::pin(ready(Err("task-timeout requires an evaluator".into())))
}
pub fn await_job(_: &[Value]) -> Response {
    Box::pin(ready(Err("await requires an evaluator".into())))
}

pub fn start(
    interpreter: &Interpreter,
    env: &Rc<RefCell<Environment>>,
    args: Vec<Value>,
    timed: bool,
) -> Result<Value, EvalFailure> {
    let mut args = args.into_iter();
    let limit = if timed {
        let Some(Value::Integer(ms)) = args.next() else {
            return Err("expected non-negative timeout in milliseconds"
                .to_string()
                .into());
        };
        Some(timeout(ms).map_err(str::to_string)?)
    } else {
        None
    };
    let Some(f @ (Value::NativeFunc(_) | Value::UserFunc { .. } | Value::Compiled(_))) =
        args.next()
    else {
        return Err("task requires a function".to_string().into());
    };
    let (job, worker) = Worker::start(limit).map_err(str::to_string)?;
    let Some(worker) = worker else {
        return Ok(Value::Task(job.root()));
    };
    let mut env = env.clone();
    let session = interpreter.local_session.clone();
    crate::forms::require::spawn_with_source(async move {
        let work = async move {
            let mut child = Interpreter::with_local_session(session);
            let outcome = child.apply(f, args.collect(), &mut env).await;
            let (value, failed) = match outcome {
                Ok(v) => (v, false),
                Err(e) if e.to_string() == "DLISP_THROW" => {
                    (child.last_error.take().unwrap_or(Value::Nil), true)
                }
                Err(e) => (Value::String(e.to_string()), true),
            };
            match unsafe { value_to_runtime(&value) } {
                Some(ptr) if !failed => Ok(ptr),
                Some(ptr) => Err(ptr),
                None => Err(unsafe {
                    value_to_runtime(&Value::String("unsupported task result".into()))
                }
                .unwrap()),
            }
        };
        unsafe { worker.run(work).await };
    });
    Ok(Value::Task(job.root()))
}

fn get(v: &Value) -> Result<Job, String> {
    let Value::Task(root) = v else {
        return Err("expected a task".into());
    };
    unsafe { Job::from_ptr(root.ptr()) }.map_err(str::to_string)
}
fn one(args: &[Value]) -> Result<Job, String> {
    let [v] = args else {
        return Err("expected one task".into());
    };
    get(v)
}

pub fn task_p(args: &[Value]) -> Response {
    Box::pin(ready(match args {
        [v] => Ok(Value::Bool(matches!(v, Value::Task(_)))),
        _ => Err("expected one task".into()),
    }))
}
pub fn cancel(args: &[Value]) -> Response {
    Box::pin(ready(one(args).map(|job| Value::Bool(job.cancel()))))
}
pub fn task_status(args: &[Value]) -> Response {
    Box::pin(ready(
        one(args).map(|job| Value::Keyword(job.status().into())),
    ))
}
async fn wait(job: Job, ms: Option<u64>) -> Result<(&'static str, Value), String> {
    let start = Instant::now();
    loop {
        if let Some((tag, ptr)) = job.poll() {
            let result = unsafe { runtime_to_value(ptr) }.ok_or("unsupported task result")?;
            return Ok((tag, result));
        }
        if ms.is_some_and(|m| start.elapsed() >= Duration::from_millis(m)) {
            return Ok(("timeout", Value::Nil));
        }
        job.check_wait()?;
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}
pub async fn await_result(
    interpreter: &mut Interpreter,
    args: &[Value],
) -> Result<Value, EvalFailure> {
    match wait(one(args)?, None).await? {
        ("ok", v) => Ok(v),
        ("error", v) => {
            interpreter.last_error = Some(v);
            Err("DLISP_THROW".to_string().into())
        }
        _ => Err("task cancelled".to_string().into()),
    }
}
pub fn join(args: &[Value]) -> Response {
    let args = args.to_vec();
    Box::pin(async move {
        let (job, limit) = match args.as_slice() {
            [v, Value::Integer(n)] => (get(v)?, Some(timeout(*n)?)),
            [_, _] => return Err("expected non-negative timeout in milliseconds".into()),
            _ => (one(&args)?, None),
        };
        let (tag, v) = wait(job, limit).await?;
        Ok(Value::vector(vec![Value::Keyword(tag.into()), v]))
    })
}
