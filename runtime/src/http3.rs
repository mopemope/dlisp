//! HTTP/3 over QUIC. The same bounded job and response channels as HTTP/2
//! keep Lisp values and application code off the transport runtime.
use crate::http_server::Server;
use crate::http2::{self, DRIVER, Job, Reply, STREAMS, Session};
use bytes::{Buf, Bytes};
use h3::error::Code;
use h3::server::RequestStream;
use std::sync::{Arc, mpsc};
use tokio::sync::{Notify, oneshot, watch};
use tokio::time::timeout;

mod transport;
type SendHalf = RequestStream<transport::Output, Bytes>;
type ReceiveHalf = RequestStream<transport::Input, Bytes>;

// Accepted TCP connections can outlive the listener. Consult its current
// state for every response, including later HTTP/2 streams.
#[derive(Clone)]
pub(crate) struct Advertisement(watch::Receiver<Option<u16>>);

impl Advertisement {
    pub(crate) fn value(&self) -> Option<String> {
        self.0.borrow().map(|port| format!(r#"h3=":{port}""#))
    }
}

pub(crate) enum Accepted {
    Quic(Box<quinn::Incoming>),
    Tcp(
        std::net::TcpStream,
        Arc<rustls::ServerConfig>,
        Advertisement,
    ),
}

struct Tcp {
    listener: tokio::net::TcpListener,
    config: Arc<rustls::ServerConfig>,
}

pub(crate) struct Listener {
    tcp: Option<Tcp>,
    accepting: std::sync::Mutex<()>,
    endpoint: quinn::Endpoint,
    port: watch::Sender<Option<u16>>,
}

impl Listener {
    pub fn new(addr: &str, mut tls: Arc<rustls::ServerConfig>, dual: bool) -> Result<Self, String> {
        let mut addr = addr
            .parse::<std::net::SocketAddr>()
            .map_err(|e| e.to_string())?;
        let _guard = DRIVER.as_ref().map_err(|e| e.to_string())?.enter();
        let tcp = if dual {
            // Bind TCP first so :0 selects a single port for both transports.
            // A failed UDP bind drops the provisional TCP listener.
            let socket = std::net::TcpListener::bind(addr).map_err(|e| e.to_string())?;
            addr = socket.local_addr().map_err(|e| e.to_string())?;
            socket.set_nonblocking(true).map_err(|e| e.to_string())?;
            Some(Tcp {
                listener: tokio::net::TcpListener::from_std(socket).map_err(|e| e.to_string())?,
                config: tls.clone(),
            })
        } else {
            None
        };
        Arc::make_mut(&mut tls).alpn_protocols = vec![b"h3".to_vec()];
        let crypto =
            quinn::crypto::rustls::QuicServerConfig::try_from(tls).map_err(|e| e.to_string())?;
        let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        let mut transport = quinn::TransportConfig::default();
        // The application driver enforces the configured idle deadline.
        transport.max_idle_timeout(None);
        transport.max_concurrent_bidi_streams((STREAMS as u32).into());
        config.transport_config(Arc::new(transport));
        let endpoint = quinn::Endpoint::server(config, addr).map_err(|e| e.to_string())?;
        let port = endpoint.local_addr().map_err(|e| e.to_string())?.port();
        Ok(Self {
            endpoint,
            tcp,
            accepting: std::sync::Mutex::new(()),
            port: watch::channel(Some(port)).0,
        })
    }

    pub fn addr(&self) -> Result<String, String> {
        self.endpoint
            .local_addr()
            .map(|a| a.to_string())
            .map_err(|e| e.to_string())
    }

    pub fn stop(&self) {
        self.endpoint.set_server_config(None);
        self.port.send_replace(None);
    }

    pub fn accept(&self) -> Result<Accepted, String> {
        // Tokio keeps one accept waker per listener. Serialize only the
        // wait for a connection, never the handshake or handler.
        let _guard = self.accepting.lock().unwrap();
        let _runtime = DRIVER.as_ref().map_err(|e| e.to_string())?.enter();
        let mut stop = self.port.subscribe();
        crate::http_cancel::wait_io(async {
            loop {
                let tcp_accept = async {
                    match &self.tcp {
                        Some(tcp) => (tcp, tcp.listener.accept().await),
                        None => std::future::pending().await,
                    }
                };
                let incoming = async {
                    tokio::select! {
                        result = self.endpoint.accept() => {
                            result.map(|c| Accepted::Quic(Box::new(c)))
                                .ok_or_else(|| std::io::Error::other("QUIC listener closed"))
                        }
                        (tcp, result) = tcp_accept => {
                            let (stream, _) = result?;
                            Ok(Accepted::Tcp(
                                stream.into_std()?,
                                tcp.config.clone(),
                                Advertisement(self.port.subscribe()),
                            ))
                        }
                    }
                };
                tokio::select! {
                    biased;
                    _ = stop.wait_for(Option::is_none) => return Err("listener closed".into()),
                    result = incoming => match result {
                        Err(e) if crate::net::transient_accept(&e) => continue,
                        result => return result.map_err(|e| e.to_string()),
                    }
                }
            }
        })?
    }
}

pub(crate) fn session(
    incoming: quinn::Incoming,
    path: Arc<str>,
    server: Arc<Server>,
) -> Result<Session, String> {
    let rt = DRIVER.as_ref().map_err(|e| e.to_string())?;
    let (sender, jobs) = mpsc::sync_channel(STREAMS);
    let (stop, stopped) = oneshot::channel();
    rt.spawn(async move {
        tokio::select! {
            _ = stopped => (),
            _ = server.forced() => (),
            _ = drive(incoming, path, sender, server.clone()) => (),
        }
    });
    Ok(Session {
        jobs,
        pending: None,
        _stop: stop,
    })
}

async fn drive(
    incoming: quinn::Incoming,
    path: Arc<str>,
    jobs: mpsc::SyncSender<Job>,
    server: Arc<Server>,
) {
    let Some(Ok(conn)) = server.handshake(incoming).await else {
        return;
    };
    let Some(Ok(mut h3)) = server
        .handshake(
            h3::server::builder()
                .enable_extended_connect(true)
                .max_field_section_size(32768)
                .build::<_, Bytes>(transport::Transport::new(conn)),
        )
        .await
    else {
        return;
    };
    let mut tasks = tokio::task::JoinSet::new();
    let mut seen_stream = false;
    let mut draining = false;
    loop {
        tokio::select! {
            biased;
            _ = server.stopping(), if !draining => {
                draining = true;
                // GOAWAY carries the first stream ID that will not be served.
                if h3.shutdown(usize::from(seen_stream)).await.is_err() { return; }
                // Keep polling while the peer receives queued QUIC data.
                // The server-wide grace deadline bounds this wait.
            }
            _ = tokio::time::sleep(server.timeouts().idle), if !draining && tasks.is_empty() => return,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => (),
            accepted = std::future::poll_fn(|cx| h3.poll_accept_request_stream(cx)) => {
                let stream=match accepted {
                    Ok(Some(s))=>s,
                    Ok(None)=>{let _=h3.shutdown(0).await;return;}
                    Err(_)=>return,
                };
                let stopped=stream.stopped();
                let mut resolver=h3.create_resolver(h3::frame::FrameStream::new(h3::stream::BufRecvStream::new(stream)));
                if draining || server.draining() || tasks.len() >= STREAMS {
                    // h3 0.0.9 can still yield the stream at the GOAWAY
                    // boundary. Reset before parsing headers or dispatching.
                    use h3::quic::SendStream;
                    resolver.frame_stream.reset(Code::H3_REQUEST_REJECTED.value());
                    continue;
                }
                seen_stream = true;
                let jobs = jobs.clone();
                let path = server.path(&path);
                let server = server.clone();
                tasks.spawn(async move {
                    tokio::pin!(stopped);
                    let resolved = tokio::select! {
                        biased;
                        _ = &mut stopped => return,
                        result = timeout(server.timeouts().stream, resolver.resolve_request()) => result,
                    };
                    let Ok(Ok((req, stream))) = resolved else {
                        return;
                    };
                    let (mut send, recv) = stream.split();
                    let progress = Notify::new();
                    let result = {
                        let work = serve(req, &mut send, recv, &path, jobs, &progress,server.clone());
                        tokio::pin!(work);
                        loop {
                            tokio::select! {
                                biased;
                                _ = &mut stopped => break Err(Code::H3_REQUEST_CANCELLED),
                                result = &mut work => break result,
                                _ = progress.notified() => (),
                                _ = tokio::time::sleep(server.timeouts().stream) => break Err(Code::H3_INTERNAL_ERROR),
                            }
                        }
                    };
                    // Dropping a Quinn send stream would finish a partial response.
                    if let Err(code) = result {
                        send.stop_stream(code);
                    }
                });
            }
        }
    }
}

enum Rejection {
    Malformed,
    Status(u16),
}

impl Rejection {
    async fn reject(self, out: &mut SendHalf, progress: &Notify) -> Result<(), Code> {
        match self {
            Self::Malformed => Err(Code::H3_MESSAGE_ERROR),
            Self::Status(status) => respond(out, Reply::error(status), progress).await,
        }
    }
}

fn head(req: http::Request<()>, path: &str) -> Result<crate::net::Request, Rejection> {
    let (parts, _) = req.into_parts();
    let protocol = parts
        .extensions
        .get::<h3::ext::Protocol>()
        .map(|p| p.as_str());
    if parts.method == http::Method::CONNECT && protocol.is_some_and(|p| p != "websocket") {
        return Err(Rejection::Status(501));
    }
    http2::validate_method(&parts, protocol).map_err(Rejection::Status)?;
    let mut lengths = parts.headers.get_all("content-length").iter();
    if parts.uri.scheme_str() != Some("https")
        || parts
            .headers
            .get_all("te")
            .iter()
            .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"trailers"))
        || lengths
            .next()
            .is_some_and(|v| v.is_empty() || !v.as_bytes().iter().all(u8::is_ascii_digit))
        || lengths.next().is_some()
        || [
            "connection",
            "transfer-encoding",
            "upgrade",
            "keep-alive",
            "proxy-connection",
        ]
        .iter()
        .any(|h| parts.headers.contains_key(*h))
    {
        return Err(Rejection::Malformed);
    }
    http2::request_head(parts, path).map_err(Rejection::Status)
}

