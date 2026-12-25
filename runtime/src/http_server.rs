//! Listener-local limits and shutdown notifications. Never take a connection's
//! I/O mutex to interrupt a reader: it may be blocked while holding that mutex.
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone, Copy)]
pub(crate) struct Timeouts {
    pub io: Duration,
    pub handshake: Duration,
    pub idle: Duration,
    pub stream: Duration,
    grace: Duration,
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
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Running,
    Draining,
    Forced,
}

pub(crate) struct Server {
    timeouts: OnceLock<Timeouts>,
    phase: watch::Sender<Phase>,
    tcp: Mutex<Vec<Weak<Peer>>>,
}

pub(crate) struct Peer {
    pub server: Arc<Server>,
    socket: Option<TcpStream>,
    waiting: AtomicBool,
}

impl Server {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            timeouts: OnceLock::new(),
            phase: watch::channel(Phase::Running).0,
            tcp: Mutex::new(Vec::new()),
        })
    }

    pub fn configure(&self, values: [i64; 5]) -> Result<(), String> {
        if !values.iter().all(|v| (1..=86_400_000).contains(v)) {
            return Err("expected timeouts from 1 to 86400000 ms".into());
        }
        let [io, handshake, idle, stream, grace] =
            values.map(|ms| Duration::from_millis(ms as u64));
        self.timeouts
            .set(Timeouts {
                io,
                handshake,
                idle,
                stream,
                grace,
            })
            .map_err(|_| "listener already configured".into())
    }

    pub fn timeouts(&self) -> Timeouts {
        self.timeouts.get().copied().unwrap_or_default()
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

    pub fn shutdown(self: &Arc<Self>, rt: &tokio::runtime::Runtime) {
        self.phase.send_replace(Phase::Draining);
        self.interrupt(false);
        let grace = self.timeouts().grace;
        let server = Arc::downgrade(self);
        rt.spawn(async move {
            tokio::time::sleep(grace).await;
            if let Some(server) = server.upgrade() {
                server.phase.send_replace(Phase::Forced);
                server.interrupt(true);
            }
        });
    }
}

impl Peer {
    pub fn request_line<T>(
        &self,
        read: impl FnOnce() -> Result<Option<T>, String>,
    ) -> Result<Option<T>, String> {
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
    pub async fn handshake<F: IntoFuture>(&self, work: F) -> Option<F::Output> {
        tokio::select! {
            biased;
            _ = self.stopping() => None,
            result = tokio::time::timeout(self.timeouts().handshake,work) => result.ok(),
        }
    }
}
