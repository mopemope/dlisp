//! A request belongs to a Lisp worker, never to the entire connection.
//! Async evaluators share OS threads; compiled workers use blocking threads.
use crate::http_server::{Peer, Server};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub(crate) const STEP: Duration = Duration::from_millis(10);
pub const CANCELLED: &str = "HTTP handler cancelled";

pub(crate) enum Source {
    Job(Option<Arc<Request>>),
    // Children can outlive tcp-close. Only the transport owns the probe socket.
    Tcp(Weak<Peer>),
    // The sender lives in the transport future until it finishes or is dropped.
    Stream(watch::Receiver<Arc<Server>>),
}

// Only active ancestors need a live handle. The immutable deadline survives
// their completion and cancellation stays observable after the result is freed.
enum Signal {
    Active(crate::jobs::Job),
    Finished(bool),
}
struct Watch {
    signal: Mutex<Signal>,
}
impl Watch {
    fn cancelled(&self) -> bool {
        match &*self.signal.lock().unwrap() {
            Signal::Active(job) => job.cancelled(),
            Signal::Finished(cancelled) => *cancelled,
        }
    }
}

pub(crate) struct Request {
    id: u64,
    jobs: Vec<Arc<Watch>>,
    operation: Option<Arc<crate::telemetry::Operation>>,
    deadline: Option<Instant>,
    source: Source,
    start: Instant,
    timeout: Mutex<Duration>,
    finished: AtomicBool,
}