async fn receive(
    mut recv: ReceiveHalf,
    expected: Option<usize>,
    limit: Option<usize>,
    tx: Option<tokio::sync::mpsc::Sender<Option<Bytes>>>,
    progress: &Notify,
) -> Result<Vec<u8>, Rejection> {
    let mut body = Vec::new();
    let mut count = 0usize;
    while let Some(mut data) = recv.recv_data().await.map_err(|_| Rejection::Malformed)? {
        while data.has_remaining() {
            let n = data.remaining().min(16384);
            if limit.is_some() {
                count += n;
            }
            if expected.is_some_and(|len| count > len) {
                return Err(Rejection::Malformed);
            }
            if limit.is_some_and(|limit| count > limit) {
                return Err(Rejection::Status(413));
            }
            let piece = data.copy_to_bytes(n);
            if let Some(tx) = &tx {
                if tx.send(Some(piece)).await.is_err() {
                    return Ok(body);
                }
            } else {
                body.extend_from_slice(&piece);
            }
            progress.notify_one();
        }
    }
    recv.recv_trailers()
        .await
        .map_err(|_| Rejection::Malformed)?;
    if expected.is_some_and(|len| count != len) {
        return Err(Rejection::Malformed);
    }
    if let Some(tx) = tx {
        let _ = tx.send(None).await;
    }
    Ok(body)
}

