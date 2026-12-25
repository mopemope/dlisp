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

impl Reply {
    fn error(code: u16) -> Self {
        Self {
            status: StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
            binary: false,
            data: Bytes::new(),
        }
    }
}

pub(crate) struct Job {
    request: Request,
    reply: oneshot::Sender<Reply>,
    body: Option<Body>,
}

pub(crate) struct Session {
    jobs: mpsc::Receiver<Job>,
    pending: Option<oneshot::Sender<Reply>>,
    // Dropping this sender cancels the driver and any unfinished streams.
    _stop: oneshot::Sender<()>,
}

impl Session {
    pub(crate) fn next(&mut self, detached: bool) -> Result<Output, String> {
        if self.pending.is_some() {
            return Err("reply required before next request".into());
        }
        while let Ok(job) = self.jobs.recv() {
            // A queued stream can expire or be reset while Lisp is busy
            // handling another stream. Do not dispatch stale requests.
            if !job.reply.is_closed() {
                if detached {
                    return crate::net::exchange(job);
                }
                if job.body.is_some() {
                    return Err("streaming body requires a dedicated stream handle".into());
                }
                self.pending = Some(job.reply);
                return Ok(Output::Request(job.request));
            }
        }
        Ok(Output::Eof)
    }

    pub(crate) fn reply(&mut self, status: i64, parts: &[Arg]) -> Result<Output, String> {
        send_reply(&mut self.pending, status, parts)
    }
}

type Body = tokio::sync::mpsc::Receiver<Option<Bytes>>;

pub(crate) struct Exchange {
    eof: bool,
    body: Option<Body>,
    request: Option<Request>,
    pending: Option<oneshot::Sender<Reply>>,
}

impl Exchange {
    pub(crate) fn new(job: Job) -> Self {
        Self {
            eof: false,
            request: Some(job.request),
            body: job.body,
            pending: Some(job.reply),
        }
    }

    pub(crate) fn read(&mut self) -> Result<Output, String> {
        if self.eof {
            return Ok(Output::Eof);
        }
        let body = self.body.as_mut().ok_or("expected streaming body")?;
        match futures::executor::block_on(body.recv()) {
            Some(Some(data)) => Ok(Output::Bytes(data.to_vec())),
            Some(None) => {
                self.eof = true;
                Ok(Output::Eof)
            }
            None => Err("HTTP/2 body interrupted".into()),
        }
    }

    pub(crate) fn request(&mut self) -> Result<Output, String> {
        let req = self.request.take().ok_or("request already taken")?;
        Ok(
            if self.pending.as_ref().is_none_or(oneshot::Sender::is_closed) {
                Output::Eof
            } else {
                Output::Request(req)
            },
        )
    }

    pub(crate) fn reply(&mut self, status: i64, parts: &[Arg]) -> Result<Output, String> {
        send_reply(&mut self.pending, status, parts)
    }
}

fn send_reply(
    pending: &mut Option<oneshot::Sender<Reply>>,
    status: i64,
    parts: &[Arg],
) -> Result<Output, String> {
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
    let reply = pending.take().ok_or("no HTTP/2 request")?;
    // A peer resetting one stream must not terminate the connection.
    let _ = reply.send(Reply {
        status,
        binary,
        data: data.into(),
    });
    Ok(Output::Success)
}

pub(crate) fn negotiate(
    stream: TcpStream,
    config: Arc<rustls::ServerConfig>,
    path: Arc<str>,
) -> Result<crate::tls::State, String> {
    let rt = DRIVER.as_ref().map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();
    rt.spawn(async move {
        let result = timeout(WAIT, handshake(stream, config, path))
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
    path: Arc<str>,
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
            _ = drive(tls, sender, path) => (),
        }
    });
    Ok(State::Http2(Session {
        jobs,
        pending: None,
        _stop: stop,
    }))
}

async fn drive(
    tls: Transport,
    jobs: mpsc::SyncSender<Job>,
    path: Arc<str>,
) -> Result<(), h2::Error> {
    let handshake = h2::server::Builder::new()
        .max_concurrent_streams(STREAMS as u32)
        // A paused consumer can occupy a stream window. Reserve enough
        // connection credit for the other streams to keep making progress.
        .initial_connection_window_size((STREAMS * LIMIT) as u32)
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
                let path = path.clone();
                tasks.spawn(async move {
                    let progress = tokio::sync::Notify::new();
                    let exchange = serve(req, respond, jobs, &path, &progress);
                    tokio::pin!(exchange);
                    loop {
                        tokio::select! {
                            _ = &mut exchange => break,
                            _ = progress.notified() => (),
                            _ = tokio::time::sleep(WAIT * 2) => break,
                        }
                    }
                });
            }
        }
    }
}

async fn read_request(
    req: http::Request<h2::RecvStream>,
    path: &str,
) -> Result<(Request, Option<h2::RecvStream>), u16> {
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
    let streaming = target == path && parts.method == http::Method::POST;
    let limit = if streaming {
        crate::http::MAX_STREAM
    } else {
        LIMIT
    };
    if let Some(length) = headers.get("content-length")
        && length.parse::<usize>().map_err(|_| 400u16)? > limit
    {
        return Err(413);
    }
    let mut request = Request {
        method: parts.method.to_string(),
        target: target.into(),
        headers,
        body: Vec::new(),
        streaming,
    };
    if streaming {
        return Ok((request, Some(stream)));
    }
    let body = &mut request.body;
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
    Ok((request, None))
}

// Bound unread data and return flow-control credit only as the worker
// makes room. Only a clean end (including trailers) sends the EOF marker.
async fn pump(
    mut stream: h2::RecvStream,
    tx: tokio::sync::mpsc::Sender<Option<Bytes>>,
    progress: &tokio::sync::Notify,
) -> Result<(), u16> {
    let mut remaining = crate::http::MAX_STREAM;
    while let Some(frame) = stream.data().await {
        let data = frame.map_err(|_| 400u16)?;
        let n = data.len();
        if n == 0 {
            continue;
        }
        remaining = remaining.checked_sub(n).ok_or(413u16)?;
        if tx.send(Some(data)).await.is_err() {
            return Ok(());
        }
        progress.notify_one();
        stream
            .flow_control()
            .release_capacity(n)
            .map_err(|_| 400u16)?;
    }
    stream.trailers().await.map_err(|_| 400u16)?;
    let _ = tx.send(None).await;
    Ok(())
}

async fn serve(
    req: http::Request<h2::RecvStream>,
    mut respond: SendResponse<Bytes>,
    jobs: mpsc::SyncSender<Job>,
    path: &str,
    progress: &tokio::sync::Notify,
) -> Result<(), h2::Error> {
    let reply = match read_request(req, path).await {
        Ok((request, stream)) => {
            let (tx, body) = tokio::sync::mpsc::channel(1);
            let (reply, rx) = oneshot::channel();
            if jobs
                .try_send(Job {
                    request,
                    reply,
                    body: stream.is_some().then_some(body),
                })
                .is_err()
            {
                respond.send_reset(h2::Reason::REFUSED_STREAM);
                return Ok(());
            }
            let upload = async move {
                if let Some(stream) = stream
                    && let Err(code) = pump(stream, tx, progress).await
                {
                    return code;
                }
                std::future::pending().await
            };
            tokio::select! {
                biased;
                _ = std::future::poll_fn(|cx| respond.poll_reset(cx)) => return Ok(()),
                code = upload => Reply::error(code),
                reply = rx => match reply {
                    Ok(value) => value,
                    Err(_) => return Ok(()),
                },
            }
        }
        Err(code) => Reply::error(code),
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
