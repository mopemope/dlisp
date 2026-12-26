//! Listener-local limits and shutdown notifications. Never take a connection's
//! I/O mutex to interrupt a reader: it may be blocked while holding that mutex.
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone, Copy)]
pub(crate) struct Timeouts {
    pub io: Duration,
    pub handshake: Duration,
    pub idle: Duration,
    pub stream: Duration,
    grace: Duration,
    pub request: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        let short = Duration::from_secs(5);
        let long = Duration::from_secs(10);
        Self {
            io: short,
            handshake: short,
            idle: long,
            stream: long,
            grace: long,
            request: Duration::ZERO,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Running,
    Draining,
    Forced,
}

#[derive(Default)]
struct Pool {
    busy: usize,
    created: usize,
}

#[derive(Default)]
struct State {
    configured: bool,
    limits: [usize; 2],
    pools: [Pool; 2],
    timeouts: Timeouts,
    path: Option<Arc<str>>,
}

pub(crate) struct Server {
    pub native: Arc<crate::native::Budget>,
    state: Mutex<State>,
    changed: Condvar,
    phase: watch::Sender<Phase>,
    tcp: Mutex<Vec<Weak<Peer>>>,
}

pub(crate) struct Peer {
    pub server: Arc<Server>,
    socket: Option<TcpStream>,
    waiting: AtomicBool,
    disconnected: AtomicBool,
}

impl Server {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            native: Arc::new(crate::native::Budget::new()),
            state: Mutex::default(),
            changed: Condvar::new(),
            phase: watch::channel(Phase::Running).0,
            tcp: Mutex::new(Vec::new()),
        })
    }

    pub fn configure(&self, values: [i64; 5]) -> Result<(), String> {
        if values.contains(&0) {
            return Err("expected positive timeouts".into());
        }
        self.configure_service(true, [0; 2], values, -1, 0, None)
    }

    // Zero means absent in a partial update. Validate the entire patch
    // before publishing it, including when multiple handlers update at once.
    pub fn configure_service(
        &self,
        start: bool,
        limits: [i64; 2],
        values: [i64; 5],
        request_ms: i64,
        native: i64,
        path: Option<&str>,
    ) -> Result<(), String> {
        if !(0..=crate::native::process_limit()? as i64).contains(&native) {
            return Err("native-workers exceeds process limit".into());
        }
        if !(-1..=86_400_000).contains(&request_ms)
            || !limits.iter().all(|v| (0..=224).contains(v))
            || !values.iter().all(|v| (0..=86_400_000).contains(v))
        {
            return Err("invalid HTTP limits or timeouts".into());
        }
        let mut state = self.state.lock().unwrap();
        if self.draining()
            || (if start {
                state.configured
            } else {
                state.path.is_none()
            })
        {
            return Err("listener not available for configuration".into());
        }
        if start && path.is_some() && limits.contains(&0) {
            return Err("expected positive HTTP limits".into());
        }
        if native != 0 {
            self.native.resize(native as usize);
        }
        state.configured = true;
        for (limit, n) in state.limits.iter_mut().zip(limits) {
            if n != 0 {
                *limit = n as usize;
            }
        }
        let Timeouts {
            io,
            handshake,
            idle,
            stream,
            grace,
            request,
        } = &mut state.timeouts;
        if request_ms >= 0 {
            *request = Duration::from_millis(request_ms as u64);
        }
        for (timeout, ms) in [io, handshake, idle, stream, grace].into_iter().zip(values) {
            if ms != 0 {
                *timeout = Duration::from_millis(ms as u64);
            }
        }
        if let Some(path) = path {
            state.path = Some(path.into());
        }
        self.changed.notify_all();
        Ok(())
    }

    pub fn path(&self, fallback: &Arc<str>) -> Arc<str> {
        self.state
            .lock()
            .unwrap()
            .path
            .clone()
            .unwrap_or_else(|| fallback.clone())
    }

    pub fn timeouts(&self) -> Timeouts {
        self.state.lock().unwrap().timeouts
    }

    // Workers are created lazily and reused. A lower limit only prevents
    // admission until enough outstanding jobs have returned their slots.
    pub fn pool(&self, op: &str) -> Result<Option<i64>, String> {
        let (action, kind) = op.split_once('-').ok_or("invalid pool operation")?;
        let i = match kind {
            "client" => 0,
            "stream" => 1,
            _ => return Err("invalid pool".into()),
        };
        let mut state = self.state.lock().unwrap();
        loop {
            let limit = state.limits[i];
            let pool = &mut state.pools[i];
            match action {
                "release" => {
                    pool.busy = pool.busy.checked_sub(1).ok_or("unclaimed slot")?;
                    self.changed.notify_all();
                    return Ok(Some(0));
                }
                "join" if pool.busy == 0 => return Ok(Some(pool.created as i64)),
                "join" => (),
                "ready" | "claim" => {
                    let phase = *self.phase.borrow();
                    if phase == Phase::Forced || (i == 0 && phase == Phase::Draining) {
                        return Ok(None);
                    }
                    if pool.busy < limit {
                        if action == "ready" {
                            return Ok(Some(0));
                        }
                        pool.busy += 1;
                        let grow = pool.busy > pool.created;
                        pool.created = pool.created.max(pool.busy);
                        return Ok(Some(i64::from(grow)));
                    }
                }
                _ => return Err("invalid pool operation".into()),
            }
            state = self.changed.wait(state).unwrap();
        }
    }

    pub fn cancelled(&self, delay: Duration) -> bool {
        let forced = || *self.phase.borrow() == Phase::Forced;
        if !delay.is_zero() {
            let _wait = self
                .changed
                .wait_timeout_while(self.state.lock().unwrap(), delay, |_| !forced())
                .unwrap();
        }
        forced()
    }

    fn transition(&self, phase: Phase) {
        let _state = self.state.lock().unwrap();
        // A graceful shutdown racing a cancelled owner must not restart
        // the grace period after workers have already seen the forced stop.
        if *self.phase.borrow() == Phase::Forced {
            return;
        }
        self.phase.send_replace(phase);
        self.changed.notify_all();
    }

    pub fn subscribe(&self) -> watch::Receiver<Phase> {
        self.phase.subscribe()
    }
    pub fn draining(&self) -> bool {
        *self.phase.borrow() != Phase::Running
    }

    pub fn attach(self: &Arc<Self>, stream: Option<&TcpStream>) -> Result<Arc<Peer>, String> {
        let socket = stream
            .map(TcpStream::try_clone)
            .transpose()
            .map_err(|e| e.to_string())?;
        let peer = Arc::new(Peer {
            server: self.clone(),
            socket,
            waiting: AtomicBool::new(false),
            disconnected: AtomicBool::new(false),
        });
        let mut clients = self.tcp.lock().unwrap();
        if self.draining() {
            return Err("server stopping".into());
        }
        if stream.is_some() {
            clients.retain(|entry| entry.strong_count() != 0);
            clients.push(Arc::downgrade(&peer));
        }
        Ok(peer)
    }

    fn interrupt(&self, force: bool) {
        for peer in self.tcp.lock().unwrap().iter().filter_map(Weak::upgrade) {
            if (force || peer.waiting.load(Ordering::SeqCst))
                && let Some(socket) = &peer.socket
            {
                let _ = socket.shutdown(if force {
                    Shutdown::Both
                } else {
                    Shutdown::Read
                });
            }
        }
    }

    pub fn force_stop(&self) {
        self.transition(Phase::Forced);
        self.interrupt(true);
    }

    pub fn shutdown(self: &Arc<Self>, rt: &tokio::runtime::Runtime) {
        self.transition(Phase::Draining);
        self.interrupt(false);
        let grace = self.timeouts().grace;
        let server = Arc::downgrade(self);
        rt.spawn(async move {
            tokio::time::sleep(grace).await;
            if let Some(server) = server.upgrade() {
                server.force_stop();
            }
        });
    }
}