async fn serve(
    req: http::Request<()>,
    out: &mut SendHalf,
    recv: ReceiveHalf,
    path: &str,
    jobs: mpsc::SyncSender<Job>,
    progress: &Notify,
    server: Arc<Server>,
) -> Result<(), Code> {
    let (_guard, lifetime) = watch::channel(server);
    let mut request = match head(req, path) {
        Ok(req) => req,
        Err(error) => return error.reject(out, progress).await,
    };
    let len = request
        .headers
        .get("content-length")
        .and_then(|v| v.parse().ok());
    let (reply, rx) = oneshot::channel();
    let tunnel = request.method == "CONNECT";
    if !request.streaming && !tunnel {
        request.body = match receive(recv, len, Some(http2::LIMIT), None, progress).await {
            Ok(data) if request.method == "POST" || data.is_empty() => data,
            Ok(_) => return respond(out, Reply::error(400), progress).await,
            Err(error) => return error.reject(out, progress).await,
        };
        jobs.try_send(Job {
            lifetime,
            request,
            reply,
            body: None,
        })
        .map_err(|_| Code::H3_INTERNAL_ERROR)?;
        return respond(
            out,
            rx.await.map_err(|_| Code::H3_INTERNAL_ERROR)?,
            progress,
        )
        .await;
    }
    let (tx, body) = tokio::sync::mpsc::channel(1);
    jobs.try_send(Job {
        lifetime,
        request,
        reply,
        body: Some(body),
    })
    .map_err(|_| Code::H3_INTERNAL_ERROR)?;
    let upload = async {
        match receive(
            recv,
            len,
            (!tunnel).then_some(crate::http::MAX_STREAM),
            Some(tx),
            progress,
        )
        .await
        {
            Ok(_) => std::future::pending().await,
            Err(code) => code,
        }
    };
    tokio::pin!(upload);
    let reply = tokio::select! {
        biased;
        error = &mut upload => return error.reject(out, progress).await,
        reply = rx => reply.map_err(|_| Code::H3_INTERNAL_ERROR)?
    };
    if tunnel && !reply.tunnel && reply.status.is_success() {
        return respond(out, Reply::error(400), progress).await;
    }
    tokio::select! {
        error = &mut upload => Err(match error {
            Rejection::Malformed => Code::H3_MESSAGE_ERROR,
            Rejection::Status(_) => Code::H3_INTERNAL_ERROR,
        }),
        result = respond(out, reply, progress) => result,
    }
}

