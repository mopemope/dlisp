//! Isolate blocking calls that cannot poll a request themselves. A cancelled
//! worker may finish later, so only transfer owned Rust data. Never pass Lisp
//! pointers, publish a file, or perform other irreversible actions here.
use crate::http_cancel::{self, CANCELLED};
use std::sync::{Arc, LazyLock};
use tokio::runtime::{Builder, Runtime};

// A stuck kernel or library call must neither exhaust the server's blocking
// pool nor hold up shutdown. The slot stays with the job until it really exits.
const DEFAULT: usize = 16;
const MAX: usize = 256;

fn parse_limit(value: Option<std::ffi::OsString>) -> Result<usize, String> {
    let Some(value) = value else {
        return Ok(DEFAULT);
    };
    value
        .to_str()
        .and_then(|v| v.parse().ok())
        .filter(|n| (1..=MAX).contains(n))
        .ok_or_else(|| "DLISP_NATIVE_WORKERS must be an integer from 1 to 256".into())
}

fn process() -> Result<&'static Arc<Budget>, String> {
    static PROCESS: LazyLock<Result<Arc<Budget>, String>> = LazyLock::new(|| {
        let limit = parse_limit(std::env::var_os("DLISP_NATIVE_WORKERS"))?;
        let budget = Arc::new(Budget::new());
        budget.resize(limit);
        Ok(budget)
    });
    PROCESS.as_ref().map_err(Clone::clone)
}

pub(crate) fn process_limit() -> Result<usize, String> {
    Ok(process()?.usage.borrow().limit)
}

pub(crate) fn set_process_limit(value: i64) -> Result<(), String> {
    if !(1..=MAX as i64).contains(&value) {
        return Err("expected native worker limit from 1 to 256".into());
    }
    process()?.resize(value as usize);
    Ok(())
}

// Tokio creates threads on demand. Keep the runtime stable across resizes
// so in-flight jobs continue to count against the same process budget.
static POOL: LazyLock<Result<Runtime, String>> = LazyLock::new(|| {
    Builder::new_current_thread()
        .max_blocking_threads(MAX)
        .thread_name("dlisp-native")
        .build()
        .map_err(|e| e.to_string())
});

#[derive(Clone, Copy)]
struct Usage {
    active: usize,
    limit: usize,
}

// Listen for both releases and live configuration changes. A waiter
// never reserves a process slot while waiting on its own listener.
pub(crate) struct Budget {
    usage: tokio::sync::watch::Sender<Usage>,
    queue: tokio::sync::Mutex<()>,
}

impl Budget {
    pub fn new() -> Self {
        Self {
            usage: tokio::sync::watch::channel(Usage {
                active: 0,
                limit: usize::MAX,
            })
            .0,
            queue: tokio::sync::Mutex::new(()),
        }
    }

    pub fn resize(&self, limit: usize) {
        self.usage.send_modify(|usage| usage.limit = limit);
    }

    async fn acquire(self: &Arc<Self>, process: &Arc<Self>) -> Permit {
        // Only the first eligible waiter on each listener joins the FIFO
        // process queue. Cancelling a wait releases both turns automatically.
        let _listener_turn = self.queue.lock().await;
        let mut local = self.usage.subscribe();
        let mut global = process.usage.subscribe();
        loop {
            let usage = *local.borrow_and_update();
            if usage.active >= usage.limit {
                local
                    .changed()
                    .await
                    .expect("listener budget still borrowed");
                continue;
            }
            let _process_turn = process.queue.lock().await;
            loop {
                let usage = *local.borrow_and_update();
                if usage.active >= usage.limit {
                    // A live reduction must not stall other listeners.
                    break;
                }
                global.mark_unchanged();
                // Lock and update both counters in process/listener order.
                if process.usage.send_if_modified(|all| {
                    all.active < all.limit
                        && self.usage.send_if_modified(|one| {
                            if one.active >= one.limit {
                                return false;
                            }
                            one.active += 1;
                            all.active += 1;
                            true
                        })
                }) {
                    return Permit {
                        listener: self.clone(),
                        process: process.clone(),
                    };
                }
                tokio::select! {
                    _ = local.changed() => (),
                    _ = global.changed() => (),
                }
            }
        }
    }
}

struct Permit {
    listener: Arc<Budget>,
    process: Arc<Budget>,
}
impl Drop for Permit {
    fn drop(&mut self) {
        self.process.usage.send_modify(|all| {
            self.listener.usage.send_modify(|one| one.active -= 1);
            all.active -= 1;
        });
    }
}

async fn submit<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let pool = POOL.as_ref().map_err(Clone::clone)?;
    let budget = http_cancel::current()
        .and_then(|r| r.budget())
        .ok_or(CANCELLED)?;
    let permit = budget.acquire(process()?).await;
    http_cancel::check()?;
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
        message = http_cancel::cancelled(Some(request)) => Err(message.into()),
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
        let slots = Arc::new(Budget::new());
        slots.resize(3);
        let a = std::sync::Arc::new(Budget::new());
        let b = std::sync::Arc::new(Budget::new());
        a.resize(1);
        let first = a.acquire(&slots).await;
        let waiting = a.acquire(&slots);
        tokio::pin!(waiting);
        assert!(futures::poll!(&mut waiting).is_pending());
        let other = b.acquire(&slots).await;
        assert_eq!(slots.usage.borrow().active, 2);
        a.resize(2);
        let second = waiting.await;
        a.resize(1);
        drop(first);
        let waiting = a.acquire(&slots);
        tokio::pin!(waiting);
        assert!(futures::poll!(&mut waiting).is_pending());
        drop(second);
        drop(waiting.await);
        drop(other);
        assert_eq!(slots.usage.borrow().active, 0);
    }

    #[tokio::test]
    async fn process_limit_spans_listeners_and_preserves_their_limits() {
        let process = Arc::new(Budget::new());
        let a = Arc::new(Budget::new());
        let b = Arc::new(Budget::new());
        process.resize(1);
        a.resize(1);
        let first = a.acquire(&process).await;
        let waiting = b.acquire(&process);
        tokio::pin!(waiting);
        assert!(futures::poll!(&mut waiting).is_pending());
        process.resize(3);
        let second = waiting.await;
        assert!(futures::poll!(Box::pin(a.acquire(&process))).is_pending());
        process.resize(1);
        drop(first);
        let next = a.acquire(&process);
        tokio::pin!(next);
        assert!(futures::poll!(&mut next).is_pending());
        drop(second);
        drop(next.await);
        assert_eq!(process.usage.borrow().active, 0);
    }

    #[tokio::test]
    async fn older_eligible_process_waiter_gets_the_next_slot() {
        let process = Arc::new(Budget::new());
        process.resize(1);
        let a = Arc::new(Budget::new());
        let b = Arc::new(Budget::new());
        let first = a.acquire(&process).await;
        let older = b.acquire(&process);
        tokio::pin!(older);
        assert!(futures::poll!(&mut older).is_pending());
        drop(first);
        let later = a.acquire(&process);
        tokio::pin!(later);
        assert!(futures::poll!(&mut later).is_pending());
        drop(older.await);
        drop(later.await);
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