impl Peer {
    pub fn same_connection(&self, socket: &TcpStream) -> bool {
        self.socket.as_ref().is_some_and(|peer| {
            matches!((peer.local_addr(), peer.peer_addr()), (Ok(local),Ok(remote))
                if socket.local_addr().ok()==Some(local) && socket.peer_addr().ok()==Some(remote))
        })
    }

    pub fn disconnected(&self) -> bool {
        self.disconnected_with(|| self.probe_disconnect())
    }

    fn disconnected_with(&self, probe: impl FnOnce() -> bool) -> bool {
        if !self.disconnected.load(Ordering::Acquire) && probe() {
            self.disconnected.store(true, Ordering::Release);
        }
        self.disconnected.load(Ordering::Acquire)
    }

    fn probe_disconnect(&self) -> bool {
        let Some(socket) = &self.socket else {
            return false;
        };
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // RDHUP also sees a FIN behind buffered TLS or pipeline data.
            let mut fd = libc::pollfd {
                fd: socket.as_raw_fd(),
                events: libc::POLLRDHUP,
                revents: 0,
            };
            unsafe { libc::poll(&mut fd, 1, 0) > 0 && fd.revents != 0 }
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            use std::os::fd::AsRawFd;
            let mut byte = 0u8;
            // Do not consume pipelined data, or change blocking mode on
            // the shared socket while TLS or a buffered reader owns it.
            let n = unsafe {
                libc::recv(
                    socket.as_raw_fd(),
                    (&mut byte as *mut u8).cast(),
                    1,
                    libc::MSG_PEEK | libc::MSG_DONTWAIT,
                )
            };
            n == 0
                || (n < 0
                    && !matches!(
                        std::io::Error::last_os_error().kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ))
        }
        #[cfg(not(unix))]
        {
            socket.take_error().ok().flatten().is_some()
        }
    }

    pub fn request_line<T>(
        &self,
        read: impl FnOnce() -> Result<Option<T>, String>,
    ) -> Result<Option<T>, String> {
        if let Some(socket) = &self.socket {
            let io = Some(self.server.timeouts().io);
            socket
                .set_read_timeout(io)
                .and_then(|()| socket.set_write_timeout(io))
                .map_err(|e| e.to_string())?;
        }
        self.waiting.store(true, Ordering::SeqCst);
        let result = if self.server.draining() {
            Ok(None)
        } else {
            read()
        };
        self.waiting.store(false, Ordering::SeqCst);
        if self.server.draining() {
            Ok(None)
        } else {
            result
        }
    }
}

