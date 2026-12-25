//! A request belongs to a Lisp worker, never to the entire connection.
//! Async evaluators share OS threads; compiled workers use blocking threads.
use crate::http_server::{Peer, Server};
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub(crate) const STEP: Duration = Duration::from_millis(10);
pub const CANCELLED: &str = "HTTP handler cancelled";

pub(crate) enum Source {
    Tcp(Arc<Peer>),
    // The sender lives in the transport future until it finishes or is dropped.
    Stream(watch::Receiver<Arc<Server>>),
}

pub(crate) struct Request {
    source: Source,
    start: Instant,
    timeout: Mutex<Duration>,
}

impl Request {
    pub fn new(source: Source) -> Arc<Self> {
        let timeout = match &source {
            Source::Tcp(peer) => peer.server.timeouts().request,
            Source::Stream(rx) => rx.borrow().timeouts().request,
        };
        Arc::new(Self {
            source,
            start: Instant::now(),
            timeout: Mutex::new(timeout),
        })
    }

    pub fn set_timeout(&self, ms: i64) -> Result<(), String> {
        if !(0..=86_400_000).contains(&ms) {
            return Err("invalid request timeout".into());
        }
        let mut timeout = self.timeout.lock().unwrap();
        if !timeout.is_zero() && self.start.elapsed() >= *timeout {
            return Err(CANCELLED.into());
        }
        *timeout = Duration::from_millis(ms as u64);
        Ok(())
    }

    pub fn expired(&self) -> bool {
        let timeout = *self.timeout.lock().unwrap();
        !timeout.is_zero() && self.start.elapsed() >= timeout
    }

    // An HTTP/1.1 client may half-close after sending a complete request
    // and still expect a response. Treat EOF as cancellation at wait points.
    pub fn can_dispatch(&self) -> bool {
        match &self.source {
            Source::Tcp(peer) => !peer.server.cancelled(Duration::ZERO),
            Source::Stream(_) => !self.cancelled(),
        }
    }

    pub fn cancelled(&self) -> bool {
        self.expired()
            || match &self.source {
                Source::Tcp(peer) => peer.server.cancelled(Duration::ZERO) || peer.disconnected(),
                Source::Stream(rx) => {
                    rx.has_changed().is_err() || rx.borrow().cancelled(Duration::ZERO)
                }
            }
    }

    pub fn wait(&self, duration: Duration) -> bool {
        let start = Instant::now();
        loop {
            if self.cancelled() {
                return true;
            }
            let left = duration.saturating_sub(start.elapsed());
            if left.is_zero() {
                return false;
            }
            std::thread::sleep(left.min(STEP));
        }
    }
}

struct Active {
    owner: i64,
    token: i64,
    request: Arc<Request>,
}

impl Drop for Active {
    fn drop(&mut self) {
        crate::net::release_request(self.token);
    }
}

type Stack = RefCell<Vec<Active>>;
thread_local! { static THREAD: Stack = const { RefCell::new(Vec::new()) }; }
tokio::task_local! { static TASK: Stack; }

pub async fn task_scope<F: Future>(work: F) -> F::Output {
    if TASK.try_with(|_| ()).is_ok() {
        work.await
    } else {
        TASK.scope(Stack::default(), work).await
    }
}

fn stack<T>(f: impl Fn(&Stack) -> T) -> T {
    TASK.try_with(&f).unwrap_or_else(|_| THREAD.with(f))
}

pub(crate) fn enter(owner: i64, token: i64, request: Arc<Request>) {
    stack(|s| {
        s.borrow_mut().push(Active {
            owner,
            token,
            request: request.clone(),
        })
    });
}

pub(crate) fn leave(owner: i64) {
    stack(|s| {
        let mut active = s.borrow_mut();
        if active.last().is_some_and(|a| a.owner == owner) {
            active.pop();
        }
    });
}

pub(crate) fn current() -> Option<Arc<Request>> {
    stack(|s| s.borrow().last().map(|a| a.request.clone()))
}

pub fn check() -> Result<(), String> {
    if current().is_some_and(|r| r.cancelled()) {
        Err(CANCELLED.into())
    } else {
        Ok(())
    }
}

pub async fn sleep(duration: Duration) -> Result<(), String> {
    let Some(request) = current() else {
        tokio::time::sleep(duration).await;
        return Ok(());
    };
    let start = Instant::now();
    loop {
        if request.cancelled() {
            return Err(CANCELLED.into());
        }
        let left = duration.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Ok(());
        }
        tokio::time::sleep(left.min(STEP)).await;
    }
}
