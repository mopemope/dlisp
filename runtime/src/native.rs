//! Isolate blocking calls that cannot poll a request themselves. A cancelled
//! worker may finish later, so only transfer owned Rust data. Never pass Lisp
//! pointers, publish a file, or perform other irreversible actions here.
use crate::http_cancel::{self, CANCELLED};
use std::sync::LazyLock;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::Semaphore;

// A stuck kernel or library call must neither exhaust the server's blocking
// pool nor hold up shutdown. The slot stays with the job until it really exits.
const LIMIT: usize = 16;
static SLOTS: Semaphore = Semaphore::const_new(LIMIT);
static POOL: LazyLock<std::io::Result<Runtime>> = LazyLock::new(|| {
    Builder::new_current_thread()
        .max_blocking_threads(LIMIT)
        .thread_name("dlisp-native")
        .build()
});

async fn submit<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let permit = SLOTS.acquire().await.map_err(|e| e.to_string())?;
    http_cancel::check()?;
    let pool = POOL.as_ref().map_err(|e| e.to_string())?;
    let job = pool.spawn_blocking(http_cancel::blocking(move || {
        let _permit = permit;
        http_cancel::check()?;
        work()
    }));
    let result = job.await.map_err(|e| e.to_string())?;
    http_cancel::check()?;
    result
}

pub(crate) fn run<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    if http_cancel::current().is_none() {
        return work();
    }
    http_cancel::wait_io(submit(work))?
}

pub async fn evaluate<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let Some(request) = http_cancel::current() else {
        return work();
    };
    tokio::select! {
        biased;
        _ = http_cancel::cancelled(Some(request)) => Err(CANCELLED.into()),
        result = submit(work) => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_cancel::{Request, Source};
    use crate::http_server::Server;
    use std::sync::mpsc;
    use std::time::Duration;
    use tokio::sync::watch;

    #[test]
    fn cancellation_releases_caller_while_worker_is_inside_a_blocking_call() {
        let (guard, stream) = watch::channel(Server::new());
        let (tx, rx) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        http_cancel::enter(-11, -11, Request::new(Source::Stream(stream)));
        let result = run(move || {
            drop(guard);
            // Cannot finish until the caller has already been released.
            rx.recv_timeout(Duration::from_secs(3)).unwrap();
            done.send(()).unwrap();
            Ok("late")
        });
        http_cancel::leave(-11);
        assert_eq!(result.unwrap_err(), CANCELLED);
        tx.send(()).unwrap();
        finished.recv_timeout(Duration::from_secs(3)).unwrap();
    }
}