impl Request {
    pub fn new(source: Source) -> Arc<Self> {
        let timeout = match &source {
            Source::Job(..) => Duration::ZERO,
            Source::Tcp(peer) => peer
                .upgrade()
                .map(|p| p.server.timeouts().request)
                .unwrap_or_default(),
            Source::Stream(rx) => rx.borrow().timeouts().request,
        };
        let parent = current();
        let mut jobs = parent.as_ref().map(|p| p.jobs.clone()).unwrap_or_default();
        jobs.retain(|w| !matches!(*w.signal.lock().unwrap(), Signal::Finished(false)));
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Arc::new(Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            jobs,
            operation: parent.as_ref().and_then(|p| p.operation.clone()),
            deadline: parent.and_then(|p| p.deadline),
            source,
            start: Instant::now(),
            timeout: Mutex::new(timeout),
            finished: AtomicBool::new(false),
        })
    }

    pub fn budget(&self) -> Option<Arc<crate::native::Budget>> {
        match &self.source {
            Source::Tcp(peer) => peer.upgrade().map(|peer| peer.server.native.clone()),
            Source::Stream(rx) => Some(rx.borrow().native.clone()),
            Source::Job(Some(parent)) => parent.budget(),
            Source::Job(None) => {
                static BUDGET: std::sync::LazyLock<Arc<crate::native::Budget>> =
                    std::sync::LazyLock::new(|| Arc::new(crate::native::Budget::new()));
                Some(BUDGET.clone())
            }
        }
    }

    pub fn set_timeout(&self, ms: i64) -> Result<(), String> {
        if !(0..=86_400_000).contains(&ms) {
            return Err("invalid request timeout".into());
        }
        let mut timeout = self.timeout.lock().unwrap();
        if self.finished.load(Ordering::Acquire)
            || (!timeout.is_zero() && self.start.elapsed() >= *timeout)
        {
            return Err(CANCELLED.into());
        }
        *timeout = Duration::from_millis(ms as u64);
        Ok(())
    }

    pub fn expired(&self) -> bool {
        let timeout = *self.timeout.lock().unwrap();
        !timeout.is_zero() && self.start.elapsed() >= timeout
    }

    pub(crate) fn message(&self) -> &'static str {
        if matches!(self.source, Source::Job(_)) {
            "task cancelled"
        } else {
            CANCELLED
        }
    }

    fn job_cancelled(&self) -> bool {
        self.deadline.is_some_and(|d| Instant::now() >= d)
            || self.jobs.iter().any(|w| w.cancelled())
    }

    // An HTTP/1.1 client may half-close after sending a complete request
    // and still expect a response. Treat EOF as cancellation at wait points.
    pub fn can_dispatch(&self) -> bool {
        if self.job_cancelled() {
            return false;
        }
        match &self.source {
            Source::Tcp(peer) => peer
                .upgrade()
                .is_some_and(|p| !p.server.cancelled(Duration::ZERO)),
            Source::Job(..) | Source::Stream(_) => !self.cancelled(),
        }
    }

    pub fn can_transfer(&self, socket: &std::net::TcpStream) -> bool {
        if self.finished.load(Ordering::Acquire) || self.job_cancelled() {
            return false;
        }
        // A half-closed HTTP/1.1 peer may still consume its immediate
        // response. This exception never applies to unrelated sockets.
        match &self.source {
            Source::Tcp(peer) => peer.upgrade().is_some_and(|peer| {
                !self.expired()
                    && !peer.server.cancelled(Duration::ZERO)
                    && (!peer.disconnected() || peer.same_connection(socket))
            }),
            Source::Job(..) | Source::Stream(_) => !self.cancelled(),
        }
    }

    pub fn cancelled(&self) -> bool {
        self.finished.load(Ordering::Acquire)
            || self.expired()
            || self.job_cancelled()
            || match &self.source {
                Source::Job(parent) => parent.as_ref().is_some_and(|p| p.cancelled()),
                Source::Tcp(peer) => peer
                    .upgrade()
                    .is_none_or(|p| p.server.cancelled(Duration::ZERO) || p.disconnected()),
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

// A child may still inspect the token while handling cancellation after
// the response. Only the owning scope can finish a request.
struct Token(i64);

impl Drop for Token {
    fn drop(&mut self) {
        crate::net::release_request(self.0);
    }
}

struct Active {
    pool_watch: Option<tokio::task::JoinHandle<()>>,
    owner: Option<i64>,
    token: Option<Arc<Token>>,
    request: Arc<Request>,
}

impl Drop for Active {
    fn drop(&mut self) {
        if let Some(watch) = &self.pool_watch {
            watch.abort();
        } else if self.owner.is_some() {
            self.request.finished.store(true, Ordering::Release);
        }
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

fn stack<T>(f: impl FnOnce(&Stack) -> T) -> T {
    if TASK.try_with(|_| ()).is_ok() {
        TASK.with(f)
    } else {
        THREAD.with(f)
    }
}

// Capture now, before spawn_local/spawn_blocking moves execution to a
// different task. A child has a private stack, sharing just the top request.
fn inherited_stack() -> Stack {
    let child = Stack::default();
    stack(|s| {
        if let Some(active) = s.borrow().last().filter(|a| a.pool_watch.is_none()) {
            child.borrow_mut().push(Active {
                pool_watch: None,
                owner: None,
                token: active.token.clone(),
                request: active.request.clone(),
            });
        }
    });
    child
}

// Capture a parent at submission, before moving to another runtime thread.
// Keep the HTTP token alive while allowing a child to have a shorter deadline.
pub(crate) struct JobScope {
    request: Arc<Request>,
    token: Option<Arc<Token>>,
}
impl JobScope {
    pub(crate) fn new(job: crate::jobs::Job, timeout: Option<u64>, name: &'static str) -> Self {
        let token = stack(|s| s.borrow().last().and_then(|a| a.token.clone()));
        let http = current().and_then(|r| match &r.source {
            Source::Job(parent) => parent.clone(),
            _ => Some(r),
        });
        let mut request = Request::new(Source::Job(http));
        let r = Arc::get_mut(&mut request).unwrap();
        if let Some(due) = timeout.and_then(|ms| r.start.checked_add(Duration::from_millis(ms))) {
            r.deadline = Some(r.deadline.map_or(due, |old| old.min(due)));
        }
        // The request follows the work across LocalSet polls and OS threads.
        r.operation = crate::telemetry::Operation::worker(name, r.operation.as_deref());
        r.jobs.push(Arc::new(Watch {
            signal: Mutex::new(Signal::Active(job)),
        }));
        Self { request, token }
    }
    pub(crate) fn record(&self, outcome: &'static str) {
        if let Some(operation) = &self.request.operation {
            operation.end(outcome);
        }
    }
    pub(crate) fn finish(&self, cancelled: bool) {
        *self.request.jobs.last().unwrap().signal.lock().unwrap() = Signal::Finished(cancelled);
    }
    pub(crate) fn cancelled(&self) -> bool {
        self.request.cancelled()
    }
    fn context(&self) -> Stack {
        RefCell::new(vec![Active {
            pool_watch: None,
            owner: None,
            request: self.request.clone(),
            token: self.token.clone(),
        }])
    }
    pub(crate) async fn run<T>(&self, work: impl Future<Output = T>) -> T {
        TASK.scope(self.context(), work).await
    }
    pub(crate) fn sync<T>(&self, work: impl FnOnce() -> T) -> T {
        TASK.sync_scope(self.context(), work)
    }
}

pub fn in_job() -> bool {
    current().is_some_and(|r| !r.jobs.is_empty())
}

pub(crate) fn scope_id() -> u64 {
    current().map_or(0, |r| r.id)
}

pub fn spawned_task(work: impl Future<Output = ()>) -> impl Future<Output = ()> {
    TASK.scope(inherited_stack(), async move {
        if check().is_ok() {
            work.await;
        }
    })
}

pub(crate) fn spawned_worker(work: impl FnOnce()) -> impl FnOnce() {
    let child = inherited_stack();
    move || {
        TASK.sync_scope(child, || {
            if check().is_ok() {
                work();
            }
        })
    }
}

// A pool must finish handing off each claimed connection and join all
// workers even when its owner is cancelled. Route cancellation to the
// transport instead of interrupting queue operations and cleanup.
pub(crate) fn supervise_pool(
    owner: i64,
    stop: impl FnOnce() + Send + 'static,
) -> Result<(), String> {
    let Some(request) = current() else {
        return Ok(());
    };
    let parent = request.clone();
    let driver = crate::http2::DRIVER.as_ref().map_err(|e| e.to_string())?;
    let watch = driver.spawn(async move {
        cancelled(Some(parent)).await;
        stop();
    });
    stack(|s| {
        s.borrow_mut().push(Active {
            owner: Some(owner),
            pool_watch: Some(watch),
            token: None,
            request,
        })
    });
    Ok(())
}

pub(crate) fn enter(owner: i64, token: i64, request: Arc<Request>) {
    stack(|s| {
        s.borrow_mut().push(Active {
            pool_watch: None,
            owner: Some(owner),
            token: Some(Arc::new(Token(token))),
            request: request.clone(),
        })
    });
}

pub(crate) fn leave(owner: i64) {
    stack(|s| {
        let mut active = s.borrow_mut();
        if active.last().is_some_and(|a| a.owner == Some(owner)) {
            active.pop();
        }
    });
}

pub(crate) fn current() -> Option<Arc<Request>> {
    IO.try_with(Arc::clone).ok().or_else(|| {
        stack(|s| {
            s.borrow()
                .last()
                .filter(|a| a.pool_watch.is_none())
                .map(|a| a.request.clone())
        })
    })
}

pub(crate) fn mark_worker_failure() {
    if let Some(request) = current()
        && let Some(operation) = &request.operation
        && !request.cancelled()
    {
        operation.mark_failed();
    }
}

pub fn check() -> Result<(), String> {
    if let Some(r) = current().filter(|r| r.cancelled()) {
        Err(r.message().into())
    } else {
        Ok(())
    }
}

// Only cancellable scopes need periodic checks. An ordinary unbounded
// wait can park until its channel or task changes state.
pub(crate) fn wait_interval(remaining: Option<Duration>) -> Option<Duration> {
    if current().is_some() {
        Some(remaining.unwrap_or(STEP).min(STEP))
    } else {
        remaining
    }
}

pub(crate) async fn wait_for_change(
    change: impl Future<Output = ()>,
    remaining: Option<Duration>,
) -> Result<(), String> {
    if let Some(duration) = wait_interval(remaining) {
        // Embedded evaluators may run without a Tokio timer. Bind just
        // the deadline to the shared I/O driver, never the caller's task.
        let timed = {
            let _enter = crate::http2::DRIVER
                .as_ref()
                .map_err(|e| e.to_string())?
                .enter();
            tokio::time::timeout(duration, change)
        };
        let _ = timed.await;
    } else {
        change.await;
    }
    Ok(())
}

pub async fn sleep(duration: Duration) -> Result<(), String> {
    let Some(request) = current() else {
        tokio::time::sleep(duration).await;
        return Ok(());
    };
    let start = Instant::now();
    loop {
        if request.cancelled() {
            return Err(request.message().into());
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
    if tick == 0
        && let Some(r) = current().filter(|r| r.cancelled())
    {
        return crate::errors::raise_message(r.message());
    }
    std::ptr::null_mut()
}

/// Eager collection checks cancellation for every full batch. Preserve
/// its first check before callbacks even when a search short-circuits.
pub fn check_input(len: usize) -> Result<(), String> {
    if len >= 256 {
        check()?;
    }
    Ok(())
}

/// Count work locally so cancellation of a large traversal never spills
/// into a subsequent short call (e.g. a handler's cleanup or error reply).
#[derive(Default)]
pub struct NativeLoop(u8);

impl NativeLoop {
    #[inline]
    pub fn step(&mut self) -> Result<(), String> {
        self.0 = self.0.wrapping_add(1);
        if self.0 == 0 {
            check()?;
        }
        Ok(())
    }
}

// Propagate cancellation through a compiled builtin's ordinary throw ABI.
macro_rules! native_try {
    ($work:expr) => {
        match $work {
            Ok(value) => value,
            Err(error) => return $crate::errors::raise_message(&error),
        }
    };
}
pub(crate) use native_try;

pub async fn loop_checkpoint(ticks: &mut u8) -> Result<(), String> {
    *ticks = ticks.wrapping_add(1);
    if *ticks == 0
        && let Some(request) = current()
    {
        tokio::task::yield_now().await;
        if request.cancelled() {
            return Err(request.message().into());
        }
    }
    Ok(())
}

// Blocking evaluator builtins borrow the request without owning its token.
tokio::task_local! { static IO: Arc<Request>; }

pub fn blocking<F: FnOnce() -> T, T>(work: F) -> impl FnOnce() -> T {
    let request = current();
    move || match request {
        Some(r) => IO.sync_scope(r, work),
        None => work(),
    }
}

pub(crate) async fn cancelled(request: Option<Arc<Request>>) -> &'static str {
    if let Some(request) = request {
        while !request.cancelled() {
            tokio::time::sleep(STEP).await;
        }
        request.message()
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
            message = cancelled(Some(request))=>Err(message.into()),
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
            return Err(request.message().into());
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

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_shell_future_stops_its_process_group() {
        let dir = std::env::temp_dir().join(format!("dlisp-sh-drop-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (_guard, stream) = watch::channel(Server::new());
        let mut cmd = tokio::process::Command::new("sh");
        cmd.current_dir(&dir).args([
            "-c",
            "(echo ready > started; sleep 0.4; echo late > completed) & wait",
        ]);
        let request = Request::new(Source::Stream(stream));
        IO.scope(request, async {
            tokio::select! {
                _ = crate::os::command_output(cmd) => panic!("shell exited before drop"),
                _ = async {
                    while !dir.join("started").exists() {
                        tokio::time::sleep(STEP).await;
                    }
                } => {}
            }
        })
        .await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let late = dir.join("completed").exists();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(!late);
    }

    #[tokio::test]
    async fn children_only_borrow_the_current_request() {
        let (guard, stream) = watch::channel(Server::new());
        let request = Request::new(Source::Stream(stream));
        task_scope(async {
            enter(-1, -1, request.clone());
            let worker = spawned_worker(|| {
                leave(-1);
                assert!(current().is_some());
            });
            std::thread::spawn(worker).join().unwrap();
            assert!(!request.cancelled());
            let queued = spawned_task(async { panic!("started after request end") });
            leave(-1);
            assert!(request.cancelled());
            queued.await;
            assert!(current().is_none());
            drop(guard);
            spawned_task(async {
                assert!(check().is_ok());
            })
            .await;
        })
        .await;
    }

    #[test]
    fn vector_search_checks_cancellation_before_the_first_callback_at_256() {
        use crate::value::DlispValue;
        unsafe extern "C" fn throw_item(
            _env: *mut DlispValue,
            x: *mut DlispValue,
        ) -> *mut DlispValue {
            crate::dlisp_throw(x)
        }

        let (guard, stream) = watch::channel(Server::new());
        let request = Request::new(Source::Stream(stream));
        drop(guard);
        crate::task::with_gc_registered(|| unsafe {
            let xs = crate::dlisp_make_vector(0);
            let item = crate::dlisp_make_int(1);
            for _ in 0..255 {
                crate::dlisp_vector_push(xs, item);
            }
            let callback = crate::dlisp_make_closure(std::ptr::null_mut(), throw_item as *const _);
            IO.sync_scope(request, || {
                for search in [crate::dlisp_some, crate::dlisp_every, crate::dlisp_find] {
                    assert_eq!(search(callback, xs), crate::dlisp_throw_sentinel());
                    assert_eq!(crate::dlisp_take_thrown(), item);
                }
                crate::dlisp_vector_push(xs, item);
                for search in [crate::dlisp_some, crate::dlisp_every, crate::dlisp_find] {
                    assert_eq!(search(callback, xs), crate::dlisp_throw_sentinel());
                    let thrown = crate::dlisp_take_thrown();
                    assert_eq!(crate::print::format_lisp_value(thrown), CANCELLED);
                }
            });
        });
    }

    #[test]
    fn text_scans_observe_cancellation_inside_a_single_long_field() {
        let (guard, stream) = watch::channel(Server::new());
        let request = Request::new(Source::Stream(stream));
        drop(guard);
        IO.sync_scope(request, || {
            let word = "猫".repeat(4096);
            let spaces = "　".repeat(4096);
            for (name, text) in [
                ("string-lines", &word),
                ("string-split-whitespace", &word),
                ("string-split-whitespace", &spaces),
            ] {
                assert!(
                    matches!(
                        crate::text::call(name, &[Some(text)]),
                        Err(err) if err == CANCELLED
                    ),
                    "{name}"
                );
                // A short cleanup call still has its own checkpoint counter.
                assert!(crate::text::call(name, &[Some("ok")]).is_ok());
            }
        });
    }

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
    fn queued_child_does_not_keep_a_closed_connection_alive() {
        use std::io::Read;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (socket, _) = listener.accept().unwrap();
        let peer = Server::new().attach(Some(&socket)).unwrap();
        enter(-2, -2, Request::new(Source::Tcp(Arc::downgrade(&peer))));
        let queued = spawned_worker(|| panic!("ran after end"));
        leave(-2);
        drop(peer);
        drop(socket);
        client
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        assert_eq!(client.read(&mut [0]).unwrap(), 0);
        queued();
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
        let peer = Server::new().attach(Some(&socket)).unwrap();
        let request = Request::new(Source::Tcp(Arc::downgrade(&peer)));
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