async fn respond(out: &mut SendHalf, reply: Reply, progress: &Notify) -> Result<(), Code> {
    let mut reply = reply;
    let response = reply.response();
    out.send_response(response)
        .await
        .map_err(|_| Code::H3_INTERNAL_ERROR)?;
    if let Some(mut chunks) = reply.chunks {
        while let Some(bytes) = chunks.recv().await.ok_or(Code::H3_INTERNAL_ERROR)? {
            send_bytes(out, bytes, progress).await?;
        }
    } else {
        send_bytes(out, reply.data, progress).await?;
    }
    out.finish().await.map_err(|_| Code::H3_INTERNAL_ERROR)
}

async fn send_bytes(out: &mut SendHalf, mut data: Bytes, progress: &Notify) -> Result<(), Code> {
    while !data.is_empty() {
        let piece = data.split_to(data.len().min(16384));
        out.send_data(piece)
            .await
            .map_err(|_| Code::H3_INTERNAL_ERROR)?;
        progress.notify_one();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_accept_outside_tokio() {
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(rustls::server::ResolvesServerCertUsingSni::new()));
        let listener = Listener::new("127.0.0.1:0", Arc::new(config), true).unwrap();
        let _peer = std::net::TcpStream::connect(listener.addr().unwrap()).unwrap();
        assert!(matches!(listener.accept().unwrap(), Accepted::Tcp(..)));
    }
}
