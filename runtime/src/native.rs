//! Isolate blocking calls that cannot poll a request themselves. A cancelled
//! worker may finish later, so only transfer owned Rust data. Never pass Lisp
//! pointers, publish a file, or perform other irreversible actions here.
use crate::http_cancel::{self, CANCELLED};
use std::sync::LazyLock;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::Semaphore;

// A stuck kernel or library call must neither exhaust the server's blocking
// pool nor hold up shutdown. The slot stays with the job until it really exits.
const DEFAULT: usize = 16;

fn parse_limit(value: Option<std::ffi::OsString>) -> Result<usize, String> {
    let Some(value) = value else {
        return Ok(DEFAULT);
    };
    value
        .to_str()
        .and_then(|v| v.parse().ok())
        .filter(|n| (1..=256).contains(n))
        .ok_or_else(|| "DLISP_NATIVE_WORKERS must be an integer from 1 to 256".into())
}

pub(crate) fn process_limit() -> Result<usize, String> {
    static LIMIT: LazyLock<Result<usize, String>> =
        LazyLock::new(|| parse_limit(std::env::var_os("DLISP_NATIVE_WORKERS")));
    LIMIT.clone()
}

struct Pool {
    slots: Semaphore,
    runtime: Runtime,
}

static POOL: LazyLock<Result<Pool, String>> = LazyLock::new(|| {
    let limit = process_limit()?;
    Ok(Pool {
        slots: Semaphore::new(limit),
        runtime: Builder::new_current_thread()
            .max_blocking_threads(limit)
            .thread_name("dlisp-native")
            .build()
            .map_err(|e| e.to_string())?,
    })
});

#[derive(Clone, Copy)]
struct Usage {
    active: usize,
    limit: usize,
}

// Listen for both releases and live configuration changes. A waiter
// never reserves a process slot while waiting on its own listener.
pub(crate) struct Budget(tokio::sync::watch::Sender<Usage>);

impl Budget {
    pub fn new() -> Self {
        Self(
            tokio::sync::watch::channel(Usage {
                active: 0,
                limit: usize::MAX,
            })
            .0,
        )
    }
    pub fn resize(&self, limit: usize) {
        self.0.send_modify(|usage| usage.limit = limit);
    }
    async fn acquire(self: &std::sync::Arc<Self>, slots: &'static Semaphore) -> Permit {
        let mut updates = self.0.subscribe();
        loop {
            let usage = *updates.borrow_and_update();
            if usage.active >= usage.limit {
                updates.changed().await.expect("budget still borrowed");
                continue;
            }
            let slot = slots.acquire().await.expect("process pool never closes");
            if self.0.send_if_modified(|usage| {
                if usage.active >= usage.limit {
                    return false;
                }
                usage.active += 1;
                true
            }) {
                return Permit {
                    budget: self.clone(),
                    _slot: slot,
                };
            }
        }
    }
}

struct Permit {
    budget: std::sync::Arc<Budget>,
    _slot: tokio::sync::SemaphorePermit<'static>,
}
impl Drop for Permit {
    fn drop(&mut self) {
        self.budget.0.send_modify(|usage| usage.active -= 1);
    }
}

async fn submit<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let pool = POOL.as_ref().map_err(Clone::clone)?;
    let budget = http_cancel::current()
        .and_then(|r| r.budget())
        .ok_or(CANCELLED)?;
    let permit = budget.acquire(&pool.slots).await;
    http_cancel::check()?;
    let job = pool.runtime.spawn_blocking(http_cancel::blocking(move || {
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
    fn worker_limit_validation() {
        assert_eq!(parse_limit(None).unwrap(), 16);
        for n in [1, 32, 256] {
            assert_eq!(parse_limit(Some(n.to_string().into())).unwrap(), n);
        }
        for invalid in ["0", "-1", "257", "bad", ""] {
            assert!(parse_limit(Some(invalid.into())).is_err());
        }
    }

    #[tokio::test]
    async fn live_limits_do_not_revoke_jobs_or_starve_other_listeners() {
        static SLOTS: Semaphore = Semaphore::const_new(3);
        let a = std::sync::Arc::new(Budget::new());
        let b = std::sync::Arc::new(Budget::new());
        a.resize(1);
        let first = a.acquire(&SLOTS).await;
        let waiting = a.acquire(&SLOTS);
        tokio::pin!(waiting);
        assert!(futures::poll!(&mut waiting).is_pending());
        let other = b.acquire(&SLOTS).await;
        assert_eq!(SLOTS.available_permits(), 1);
        a.resize(2);
        let second = waiting.await;
        a.resize(1);
        drop(first);
        let waiting = a.acquire(&SLOTS);
        tokio::pin!(waiting);
        assert!(futures::poll!(&mut waiting).is_pending());
        drop(second);
        drop(waiting.await);
        drop(other);
        assert_eq!(SLOTS.available_permits(), 3);
    }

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
