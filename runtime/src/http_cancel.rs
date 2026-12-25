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

    pub fn can_transfer(&self, socket: &std::net::TcpStream) -> bool {
        // A half-closed HTTP/1.1 peer may still consume its immediate
        // response. This exception never applies to unrelated sockets.
        match &self.source {
            Source::Tcp(peer) => {
                !self.expired()
                    && !peer.server.cancelled(Duration::ZERO)
                    && (!peer.disconnected() || peer.same_connection(socket))
            }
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
    IO.try_with(Arc::clone)
        .ok()
        .or_else(|| stack(|s| s.borrow().last().map(|a| a.request.clone())))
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

// Amortize socket probes over loop iterations. Each compiled worker owns a
// blocking thread. Local evaluator tasks must also yield so a sibling can
// request shutdown on the same executor.
thread_local! { static TICKS: std::cell::Cell<u8> = const { std::cell::Cell::new(0) }; }

#[unsafe(no_mangle)]
pub extern "C" fn dlisp_loop_checkpoint() -> *mut crate::value::DlispValue {
    let tick = TICKS.with(|ticks| {
        let n = ticks.get().wrapping_add(1);
        ticks.set(n);
        n
    });
    if tick == 0 && current().is_some_and(|r| r.cancelled()) {
        return crate::errors::raise_message(CANCELLED);
    }
    std::ptr::null_mut()
}

pub async fn loop_checkpoint(ticks: &mut u8) -> Result<(), String> {
    *ticks = ticks.wrapping_add(1);
    if *ticks == 0
        && let Some(request) = current()
    {
        tokio::task::yield_now().await;
        if request.cancelled() {
            return Err(CANCELLED.into());
        }
    }
    Ok(())
}

// Network builtins run on the blocking pool in the evaluator. Transfer only
// the current request to that call, never to arbitrary spawned Lisp tasks.
tokio::task_local! { static IO: Arc<Request>; }

pub fn blocking<F: FnOnce() -> T, T>(work: F) -> impl FnOnce() -> T {
    let request = current();
    move || match request {
        Some(r) => IO.sync_scope(r, work),
        None => work(),
    }
}

pub(crate) async fn cancelled(request: Option<Arc<Request>>) {
    if let Some(request) = request {
        while !request.cancelled() {
            tokio::time::sleep(STEP).await;
        }
    } else {
        std::future::pending().await
    }
}

pub(crate) fn wait_io<F: Future>(work: F) -> Result<F::Output, String> {
    let Some(request) = current() else {
        return Ok(futures::executor::block_on(work));
    };
    let _enter = crate::http2::DRIVER
        .as_ref()
        .map_err(|e| e.to_string())?
        .enter();
    futures::executor::block_on(async {
        tokio::select! {
            biased;
            _ = cancelled(Some(request))=>Err(CANCELLED.into()),
            output=work=>Ok(output),
        }
    })
}

pub(crate) fn receive<T>(rx: &std::sync::mpsc::Receiver<T>) -> Result<Option<T>, String> {
    let Some(request) = current() else {
        return Ok(rx.recv().ok());
    };
    loop {
        if request.cancelled() {
            return Err(CANCELLED.into());
        }
        match rx.recv_timeout(STEP) {
            Ok(value) => return Ok(Some(value)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn cancelled_stream_leaves_ready_tcp_data_unread() {
        use std::io::Read;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (socket, _) = listener.accept().unwrap();
        let mut input = crate::http_io::Socket(socket);
        client.write_all(b"x").unwrap();
        let (guard, stream) = watch::channel(Server::new());
        let request = Request::new(Source::Stream(stream));
        drop(guard);
        IO.sync_scope(request, || {
            assert_eq!(input.read(&mut [0]).unwrap_err().to_string(), CANCELLED);
        });
        let mut byte = [0];
        input.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"x");
    }

    #[test]
    fn interrupt_blocked_socket_write_and_restore_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let original = socket.write_timeout().unwrap();
        let request = Request::new(Source::Tcp(Server::new().attach(Some(&socket)).unwrap()));
        let mut out = crate::http_io::Socket(socket);
        let data = vec![0; 65536];
        request.set_timeout(100).unwrap();
        IO.sync_scope(request, || {
            let mut sent = 0;
            loop {
                match out.write_all(&data) {
                    Ok(()) => sent += 1,
                    Err(e) => {
                        assert_eq!(e.to_string(), CANCELLED);
                        break;
                    }
                }
            }
            assert!(sent > 0);
        });
        assert_eq!(out.0.write_timeout().unwrap(), original);
    }

    #[test]
    fn interrupt_backpressured_stream_without_enqueuing_more_data() {
        let (_guard, stream) = watch::channel(Server::new());
        let request = Request::new(Source::Stream(stream));
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        tx.try_send(1).unwrap();
        request.set_timeout(60).unwrap();
        IO.sync_scope(request, || {
            assert_eq!(wait_io(tx.send(2)).unwrap_err(), CANCELLED);
        });
        assert_eq!(rx.try_recv().unwrap(), 1);
        assert!(rx.try_recv().is_err());
    }
}
