//! Keep GC-managed values on the calling Lisp worker. The HTTP/2 driver
//! receives streams concurrently and exchanges only owned data with it.
use crate::http_server::Server;
use crate::net::{Arg, Output, Request};
use bytes::Bytes;
use h2::server::SendResponse;
use http::{Response, StatusCode};
use std::net::TcpStream;
use std::sync::{Arc, LazyLock, mpsc};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use tokio_rustls::server::TlsStream;

type Transport = TlsStream<tokio::net::TcpStream>;
pub(crate) const LIMIT: usize = 65536;
pub(crate) const STREAMS: usize = 16;

pub(crate) static DRIVER: LazyLock<std::io::Result<Runtime>> = LazyLock::new(|| {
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

pub(crate) struct Reply {
    pub(crate) headers: http::HeaderMap,
    pub(crate) status: StatusCode,
    pub(crate) binary: bool,
    pub(crate) data: Bytes,
    pub(crate) chunks: Option<Body>,
    pub(crate) tunnel: bool,
}

impl Reply {
    pub(crate) fn response(&mut self) -> Response<()> {
        let mut response = Response::new(());
        *response.status_mut() = self.status;
        *response.headers_mut() = std::mem::take(&mut self.headers);
        if !self.tunnel
            && self.status != StatusCode::NO_CONTENT
            && !response.headers().contains_key("content-type")
        {
            response.headers_mut().insert(
                "content-type",
                http::HeaderValue::from_static(if self.binary {
                    "application/octet-stream"
                } else {
                    "text/plain; charset=utf-8"
                }),
            );
        }
        response
    }

    pub(crate) fn error(code: u16) -> Self {
        Self {
            headers: http::HeaderMap::new(),
            status: StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
            binary: false,
            data: Bytes::new(),
            chunks: None,
            tunnel: false,
        }
    }
}

pub(crate) struct Job {
    pub(crate) lifetime: tokio::sync::watch::Receiver<Arc<Server>>,
    pub(crate) request: Request,
    pub(crate) reply: oneshot::Sender<Reply>,
    pub(crate) body: Option<Body>,
}

pub(crate) struct Session {
    pub(crate) jobs: mpsc::Receiver<Job>,
    pub(crate) pending: Option<oneshot::Sender<Reply>>,
    // Dropping this sender cancels the driver and any unfinished streams.
    pub(crate) _stop: oneshot::Sender<()>,
}

impl Session {
    pub(crate) fn next(&mut self, detached: bool) -> Result<Output, String> {
        if self.pending.is_some() {
            return Err("reply required before next request".into());
        }
        while let Some(job) = crate::http_cancel::receive(&self.jobs)? {
            // A queued stream can expire or be reset while Lisp is busy
            // handling another stream. Do not dispatch stale requests.
            if !job.reply.is_closed() {
                if detached {
                    return crate::net::exchange(job);
                }
                // Legacy clients have no tunnel handle. Reject only the
                // extended CONNECT, preserving the next ordinary request.
                if job.request.method == "CONNECT" {
                    let _ = job.reply.send(Reply::error(400));
                    continue;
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

    pub(crate) fn reply(
        &mut self,
        status: i64,
        parts: &[Arg],
        headers: http::HeaderMap,
    ) -> Result<Output, String> {
        send_reply(&mut self.pending, status, parts, headers)
    }
}

pub(crate) type Body = tokio::sync::mpsc::Receiver<Option<Bytes>>;

pub(crate) struct Exchange {
    pub(crate) lifetime: tokio::sync::watch::Receiver<Arc<Server>>,
    tunnel: bool,
    output: Option<Writer>,
    finished: bool,
    eof: bool,
    body: Option<Body>,
    request: Option<Request>,
    pending: Option<oneshot::Sender<Reply>>,
}

impl Exchange {
    pub(crate) fn new(job: Job) -> Self {
        Self {
            lifetime: job.lifetime,
            tunnel: job.request.method == "CONNECT",
            output: None,
            finished: false,
            eof: false,
            request: Some(job.request),
            body: job.body,
            pending: Some(job.reply),
        }
    }

    fn start(&mut self, status: StatusCode, headers: http::HeaderMap) -> Result<Writer, String> {
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        self.pending
            .take()
            .ok_or("response already started")?
            .send(Reply {
                headers,
                status,
                binary: true,
                data: Bytes::new(),
                chunks: Some(rx),
                tunnel: self.tunnel,
            })
            .map_err(|_| "stream closed")?;
        Ok(Writer(tx))
    }

    pub(crate) fn tunnel(&mut self, headers: http::HeaderMap) -> Result<Tunnel, String> {
        if !self.tunnel {
            return Err("expected WebSocket CONNECT".into());
        }
        let body = self.body.take().ok_or("missing tunnel body")?;
        Ok(Tunnel {
            body,
            buffer: Bytes::new(),
            writer: self.start(StatusCode::OK, headers)?,
            eof: false,
        })
    }

    pub(crate) fn begin(
        &mut self,
        status: i64,
        headers: http::HeaderMap,
    ) -> Result<Output, String> {
        if self.tunnel {
            return Err("expected HTTP request".into());
        }
        let status = status_code(status)?;
        if status == StatusCode::NO_CONTENT {
            return Err("204 response cannot stream a body".into());
        }
        self.output = Some(self.start(status, headers)?);
        Ok(Output::Success)
    }

    pub(crate) fn write(&mut self, data: Option<&[u8]>) -> Result<Output, String> {
        if self.finished && data.is_none() {
            return Ok(Output::Success);
        }
        let writer = self.output.as_ref().ok_or("response not streaming")?;
        if let Some(bytes) = data {
            writer.send(bytes)?;
        } else {
            writer.finish()?;
            self.output = None;
            self.finished = true;
        }
        Ok(Output::Success)
    }

    pub(crate) fn read(&mut self) -> Result<Output, String> {
        if self.eof {
            return Ok(Output::Eof);
        }
        let body = self.body.as_mut().ok_or("expected streaming body")?;
        match crate::http_cancel::wait_io(body.recv())? {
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

    pub(crate) fn reply(
        &mut self,
        status: i64,
        parts: &[Arg],
        headers: http::HeaderMap,
    ) -> Result<Output, String> {
        send_reply(&mut self.pending, status, parts, headers)
    }
}

// A one-slot queue bounds outstanding output even when the peer stalls.
// Only an explicit end marker signals success. Dropping the writer aborts.
struct Writer(tokio::sync::mpsc::Sender<Option<Bytes>>);
impl Writer {
    fn send(&self, data: &[u8]) -> Result<(), String> {
        for piece in data.chunks(16384) {
            crate::http_cancel::wait_io(self.0.send(Some(Bytes::copy_from_slice(piece))))?
                .map_err(|_| "stream closed")?;
        }
        Ok(())
    }
    fn finish(&self) -> Result<(), String> {
        crate::http_cancel::wait_io(self.0.send(None))?.map_err(|_| "stream closed".into())
    }
}

pub(crate) struct Tunnel {
    body: Body,
    buffer: Bytes,
    writer: Writer,
    eof: bool,
}

impl std::io::Read for Tunnel {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.eof || buf.is_empty() {
            return Ok(0);
        }
        if self.buffer.is_empty() {
            match crate::http_cancel::wait_io(self.body.recv()).map_err(std::io::Error::other)? {
                Some(Some(data)) => self.buffer = data,
                Some(None) => {
                    self.eof = true;
                    return Ok(0);
                }
                None => return Err(std::io::ErrorKind::ConnectionReset.into()),
            }
        }
        let n = buf.len().min(self.buffer.len());
        buf[..n].copy_from_slice(&self.buffer.split_to(n));
        Ok(n)
    }
}

impl std::io::Write for Tunnel {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.writer.send(buf).map_err(std::io::Error::other)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.writer.finish();
    }
}

fn status_code(status: i64) -> Result<StatusCode, String> {
    u16::try_from(status)
        .ok()
        .and_then(|n| StatusCode::from_u16(n).ok())
        .filter(|s| !s.is_informational())
        .ok_or_else(|| "invalid status".into())
}

fn send_reply(
    pending: &mut Option<oneshot::Sender<Reply>>,
    status: i64,
    parts: &[Arg],
    headers: http::HeaderMap,
) -> Result<Output, String> {
    let status = status_code(status)?;
    let parts = if status == StatusCode::NO_CONTENT {
        &[]
    } else {
        parts
    };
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
        headers,
        status,
        binary,
        data: data.into(),
        chunks: None,
        tunnel: false,
    });
    Ok(Output::Success)
}

pub(crate) fn negotiate(
    stream: TcpStream,
    config: Arc<rustls::ServerConfig>,
    path: Arc<str>,
    advertisement: Option<crate::http3::Advertisement>,
    server: Arc<Server>,
) -> Result<crate::tls::State, String> {
    let rt = DRIVER.as_ref().map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();
    let pending = server.handshake(handshake(
        stream,
        config,
        path,
        advertisement,
        server.clone(),
    ));
    let request = crate::http_cancel::current();
    rt.spawn(async move {
        let result = tokio::select! {
            biased;
            _ = crate::http_cancel::cancelled(request) => None,
            value = pending => value,
        }
        .ok_or_else(|| "TLS timeout or shutdown".to_string())
        .and_then(|result| result.map_err(|e| e.to_string()));
        let _ = tx.send(result);
    });
    // The driver owns the sole deadline and drops tx on cancellation.
    rx.recv().map_err(|e| e.to_string())?
}

async fn handshake(
    stream: TcpStream,
    config: Arc<rustls::ServerConfig>,
    path: Arc<str>,
    advertisement: Option<crate::http3::Advertisement>,
    server: Arc<Server>,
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
            conn,
            crate::http_io::Socket(socket),
        )))));
    }
    let (sender, jobs) = mpsc::sync_channel(STREAMS);
    let (stop, stopped) = oneshot::channel();
    tokio::spawn(async move {
        tokio::select! {
            _ = stopped => (),
            _ = server.forced() => (),
            _ = drive(tls, sender, path, advertisement,server.clone()) => (),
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
    advertisement: Option<crate::http3::Advertisement>,
    server: Arc<Server>,
) -> Result<(), h2::Error> {
    let handshake = h2::server::Builder::new()
        .enable_connect_protocol()
        .max_concurrent_streams(STREAMS as u32)
        // A paused consumer can occupy a stream window. Reserve enough
        // connection credit for the other streams to keep making progress.
        .initial_connection_window_size((STREAMS * LIMIT) as u32)
        .max_header_list_size(32768)
        .handshake(tls);
    let Some(connection) = server.handshake(handshake).await else {
        return Ok(());
    };
    let mut connection = connection?;
    let mut tasks = tokio::task::JoinSet::new();
    let mut accepted = 0;
    let mut draining = false;
    loop {
        tokio::select! {
            biased;
            _ = server.stopping(), if !draining => {
                draining=true;
                connection.graceful_shutdown();
            }
            _ = tokio::time::sleep(server.timeouts().idle), if !draining && tasks.is_empty() => {
                // Idle connections have no in-flight streams. Flush GOAWAY
                // and TLS close_notify without waiting for a peer round trip.
                connection.abrupt_shutdown(h2::Reason::NO_ERROR);
                let close = std::future::poll_fn(|cx| connection.poll_closed(cx));
                return tokio::time::timeout(server.timeouts().io, close).await.unwrap_or(Ok(()));
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => (),
            stream = connection.accept() => {
                let Some((req, mut respond)) = stream.transpose()? else {
                    return Ok(());
                };
                if draining || server.draining() {
                    respond.send_reset(h2::Reason::REFUSED_STREAM);
                    continue;
                }
                accepted += 1;
                if accepted == 100 {
                    connection.graceful_shutdown();
                }
                if accepted > 100 || tasks.len() >= STREAMS {
                    respond.send_reset(h2::Reason::REFUSED_STREAM);
                    continue;
                }
                let jobs = jobs.clone();
                let path = server.path(&path);
                let server = server.clone();
                let advertisement = advertisement.clone();
                tasks.spawn(async move {
                    let progress = tokio::sync::Notify::new();
                    let exchange = serve(req, respond, jobs, &path, &progress, advertisement,server.clone());
                    tokio::pin!(exchange);
                    loop {
                        tokio::select! {
                            _ = &mut exchange => break,
                            _ = progress.notified() => (),
                            _ = tokio::time::sleep(server.timeouts().stream) => break,
                        }
                    }
                });
            }
        }
    }
}

pub(crate) fn request_head(parts: http::request::Parts, path: &str) -> Result<Request, u16> {
    if parts.headers.len() > 64 {
        return Err(400);
    }
    let target = parts.uri.path_and_query().ok_or(400u16)?.as_str();
    if !target.starts_with('/') || target.contains('\0') {
        return Err(400);
    }
    let mut headers = std::collections::HashMap::<String, String>::new();
    for (key, value) in &parts.headers {
        let value = value.to_str().map_err(|_| 400u16)?;
        if let Some(previous) = headers.get_mut(key.as_str()) {
            previous.push_str(match key.as_str() {
                "cookie" => "; ",
                "sec-websocket-protocol" | "sec-websocket-extensions" => ", ",
                _ => return Err(400),
            });
            previous.push_str(value);
        } else {
            headers.insert(key.to_string(), value.to_string());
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
    Ok(Request {
        method: parts.method.to_string(),
        target: target.into(),
        headers,
        body: Vec::new(),
        streaming,
    })
}

pub(crate) fn validate_method(
    parts: &http::request::Parts,
    protocol: Option<&str>,
) -> Result<(), u16> {
    if parts.method == http::Method::CONNECT {
        if protocol != Some("websocket")
            || parts.uri.scheme_str() != Some("https")
            || parts.uri.authority().is_none()
            || parts
                .headers
                .get("sec-websocket-version")
                .map(|v| v.as_bytes())
                != Some(b"13".as_slice())
            || [
                "content-length",
                "sec-websocket-key",
                "sec-websocket-accept",
            ]
            .iter()
            .any(|k| parts.headers.contains_key(*k))
        {
            return Err(400);
        }
    } else if protocol.is_some() || !matches!(parts.method, http::Method::GET | http::Method::POST)
    {
        return Err(400);
    }
    Ok(())
}

async fn read_request(
    req: http::Request<h2::RecvStream>,
    path: &str,
    progress: &tokio::sync::Notify,
) -> Result<(Request, Option<h2::RecvStream>), u16> {
    let (parts, mut stream) = req.into_parts();
    let tunnel = parts.method == http::Method::CONNECT;
    let protocol = parts
        .extensions
        .get::<h2::ext::Protocol>()
        .map(|p| p.as_str());
    validate_method(&parts, protocol)?;
    let mut request = request_head(parts, path)?;
    let streaming = request.streaming;
    if streaming || tunnel {
        return Ok((request, Some(stream)));
    }
    let body = &mut request.body;
    while let Some(data) = stream.data().await {
        let data = data.map_err(|_| 400u16)?;
        if data.len() > LIMIT - body.len() {
            return Err(413);
        }
        if !data.is_empty() {
            progress.notify_one();
        }
        body.extend_from_slice(&data);
        stream
            .flow_control()
            .release_capacity(data.len())
            .map_err(|_| 400u16)?;
    }
    stream.trailers().await.map_err(|_| 400u16)?;
    if request.method == "GET" && !body.is_empty() {
        return Err(400);
    }
    Ok((request, None))
}

// Bound unread data and return flow-control credit only as the worker
// makes room. Only a clean end (including trailers) sends the EOF marker.
async fn pump(
    mut stream: h2::RecvStream,
    tx: tokio::sync::mpsc::Sender<Option<Bytes>>,
    tunnel: bool,
    progress: &tokio::sync::Notify,
) -> Result<(), u16> {
    let mut remaining = crate::http::MAX_STREAM;
    while let Some(frame) = stream.data().await {
        let data = frame.map_err(|_| 400u16)?;
        let n = data.len();
        if n == 0 {
            continue;
        }
        if !tunnel {
            remaining = remaining.checked_sub(n).ok_or(413u16)?;
        }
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
    advertisement: Option<crate::http3::Advertisement>,
    server: Arc<Server>,
) -> Result<(), h2::Error> {
    let (_guard, lifetime) = tokio::sync::watch::channel(server);
    match read_request(req, path, progress).await {
        Ok((request, stream)) => {
            let tunnel = request.method == "CONNECT";
            let (tx, body) = tokio::sync::mpsc::channel(1);
            let (reply, rx) = oneshot::channel();
            if jobs
                .try_send(Job {
                    lifetime,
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
                    && let Err(code) = pump(stream, tx, tunnel, progress).await
                {
                    return code;
                }
                std::future::pending().await
            };
            tokio::pin!(upload);
            let reply = tokio::select! {
                biased;
                _ = std::future::poll_fn(|cx| respond.poll_reset(cx)) => return Ok(()),
                code = &mut upload => return respond_with(respond, advertisement, Reply::error(code), progress).await,
                reply = rx => match reply {
                    Ok(value) => value,
                    Err(_) => return Ok(()),
                },
            };
            if tunnel && !reply.tunnel && reply.status.is_success() {
                return respond_with(respond, advertisement, Reply::error(400), progress).await;
            }
            if reply.chunks.is_some() {
                // Keep the read half progressing while a producer writes.
                tokio::select! {
                    _ = &mut upload => Ok(()),
                    result = respond_with(respond, advertisement, reply, progress) => result,
                }
            } else {
                respond_with(respond, advertisement, reply, progress).await
            }
        }
        Err(code) => respond_with(respond, advertisement, Reply::error(code), progress).await,
    }
}

async fn respond_with(
    mut respond: SendResponse<Bytes>,
    advertisement: Option<crate::http3::Advertisement>,
    reply: Reply,
    progress: &tokio::sync::Notify,
) -> Result<(), h2::Error> {
    let mut reply = reply;
    let mut response = reply.response();
    if let Some(value) = advertisement.and_then(|ad| ad.value()) {
        response.headers_mut().insert(
            "alt-svc",
            http::HeaderValue::from_str(&value).expect("numeric port"),
        );
    }
    let empty = reply.chunks.is_none() && reply.data.is_empty();
    let mut out = respond.send_response(response, empty)?;
    if let Some(mut chunks) = reply.chunks {
        let mut batch = bytes::BytesMut::new();
        let flush = tokio::time::sleep(Duration::ZERO);
        tokio::pin!(flush);
        loop {
            // Batch tiny producer writes for at most a millisecond. A burst
            // of single-byte DATA frames can exhaust a peer's frame budget.
            tokio::select! {
                biased;
                _ = std::future::poll_fn(|cx| out.poll_reset(cx)) => return Ok(()),
                _ = &mut flush, if !batch.is_empty() => {
                    send_data(&mut out,batch.split().freeze(),false, progress).await?;
                }
                next = chunks.recv() => match next {
                    Some(Some(data)) if batch.is_empty() && (reply.tunnel || data.len()>=16384) => {
                        send_data(&mut out,data,false, progress).await?;
                    }
                    Some(Some(data)) => {
                        if batch.is_empty(){
                            flush.as_mut().reset(tokio::time::Instant::now()+Duration::from_millis(1));
                        }
                        batch.extend_from_slice(&data);
                        if batch.len()>=16384 {
                            send_data(&mut out,batch.split().freeze(),false, progress).await?;
                        }
                    }
                    Some(None) if batch.is_empty()=>return out.send_data(Bytes::new(),true),
                    Some(None)=>return send_data(&mut out,batch.freeze(),true, progress).await,
                    None=>{
                        out.send_reset(h2::Reason::INTERNAL_ERROR);
                        return Ok(());
                    }
                }
            }
        }
    }
    send_data(&mut out, reply.data, true, progress).await
}

async fn send_data(
    out: &mut h2::SendStream<Bytes>,
    mut data: Bytes,
    last: bool,
    progress: &tokio::sync::Notify,
) -> Result<(), h2::Error> {
    while !data.is_empty() {
        out.reserve_capacity(data.len().min(16384));
        let Some(capacity) = std::future::poll_fn(|cx| out.poll_capacity(cx)).await else {
            break;
        };
        let piece = data.split_to(capacity?.min(data.len()));
        out.send_data(piece, last && data.is_empty())?;
        progress.notify_one();
    }
    Ok(())
}