impl Server {
    pub async fn stopping(&self) {
        let mut phase = self.subscribe();
        let _ = phase.wait_for(|v| *v != Phase::Running).await;
    }
    pub async fn forced(&self) {
        let mut phase = self.subscribe();
        let _ = phase.wait_for(|v| *v == Phase::Forced).await;
    }
    pub fn handshake<F: IntoFuture>(
        self: &Arc<Self>,
        work: F,
    ) -> impl Future<Output = Option<F::Output>> + use<F> {
        let server = self.clone();
        let duration = self.timeouts().handshake;
        async move {
            tokio::select! {
                biased;
                _ = server.stopping() => None,
                result = tokio::time::timeout(duration,work) => result.ok(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graceful_shutdown_cannot_undo_a_forced_stop() {
        let server = Server::new();
        server.force_stop();
        server.transition(Phase::Draining);
        assert!(server.cancelled(Duration::ZERO));
    }

    #[test]
    fn one_shot_socket_error_remains_cancelled() {
        let peer = Server::new().attach(None).unwrap();
        // take_error clears SO_ERROR on the first probe.
        assert!(!peer.disconnected_with(|| false));
        assert!(peer.disconnected_with(|| true));
        assert!(peer.disconnected_with(|| false));
    }

    #[test]
    fn handshake_snapshots_deadline_before_scheduling() {
        let server = Server::new();
        server
            .configure_service(true, [1; 2], [5; 5], -1, 0, Some(""))
            .unwrap();
        let work = server.handshake(std::future::pending::<()>());
        server
            .configure_service(false, [0; 2], [0, 5000, 0, 0, 0], -1, 0, None)
            .unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                assert!(matches!(
                    tokio::time::timeout(Duration::from_millis(250), work).await,
                    Ok(None)
                ));
            });
    }

    #[test]
    fn grow_reuse_and_reject_partial_updates() {
        let server = Server::new();
        server
            .configure_service(true, [224; 2], [500; 5], -1, 0, Some("/"))
            .unwrap();
        for _ in 0..224 {
            assert_eq!(server.pool("claim-client").unwrap(), Some(1));
            assert_eq!(server.pool("claim-stream").unwrap(), Some(1));
        }
        assert!(
            server
                .configure_service(false, [1, 0], [86_400_001; 5], -1, 0, Some("/bad"))
                .is_err()
        );
        assert_eq!(server.state.lock().unwrap().limits, [224; 2]);
        assert_eq!(server.timeouts().idle, Duration::from_millis(500));
        assert_eq!(&*server.path(&"".into()), "/");
        server
            .configure_service(false, [1, 1], [0; 5], -1, 0, None)
            .unwrap();
        for _ in 0..224 {
            server.pool("release-client").unwrap();
            server.pool("release-stream").unwrap();
        }
        assert_eq!(server.pool("claim-client").unwrap(), Some(0));
        assert_eq!(server.pool("claim-stream").unwrap(), Some(0));
        server.transition(Phase::Draining);
        assert_eq!(server.pool("ready-client").unwrap(), None);
        assert!(!server.cancelled(Duration::ZERO));
        server.transition(Phase::Forced);
        assert_eq!(server.pool("claim-stream").unwrap(), None);
        assert!(server.cancelled(Duration::ZERO));
    }
}
