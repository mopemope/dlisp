//! Keep GC-managed values on the calling Lisp worker. The HTTP/2 driver
//! receives streams concurrently and exchanges only owned data with it.
use crate::net::{Arg, Output, Request};
use bytes::Bytes;
use h2::server::SendResponse;
use http::{Response, StatusCode};
use std::net::TcpStream;
use std::sync::{Arc, LazyLock, mpsc};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_rustls::server::TlsStream;

type Transport = TlsStream<tokio::net::TcpStream>;
const WAIT: Duration = Duration::from_secs(5);
const LIMIT: usize = 65536;
const STREAMS: usize = 16;

static DRIVER: LazyLock<std::io::Result<Runtime>> = LazyLock::new(|| {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    // AOT enters through a C entry point, without Rust main's SIGPIPE
    // disposition. Keep broken pipes local to the network I/O threads.
    #[cfg(unix)]
    builder.on_thread_start(|| unsafe {
        let mut signals = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        libc::sigaddset(&mut signals, libc::SIGPIPE);
        libc::pthread_sigmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut());
    });
    builder.worker_threads(2).enable_all().build()
});

struct Reply {
    status: StatusCode,
    binary: bool,
    data: Bytes,
}

struct Job {
    request: Request,
    reply: oneshot::Sender<Reply>,
}

pub(crate) struct Session {
    jobs: mpsc::Receiver<Job>,
    pending: Option<oneshot::Sender<Reply>>,
    // Dropping this sender cancels the driver and any unfinished streams.
    _stop: oneshot::Sender<()>,
}

impl Session {
    pub(crate) fn next(&mut self) -> Result<Output, String> {
        if self.pending.is_some() {
            return Err("reply required before next request".into());
        }
        while let Ok(job) = self.jobs.recv() {
            // A queued stream can expire or be reset while Lisp is busy
            // handling another stream. Do not dispatch stale requests.
            if !job.reply.is_closed() {
                self.pending = Some(job.reply);
                return Ok(Output::Request(job.request));
            }
        }
        Ok(Output::Eof)
    }

    pub(crate) fn reply(&mut self, status: i64, parts: &[Arg]) -> Result<Output, String> {
        let status = u16::try_from(status)
            .ok()
            .and_then(|n| StatusCode::from_u16(n).ok())
            .filter(|s| !s.is_informational())
            .ok_or("invalid status")?;
        let mut binary = false;
        let mut data = Vec::new();
        for part in parts {
            match part {
                Arg::Bytes(bytes) => {
                    binary = true;
                    data.extend_from_slice(bytes);
                }
                Arg::Text(text) => data.extend_from_slice(text.as_bytes()),
                _ => return Err("invalid HTTP/2 response part".into()),
            }
        }
        let reply = self.pending.take().ok_or("no HTTP/2 request")?;
        // A peer resetting one stream must not terminate the connection.
        let _ = reply.send(Reply {
            status,
            binary,
            data: data.into(),
        });
        Ok(Output::Success)
    }
}

pub(crate) fn negotiate(
    stream: TcpStream,
    config: Arc<rustls::ServerConfig>,
) -> Result<crate::tls::State, String> {
    let rt = DRIVER.as_ref().map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();
    rt.spawn(async move {
        let result = timeout(WAIT, handshake(stream, config))
            .await
            .map_err(|_| "TLS timeout".to_string())
            .and_then(|result| result.map_err(|e| e.to_string()));
        let _ = tx.send(result);
    });
    rx.recv_timeout(WAIT * 2).map_err(|e| e.to_string())?
}

async fn handshake(
    stream: TcpStream,
    config: Arc<rustls::ServerConfig>,
) -> std::io::Result<crate::tls::State> {
    use crate::tls::{State, Tls};
    stream.set_nonblocking(true)?;
    let socket = tokio::net::TcpStream::from_std(stream)?;
    let tls = tokio_rustls::TlsAcceptor::from(config)
        .accept(socket)
        .await?;
    if tls.get_ref().1.alpn_protocol() != Some(b"h2") {
        let (socket, conn) = tls.into_inner();
        let socket = socket.into_std()?;
        socket.set_nonblocking(false)?;
        return Ok(State::Http1(Box::new(Tls(rustls::StreamOwned::new(
            conn, socket,
        )))));
    }
    let (sender, jobs) = mpsc::sync_channel(STREAMS);
    let (stop, stopped) = oneshot::channel();
    tokio::spawn(async move {
        tokio::select! {
            _ = stopped => (),
            _ = drive(tls, sender) => (),
        }
    });
    Ok(State::Http2(Session {
        jobs,
        pending: None,
        _stop: stop,
    }))
}

