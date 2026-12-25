//! HTTP/3 over QUIC. The same bounded job and response channels as HTTP/2
//! keep Lisp values and application code off the transport runtime.
use crate::http2::{self, DRIVER, Job, Reply, STREAMS, Session};
use bytes::{Buf, Bytes};
use h3::error::Code;
use h3::server::RequestStream;
use std::sync::{Arc, mpsc};
use std::time::Duration;
use tokio::sync::{Notify, oneshot, watch};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(10);
type SendHalf = RequestStream<h3_quinn::SendStream<Bytes>, Bytes>;
type ReceiveHalf = RequestStream<h3_quinn::RecvStream, Bytes>;

pub(crate) struct Listener {
    endpoint: quinn::Endpoint,
    stop: watch::Sender<bool>,
}

impl Listener {
    pub fn new(addr: &str, mut tls: Arc<rustls::ServerConfig>) -> Result<Self, String> {
        Arc::make_mut(&mut tls).alpn_protocols = vec![b"h3".to_vec()];
        let crypto =
            quinn::crypto::rustls::QuicServerConfig::try_from(tls).map_err(|e| e.to_string())?;
        let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        let mut transport = quinn::TransportConfig::default();
        transport.max_concurrent_bidi_streams((STREAMS as u32).into());
        config.transport_config(Arc::new(transport));
        let addr = addr
            .parse::<std::net::SocketAddr>()
            .map_err(|e| e.to_string())?;
        let _guard = DRIVER.as_ref().map_err(|e| e.to_string())?.enter();
        let endpoint = quinn::Endpoint::server(config, addr).map_err(|e| e.to_string())?;
        Ok(Self {
            endpoint,
            stop: watch::channel(false).0,
        })
    }

    pub fn addr(&self) -> Result<String, String> {
        self.endpoint
            .local_addr()
            .map(|a| a.to_string())
            .map_err(|e| e.to_string())
    }

    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    pub fn accept(&self) -> Result<quinn::Incoming, String> {
        let mut stop = self.stop.subscribe();
        futures::executor::block_on(async {
            tokio::select! {
                biased;
                _ = stop.wait_for(|v| *v) => None,
                incoming = self.endpoint.accept() => incoming,
            }
        })
        .ok_or_else(|| "QUIC listener closed".into())
    }
}

pub(crate) fn session(incoming: quinn::Incoming, path: Arc<str>) -> Result<Session, String> {
    let rt = DRIVER.as_ref().map_err(|e| e.to_string())?;
    let (sender, jobs) = mpsc::sync_channel(STREAMS);
    let (stop, stopped) = oneshot::channel();
    rt.spawn(async move {
        tokio::select! {
            _ = stopped => (),
            _ = drive(incoming, path, sender) => (),
        }
    });
    Ok(Session {
        jobs,
        pending: None,
        _stop: stop,
    })
}

async fn drive(incoming: quinn::Incoming, path: Arc<str>, jobs: mpsc::SyncSender<Job>) {
    let Ok(Ok(conn)) = timeout(Duration::from_secs(5), incoming).await else {
        return;
    };
    let Ok(Ok(mut h3)) = timeout(
        WAIT,
        h3::server::builder()
            .max_field_section_size(32768)
            .build::<_, Bytes>(h3_quinn::Connection::new(conn)),
    )
    .await
    else {
        return;
    };
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = tokio::time::sleep(WAIT), if tasks.is_empty() => return,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => (),
            accepted = h3.accept() => {
                let Ok(Some(resolver)) = accepted else { return };
                if tasks.len() >= STREAMS {
                    drop(resolver);
                    continue;
                }
                let jobs = jobs.clone();
                let path = path.clone();
                tasks.spawn(async move {
                    let Ok(Ok((req, stream))) = timeout(WAIT, resolver.resolve_request()).await else {
                        return;
                    };
                    let (mut send, recv) = stream.split();
                    let progress = Notify::new();
                    let result = {
                        let work = serve(req, &mut send, recv, &path, jobs, &progress);
                        tokio::pin!(work);
                        loop {
                            tokio::select! {
                                result = &mut work => break result,
                                _ = progress.notified() => (),
                                _ = tokio::time::sleep(WAIT) => break Err(Code::H3_INTERNAL_ERROR),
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
    if !matches!(parts.method, http::Method::GET | http::Method::POST) {
        return Err(Rejection::Status(400));
    }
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
    limit: usize,
    tx: Option<tokio::sync::mpsc::Sender<Option<Bytes>>>,
    progress: &Notify,
) -> Result<Vec<u8>, Rejection> {
    let mut body = Vec::new();
    let mut count = 0usize;
    while let Some(mut data) = recv.recv_data().await.map_err(|_| Rejection::Malformed)? {
        while data.has_remaining() {
            let n = data.remaining().min(16384);
            count += n;
            if expected.is_some_and(|len| count > len) {
                return Err(Rejection::Malformed);
            }
            if count > limit {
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
) -> Result<(), Code> {
    let mut request = match head(req, path) {
        Ok(req) => req,
        Err(error) => return error.reject(out, progress).await,
    };
    let len = request
        .headers
        .get("content-length")
        .and_then(|v| v.parse().ok());
    let (reply, rx) = oneshot::channel();
    if !request.streaming {
        request.body = match receive(recv, len, http2::LIMIT, None, progress).await {
            Ok(data) if request.method == "POST" || data.is_empty() => data,
            Ok(_) => return respond(out, Reply::error(400), progress).await,
            Err(error) => return error.reject(out, progress).await,
        };
        jobs.try_send(Job {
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
        request,
        reply,
        body: Some(body),
    })
    .map_err(|_| Code::H3_INTERNAL_ERROR)?;
    let upload = async {
        match receive(recv, len, crate::http::MAX_STREAM, Some(tx), progress).await {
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
    tokio::select! {
        error = &mut upload => Err(match error {
            Rejection::Malformed => Code::H3_MESSAGE_ERROR,
            Rejection::Status(_) => Code::H3_INTERNAL_ERROR,
        }),
        result = respond(out, reply, progress) => result,
    }
}

async fn respond(out: &mut SendHalf, reply: Reply, progress: &Notify) -> Result<(), Code> {
    let response = http::Response::builder()
        .status(reply.status)
        .header(
            "content-type",
            if reply.binary {
                "application/octet-stream"
            } else {
                "text/plain; charset=utf-8"
            },
        )
        .body(())
        .map_err(|_| Code::H3_INTERNAL_ERROR)?;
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