async fn drive(tls: Transport, jobs: mpsc::SyncSender<Job>) -> Result<(), h2::Error> {
    let handshake = h2::server::Builder::new()
        .max_concurrent_streams(STREAMS as u32)
        .max_header_list_size(32768)
        .handshake(tls);
    let Ok(connection) = timeout(WAIT, handshake).await else {
        return Ok(());
    };
    let mut connection = connection?;
    let mut tasks = tokio::task::JoinSet::new();
    let mut accepted = 0;
    loop {
        tokio::select! {
            biased;
            _ = tokio::time::sleep(WAIT * 2), if tasks.is_empty() => return Ok(()),
            Some(_) = tasks.join_next(), if !tasks.is_empty() => (),
            stream = connection.accept() => {
                let Some((req, mut respond)) = stream.transpose()? else {
                    return Ok(());
                };
                accepted += 1;
                if accepted == 100 {
                    connection.graceful_shutdown();
                }
                if accepted > 100 || tasks.len() >= STREAMS {
                    respond.send_reset(h2::Reason::REFUSED_STREAM);
                    continue;
                }
                let jobs = jobs.clone();
                tasks.spawn(async move {
                    let _ = timeout(WAIT * 2, serve(req, respond, jobs)).await;
                });
            }
        }
    }
}

async fn read_request(req: http::Request<h2::RecvStream>) -> Result<Request, u16> {
    let (parts, mut stream) = req.into_parts();
    if !matches!(parts.method, http::Method::GET | http::Method::POST) || parts.headers.len() > 64 {
        return Err(400);
    }
    let target = parts.uri.path_and_query().ok_or(400u16)?.as_str();
    if !target.starts_with('/') || target.contains('\0') {
        return Err(400);
    }
    let mut headers = std::collections::HashMap::<String, String>::new();
    for (key, value) in &parts.headers {
        let value = value.to_str().map_err(|_| 400u16)?;
        if key == http::header::COOKIE
            && let Some(cookie) = headers.get_mut("cookie")
        {
            cookie.push_str("; ");
            cookie.push_str(value);
            continue;
        }
        if headers.insert(key.to_string(), value.to_string()).is_some() {
            return Err(400);
        }
    }
    if let Some(authority) = parts.uri.authority() {
        if headers
            .get("host")
            .is_some_and(|host| !host.eq_ignore_ascii_case(authority.as_str()))
        {
            return Err(400);
        }
        headers.insert("host".into(), authority.to_string());
    }
    if headers.get("host").is_none_or(String::is_empty) {
        return Err(400);
    }
    if headers.contains_key("expect") {
        return Err(417);
    }
    if let Some(length) = headers.get("content-length")
        && length.parse::<usize>().map_err(|_| 400u16)? > LIMIT
    {
        return Err(413);
    }
    let mut body = Vec::new();
    while let Some(data) = stream.data().await {
        let data = data.map_err(|_| 400u16)?;
        if data.len() > LIMIT - body.len() {
            return Err(413);
        }
        body.extend_from_slice(&data);
        stream
            .flow_control()
            .release_capacity(data.len())
            .map_err(|_| 400u16)?;
    }
    stream.trailers().await.map_err(|_| 400u16)?;
    if parts.method == http::Method::GET && !body.is_empty() {
        return Err(400);
    }
    Ok(Request {
        method: parts.method.to_string(),
        target: target.into(),
        headers,
        body,
    })
}

async fn serve(
    req: http::Request<h2::RecvStream>,
    mut respond: SendResponse<Bytes>,
    jobs: mpsc::SyncSender<Job>,
) -> Result<(), h2::Error> {
    let reply = match read_request(req).await {
        Ok(request) => {
            let (reply, rx) = oneshot::channel();
            if jobs.try_send(Job { request, reply }).is_err() {
                respond.send_reset(h2::Reason::REFUSED_STREAM);
                return Ok(());
            }
            tokio::select! {
                _ = std::future::poll_fn(|cx| respond.poll_reset(cx)) => return Ok(()),
                reply = rx => match reply {
                    Ok(value) => value,
                    Err(_) => return Ok(()),
                },
            }
        }
        Err(code) => Reply {
            status: StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
            binary: false,
            data: Bytes::new(),
        },
    };
    let mut response = Response::new(());
    *response.status_mut() = reply.status;
    response.headers_mut().insert(
        "content-type",
        http::HeaderValue::from_static(if reply.binary {
            "application/octet-stream"
        } else {
            "text/plain; charset=utf-8"
        }),
    );
    let mut data = reply.data;
    let mut out = respond.send_response(response, data.is_empty())?;
    while !data.is_empty() {
        out.reserve_capacity(data.len().min(16384));
        let Some(capacity) = std::future::poll_fn(|cx| out.poll_capacity(cx)).await else {
            break;
        };
        let piece = data.split_to(capacity?.min(data.len()));
        out.send_data(piece, data.is_empty())?;
    }
    Ok(())
}
