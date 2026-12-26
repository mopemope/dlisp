//! Process-local TCP handles shared by the evaluator and compiled code.
//! Never hold the handle table lock across socket operations.
use crate::errors::{gc_string, raise_message};
use crate::http_io::Socket as Transport;
use crate::http_server::{Peer, Server};
use crate::lists::list_to_vec;
use crate::tls::State;
use crate::value::{DlispValue, ValueType};
use crate::{dlisp_make_bool, dlisp_make_int, dlisp_make_nil};
use std::collections::HashMap;
use std::ffi::CStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

pub(crate) enum Socket {
    Service(Arc<Server>, i64),
    Cancellation(Arc<crate::http_cancel::Request>),
    ChunkWriter(Mutex<Option<Arc<Socket>>>),
    WsParts(bool, Mutex<Box<crate::websocket::Parts>>),
    Ws(Mutex<crate::websocket::Session>),
    Quic(crate::http3::Listener, Arc<Server>),
    Listener(TcpListener, Option<Arc<rustls::ServerConfig>>, Arc<Server>),
    Tls(Mutex<State>, Option<crate::http3::Advertisement>, Arc<Peer>),
    Body(Arc<Socket>, Mutex<crate::http::Body>),
    Exchange(Mutex<crate::http2::Exchange>),
    Stream {
        peer: Arc<Peer>,
        reader: Mutex<BufReader<Transport>>,
        writer: Mutex<Transport>,
    },
}

pub(crate) fn transient_accept(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::Interrupted | std::io::ErrorKind::ConnectionAborted
    )
}

impl Socket {
    fn server(&self) -> Result<&Arc<Server>, String> {
        match self {
            Self::Listener(_, _, server) | Self::Quic(_, server) => Ok(server),
            _ => Err("expected listener".into()),
        }
    }
    fn peer(&self) -> Result<&Arc<Peer>, String> {
        match self {
            Self::Tls(_, _, peer) | Self::Stream { peer, .. } => Ok(peer),
            _ => Err("expected client".into()),
        }
    }

    pub(crate) fn advertisement(&self) -> Option<String> {
        match self {
            Self::Tls(_, Some(advertisement), _) => advertisement.value(),
            _ => None,
        }
    }

    fn read(
        &self,
        f: impl FnOnce(&mut dyn BufRead) -> Result<Output, String>,
    ) -> Result<Output, String> {
        match self {
            Self::Stream { reader, .. } => f(&mut *reader.lock().unwrap()),
            Self::Tls(stream, ..) => f(stream.lock().unwrap().raw()?),
            _ => Err("expected stream".into()),
        }
    }

    pub(crate) fn write(
        &self,
        f: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
    ) -> Result<Output, String> {
        match self {
            Self::Stream { writer, .. } => f(&mut *writer.lock().unwrap()),
            Self::Tls(stream, ..) => {
                let mut tls = stream.lock().unwrap();
                let out = tls.raw()?;
                f(out).and_then(|()| out.flush())
            }
            _ => return Err("expected stream".into()),
        }
        .map_err(|e| e.to_string())?;
        Ok(Output::Success)
    }
}

#[derive(Default)]
struct Table {
    next: i64,
    sockets: HashMap<i64, Arc<Socket>>,
}

static TABLE: LazyLock<Mutex<Table>> = LazyLock::new(Mutex::default);

fn insert(socket: Socket) -> Result<Output, String> {
    let mut table = TABLE.lock().unwrap();
    let id = table.next.checked_add(1).ok_or("TCP handles exhausted")?;
    table.next = id;
    table.sockets.insert(id, Arc::new(socket));
    Ok(Output::Int(id))
}

pub(crate) fn exchange(job: crate::http2::Job) -> Result<Output, String> {
    insert(Socket::Exchange(Mutex::new(crate::http2::Exchange::new(
        job,
    ))))
}

pub(crate) fn release_request(token: i64) {
    TABLE.lock().unwrap().sockets.remove(&token);
}

fn lookup(id: i64) -> Result<Arc<Socket>, String> {
    TABLE
        .lock()
        .unwrap()
        .sockets
        .get(&id)
        .cloned()
        .ok_or_else(|| "invalid TCP handle".into())
}

pub struct Request {
    pub method: String,
    pub target: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub streaming: bool,
}

pub enum Arg {
    Headers(Vec<(String, String)>),
    Parts(Vec<Arg>),
    Text(String),
    Bytes(Vec<u8>),
    Int(i64),
    Other,
}

pub enum Output {
    Part(&'static str, Vec<u8>, &'static str),
    Request(Request),
    Text(String),
    Bytes(Vec<u8>),
    Int(i64),
    Success,
    Eof,
}

fn read_line(reader: &mut dyn BufRead) -> Result<Output, String> {
    const LIMIT: u64 = 8192;
    let mut line = Vec::new();
    let n = reader
        .take(LIMIT + 1)
        .read_until(b'\n', &mut line)
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Ok(Output::Eof);
    }
    if n as u64 > LIMIT {
        return Err("line exceeds 8192 bytes".into());
    }
    if line.contains(&0) {
        return Err("line contains NUL".into());
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    String::from_utf8(line)
        .map(Output::Text)
        .map_err(|e| e.to_string())
}

pub fn call(name: &str, args: &[Arg]) -> Result<Output, String> {
    dispatch(name, args).map_err(|error| {
        if error == crate::http_cancel::CANCELLED
            || (matches!(
                name,
                "http-body-next"
                    | "http-stream-write"
                    | "websocket-read"
                    | "websocket-read-part"
                    | "websocket-write"
                    | "websocket-write-part"
            ) && crate::http_cancel::check().is_err())
        {
            crate::http_cancel::CANCELLED.to_string()
        } else {
            format!("{name}: {error}")
        }
    })
}

fn attach_stream(
    stream: std::net::TcpStream,
    server: Arc<Server>,
    config: Option<Arc<rustls::ServerConfig>>,
    advertisement: Option<crate::http3::Advertisement>,
) -> Result<Output, String> {
    let io_error = |e: std::io::Error| e.to_string();
    stream.set_nonblocking(false).map_err(io_error)?;
    let timeout = Some(server.timeouts().io);
    stream.set_read_timeout(timeout).map_err(io_error)?;
    stream.set_write_timeout(timeout).map_err(io_error)?;
    let peer = server.attach(Some(&stream))?;
    if let Some(config) = config {
        return insert(Socket::Tls(
            Mutex::new(State::Fresh(stream, config)),
            advertisement,
            peer,
        ));
    }
    insert(Socket::Stream {
        peer,
        reader: Mutex::new(BufReader::new(Transport(
            stream.try_clone().map_err(io_error)?,
        ))),
        writer: Mutex::new(Transport(stream)),
    })
}

fn dispatch(name: &str, args: &[Arg]) -> Result<Output, String> {
    use Arg::{Int, Text};
    let io_error = |e: std::io::Error| e.to_string();
    match (name, args) {
        ("http-settings", [Text(op)]) if op == "native-workers" => {
            Ok(Output::Int(crate::native::process_limit()? as i64))
        }
        ("http-settings", [Text(op), Int(n)]) if op == "native-workers" => {
            crate::native::set_process_limit(*n)?;
            Ok(Output::Success)
        }
        ("string-byte-length", [Text(s)]) => Ok(Output::Int(s.len() as i64)),
        ("http3-listen" | "https-listen", [Text(addr), Text(cert), Text(key), rest @ ..]) => {
            let ca = match rest {
                [] => None,
                [Text(path)] => Some(path.as_str()),
                _ => return Err("expected address, cert, key and optional client CA".into()),
            };
            let config = crate::tls::config(cert, key, ca)?;
            insert(Socket::Quic(
                crate::http3::Listener::new(addr, config, name == "https-listen")?,
                Server::new(),
            ))
        }
        ("tcp-listen", [Text(addr)])
        | ("tls-listen", [Text(addr), Text(_), Text(_)])
        | ("tls-listen", [Text(addr), Text(_), Text(_), Text(_)]) => {
            let config = match args {
                [_, Text(cert), Text(key)] => Some(crate::tls::config(cert, key, None)?),
                [_, Text(cert), Text(key), Text(ca)] => {
                    Some(crate::tls::config(cert, key, Some(ca))?)
                }
                _ => None,
            };
            let addr = addr.parse::<SocketAddr>().map_err(|e| e.to_string())?;
            let listener = TcpListener::bind(addr).map_err(io_error)?;
            listener.set_nonblocking(true).map_err(io_error)?;
            insert(Socket::Listener(listener, config, Server::new()))
        }
        ("tcp-local-addr", [Int(id)]) => {
            let socket = lookup(*id)?;
            if let Socket::Quic(listener, _) = socket.as_ref() {
                return listener.addr().map(Output::Text);
            }
            let Socket::Listener(listener, _, _) = socket.as_ref() else {
                return Err("expected listener".into());
            };
            Ok(Output::Text(
                listener.local_addr().map_err(io_error)?.to_string(),
            ))
        }
        ("tcp-accept", [Int(id)]) => {
            // Reacquire the handle on every attempt so close can release the
            // listener even when no peer ever connects. IDs are never reused.
            let (stream, config, advertisement, server) = loop {
                crate::http_cancel::check()?;
                let socket = lookup(*id)?;
                if let Socket::Quic(listener, _) = socket.as_ref() {
                    let server = socket.server()?;
                    use crate::http3::Accepted;
                    match listener.accept()? {
                        Accepted::Quic(incoming) => {
                            return insert(Socket::Tls(
                                Mutex::new(State::Quic(incoming)),
                                None,
                                server.attach(None)?,
                            ));
                        }
                        Accepted::Tcp(stream, config, advertisement) => {
                            break (stream, Some(config), Some(advertisement), server.clone());
                        }
                    }
                }
                let Socket::Listener(listener, config, server) = socket.as_ref() else {
                    return Err("expected listener".into());
                };
                match listener.accept() {
                    Ok((stream, _)) => break (stream, config.clone(), None, server.clone()),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        drop(socket);
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) if transient_accept(&e) => continue,
                    Err(e) => return Err(e.to_string()),
                }
            };
            attach_stream(stream, server, config, advertisement)
        }
        ("tcp-connect", [Text(address), Int(ms @ 1..=86_400_000)]) => {
            crate::http_cancel::check()?;
            // Drive asynchronous DNS and all address attempts under a single
            // deadline, even when a JIT call blocks its current-thread runtime.
            let _driver = crate::http2::DRIVER
                .as_ref()
                .map_err(|e| e.to_string())?
                .enter();
            let stream = crate::http_cancel::wait_io(async {
                tokio::time::timeout(
                    Duration::from_millis(*ms as u64),
                    tokio::net::TcpStream::connect(address.as_str()),
                )
                .await
                .map_err(|_| "timeout")?
                .and_then(tokio::net::TcpStream::into_std)
                .map_err(io_error)
            })??;
            crate::http_cancel::check()?;
            attach_stream(stream, Server::new(), None, None)
        }
        (
            "http-settings",
            [
                Int(id),
                Text(mode),
                Int(connections),
                Int(workers),
                Int(io),
                Int(handshake),
                Int(idle),
                Int(stream),
                Int(grace),
                path,
                extra @ ..,
            ],
        ) => {
            let (request_ms, native) = match extra {
                [] => (-1, 0),
                [Int(ms)] => (*ms, 0),
                [Int(ms), Int(limit)] => (*ms, *limit),
                _ => return Err("invalid request timeout".into()),
            };
            let start = match mode.as_str() {
                "start" => true,
                "update" => false,
                _ => return Err("invalid settings operation".into()),
            };
            let path = match path {
                Text(s) => Some(s.as_str()),
                Int(0) if !start => None,
                _ => return Err("invalid streaming path".into()),
            };
            let socket = lookup(*id)?;
            let server = socket.server()?;
            server.configure_service(
                start,
                [*connections, *workers],
                [*io, *handshake, *idle, *stream, *grace],
                request_ms,
                native,
                path,
            )?;
            if start {
                insert(Socket::Service(server.clone(), *id))
            } else {
                Ok(Output::Success)
            }
        }
        ("http-settings", [Int(id), Text(path)]) => Ok(Output::Text(
            lookup(*id)?
                .peer()?
                .server
                .path(&path.as_str().into())
                .to_string(),
        )),
        ("http-pool", [Int(id), Text(op)]) => {
            let socket = lookup(*id)?;
            let Socket::Service(server, _) = socket.as_ref() else {
                return Err("expected service".into());
            };
            if op == "finish" {
                TABLE.lock().unwrap().sockets.remove(id);
                return Ok(Output::Success);
            }
            Ok(server.pool(op)?.map_or(Output::Eof, Output::Int))
        }
        ("http-cancel", [Int(id), Text(mode)]) if mode == "pool" => {
            let socket = lookup(*id)?;
            let Socket::Service(server, listener) = socket.as_ref() else {
                return Err("expected service".into());
            };
            let listener = *listener;
            let server = server.clone();
            crate::http_cancel::supervise_pool(*id, move || {
                // IDs are never reused. A concurrently closed listener may
                // already be gone, but its active requests still need a stop.
                let _ = dispatch("tcp-close", &[Int(listener)]);
                server.force_stop();
            })?;
            Ok(Output::Success)
        }
        ("http-cancel", [Int(id), Text(mode)]) if mode == "begin" => {
            use crate::http_cancel::{Request, Source};
            let socket = lookup(*id)?;
            let source = match socket.as_ref() {
                Socket::Exchange(stream) => Source::Stream(stream.lock().unwrap().lifetime.clone()),
                other => Source::Tcp(Arc::downgrade(other.peer()?)),
            };
            let request = Request::new(source);
            let Output::Int(token) = insert(Socket::Cancellation(request.clone()))? else {
                unreachable!()
            };
            crate::http_cancel::enter(*id, token, request);
            Ok(Output::Int(token))
        }
        ("http-cancel", [Int(id), Text(mode)]) if mode == "end" => {
            crate::http_cancel::leave(*id);
            Ok(Output::Success)
        }
        ("http-cancel", [Int(id), Text(mode)]) if mode == "expired" || mode == "dispatch" => {
            let socket = lookup(*id)?;
            let Socket::Cancellation(r) = socket.as_ref() else {
                return Err("expected request token".into());
            };
            let yes = if mode == "expired" {
                r.expired()
            } else {
                r.can_dispatch()
            };
            Ok(if yes { Output::Success } else { Output::Eof })
        }
        ("http-cancel", [Int(id), Text(mode), Int(ms)]) if mode == "timeout" => {
            let socket = lookup(*id)?;
            let Socket::Cancellation(r) = socket.as_ref() else {
                return Err("expected request token".into());
            };
            r.set_timeout(*ms)?;
            Ok(Output::Success)
        }
        ("http-cancel", [Int(id), Int(ms)]) if (0..=86_400_000).contains(ms) => {
            let socket = lookup(*id)?;
            let duration = Duration::from_millis(*ms as u64);
            let cancelled = match socket.as_ref() {
                Socket::Service(server, _) => server.cancelled(duration),
                Socket::Cancellation(r) => r.wait(duration),
                _ => return Err("expected request token".into()),
            };
            Ok(if cancelled {
                Output::Success
            } else {
                Output::Eof
            })
        }
        (
            "http-timeouts",
            [
                Int(id),
                Int(io),
                Int(handshake),
                Int(idle),
                Int(stream),
                Int(grace),
            ],
        ) => {
            lookup(*id)?
                .server()?
                .configure([*io, *handshake, *idle, *stream, *grace])?;
            Ok(Output::Success)
        }
        ("http-draining", [Int(id)]) => Ok(if lookup(*id)?.peer()?.server.draining() {
            Output::Success
        } else {
            Output::Eof
        }),
        #[cfg(not(unix))]
        ("http-shutdown", [Int(id), Text(mode)]) if mode == "signals" => {
            lookup(*id)?.server()?;
            Ok(Output::Eof)
        }
        #[cfg(unix)]
        ("http-shutdown", [Int(id), Text(mode)]) if mode == "signals" => {
            use tokio::signal::unix::{SignalKind, signal};
            let socket = lookup(*id)?;
            let mut phase = socket.server()?.subscribe();
            let rt = crate::http2::DRIVER.as_ref().map_err(|e| e.to_string())?;
            let _guard = rt.enter();
            let mut interrupt = signal(SignalKind::interrupt()).map_err(io_error)?;
            let mut terminate = signal(SignalKind::terminate()).map_err(io_error)?;
            // Do not hold the listener alive while waiting for process signals.
            let listener = *id;
            rt.spawn(async move {
                tokio::select! {
                    _ = phase.changed() => return,
                    Some(()) = interrupt.recv() => (),
                    Some(()) = terminate.recv() => (),
                }
                let _ = dispatch("http-shutdown", &[Arg::Int(listener)]);
            });
            Ok(Output::Success)
        }
        ("http-shutdown", [Int(id)]) => {
            let socket = lookup(*id)?;
            let server = socket.server()?;
            let rt = crate::http2::DRIVER.as_ref().map_err(|e| e.to_string())?;
            TABLE
                .lock()
                .unwrap()
                .sockets
                .remove(id)
                .ok_or("listener closed")?;
            server.shutdown(rt);
            if let Socket::Quic(listener, _) = socket.as_ref() {
                listener.stop();
            }
            Ok(Output::Success)
        }
        ("http-alt-svc", [Int(id)]) => Ok(lookup(*id)?
            .advertisement()
            .map_or(Output::Eof, Output::Text)),
        ("http-negotiate", [Int(id), rest @ ..]) => {
            let path = match rest {
                [] => "",
                [Text(path)] => path,
                _ => return Err("invalid streaming path".into()),
            };
            match lookup(*id)?.as_ref() {
                Socket::Stream { .. } => Ok(Output::Text("http/1.1".into())),
                Socket::Tls(state, advertisement, peer) => Ok(Output::Text(
                    state
                        .lock()
                        .unwrap()
                        .negotiate(path, advertisement.clone(), peer.server.clone())?
                        .into(),
                )),
                _ => Err("expected stream".into()),
            }
        }
        ("websocket-open", [Int(id), Text(key), rest @ ..]) => {
            let (parts, selected, offered, extensions) = match rest {
                [] => (false, "", "", ""),
                [Text(mode)] if mode == "parts" => (true, "", "", ""),
                [Text(mode), Text(selected), Text(offered), Text(ext)]
                    if mode == "parts" || mode == "messages" =>
                {
                    (
                        mode == "parts",
                        selected.as_str(),
                        offered.as_str(),
                        ext.as_str(),
                    )
                }
                _ => return Err("invalid WebSocket mode".into()),
            };
            let socket = lookup(*id)?;
            if !matches!(
                &*socket,
                Socket::Stream { .. } | Socket::Tls(..) | Socket::Exchange(_)
            ) {
                return Err("expected stream".into());
            }
            insert(crate::websocket::Session::open(
                socket, key, parts, selected, offered, extensions,
            )?)
        }
        ("websocket-read-part" | "websocket-write-part", [Int(id), rest @ ..]) => {
            let socket = lookup(*id)?;
            let Socket::WsParts(true, ws) = socket.as_ref() else {
                return Err("expected streaming WebSocket".into());
            };
            let mut ws = ws.lock().unwrap();
            match (name, rest) {
                ("websocket-read-part", []) => ws.read(),
                ("websocket-write-part", [Text(kind), Arg::Bytes(data), Text(boundary)]) => {
                    ws.write(kind, data, boundary)
                }
                _ => Err("invalid WebSocket part arguments".into()),
            }
        }
        ("websocket-read" | "websocket-write", [Int(id), rest @ ..]) => {
            let socket = lookup(*id)?;
            if let Socket::WsParts(false, ws) = socket.as_ref() {
                let mut ws = ws.lock().unwrap();
                return match (name, rest) {
                    ("websocket-read", []) => ws.message(),
                    ("websocket-write", [data]) => ws.send_message(data),
                    _ => Err("invalid WebSocket arguments".into()),
                };
            }
            let Socket::Ws(ws) = socket.as_ref() else {
                return Err("expected WebSocket".into());
            };
            let mut ws = ws.lock().unwrap();
            match (name, rest) {
                ("websocket-read", []) => ws.read(),
                ("websocket-write", [data]) => ws.write(data),
                _ => Err("invalid WebSocket arguments".into()),
            }
        }
        ("http-body-open", [Int(id), size]) => {
            let socket = lookup(*id)?;
            if !matches!(&*socket, Socket::Stream { .. } | Socket::Tls(..)) {
                return Err("expected stream".into());
            }
            let length = match size {
                Int(n) if (0..=crate::http::MAX_STREAM as i64).contains(n) => Some(*n as usize),
                Text(t) if t == "chunked" => None,
                _ => return Err("invalid body length".into()),
            };
            insert(Socket::Body(
                socket,
                Mutex::new(crate::http::Body::new(length, crate::http::MAX_STREAM)),
            ))
        }
        ("http-body-next", [Int(id)]) => match &*lookup(*id)? {
            Socket::Exchange(stream) => stream.lock().unwrap().read(),
            Socket::Body(socket, body) => socket.read(|reader| body.lock().unwrap().next(reader)),
            _ => Err("expected streaming body".into()),
        },
        ("http-body-next", [Int(id), Text(mode)]) if mode == "status" => match &*lookup(*id)? {
            Socket::Body(_, body) => {
                let body = body.lock().unwrap();
                Ok(Output::Int(if body.failed {
                    400
                } else if body.done {
                    200
                } else {
                    0
                }))
            }
            _ => Err("expected HTTP/1.1 body".into()),
        },
        ("http-format-headers", [Arg::Headers(fields)]) => {
            crate::http::format_headers(fields, None)
        }
        ("http-format-headers", [Arg::Headers(fields), Text(default_type)]) => {
            crate::http::format_headers(fields, Some(default_type))
        }
        ("http2-next" | "http2-reply", [Int(id), rest @ ..]) => {
            let (rest, headers) = match (name, rest) {
                ("http2-reply", [args @ .., Arg::Headers(fields)]) => {
                    (args, crate::http::response_headers(fields)?)
                }
                _ => (rest, http::HeaderMap::new()),
            };
            let socket = lookup(*id)?;
            if let Socket::Exchange(exchange) = socket.as_ref() {
                let mut stream = exchange.lock().unwrap();
                return match (name, rest) {
                    ("http2-next", []) => stream.request(),
                    ("http2-reply", [Int(status), Text(mode)]) if mode == "stream" => {
                        stream.begin(*status, headers)
                    }
                    ("http2-reply", [Int(status), Arg::Parts(parts)]) => {
                        stream.reply(*status, parts, headers)
                    }
                    _ => Err("invalid stream arguments".into()),
                };
            }
            let Socket::Tls(state, ..) = socket.as_ref() else {
                return Err("expected TLS stream".into());
            };
            let mut state = state.lock().unwrap();
            let (State::Http2(session) | State::Http3(session)) = &mut *state else {
                return Err("expected HTTP/2 session".into());
            };
            match (name, rest) {
                ("http2-next", []) => session.next(false),
                ("http2-next", [Text(mode)]) if mode == "stream" => session.next(true),
                ("http2-reply", [Int(status), Arg::Parts(parts)]) => {
                    session.reply(*status, parts, headers)
                }
                _ => Err("invalid HTTP/2 arguments".into()),
            }
        }
        ("http-read-line", [Int(id), Text(mode)]) if mode == "request" => {
            let socket = lookup(*id)?;
            socket.read(|reader| {
                Ok(socket
                    .peer()?
                    .request_line(|| crate::http::line(reader))?
                    .map_or(Output::Eof, Output::Text))
            })
        }
        ("http-read-line", [Int(id)]) => lookup(*id)?
            .read(|reader| Ok(crate::http::line(reader)?.map_or(Output::Eof, Output::Text))),
        ("http-read-chunks", [Int(id)]) => lookup(*id)?.read(crate::http::chunks),
        ("http-stream-open", [Int(id)]) => {
            let socket = lookup(*id)?;
            if !matches!(&*socket, Socket::Stream { .. } | Socket::Tls(..)) {
                return Err("expected HTTP/1.1 stream".into());
            }
            insert(Socket::ChunkWriter(Mutex::new(Some(socket))))
        }
        ("http-stream-write", [Int(id), rest @ ..]) => {
            let data = match rest {
                [Text(text)] => Some(text.as_bytes()),
                [Arg::Bytes(bytes)] => Some(bytes.as_slice()),
                [] => None,
                _ => return Err("expected string or bytes".into()),
            };
            let socket = lookup(*id)?;
            if let Socket::Exchange(stream) = socket.as_ref() {
                return stream.lock().unwrap().write(data);
            }
            let Socket::ChunkWriter(writer) = &*socket else {
                return Err("expected response writer".into());
            };
            let mut writer = writer.lock().unwrap();
            match (writer.as_ref(), data) {
                (None, None) => Ok(Output::Success),
                (None, Some(_)) => Err("response finished".into()),
                (Some(_), Some([])) => Ok(Output::Success),
                (Some(client), Some(bytes)) => {
                    client.write(|out| crate::http::write_chunk(out, bytes))
                }
                (Some(client), None) => {
                    client.write(|out| crate::http::write_chunk(out, &[]))?;
                    *writer = None;
                    Ok(Output::Success)
                }
            }
        }
        ("http-write-chunk", [Int(id), data]) => {
            let bytes = match data {
                Text(text) => text.as_bytes(),
                Arg::Bytes(bytes) => bytes.as_slice(),
                _ => return Err("expected string or bytes".into()),
            };
            lookup(*id)?.write(|out| crate::http::write_chunk(out, bytes))
        }
        ("tcp-read-bytes", [Int(id), Int(n)]) => {
            if !(0..=65536).contains(n) {
                return Err("length must be between 0 and 65536".into());
            }
            lookup(*id)?.read(|reader| {
                let mut data = vec![0; *n as usize];
                reader.read_exact(&mut data).map_err(io_error)?;
                Ok(Output::Bytes(data))
            })
        }
        ("tcp-write-bytes", [Int(id), Arg::Bytes(data)]) => {
            lookup(*id)?.write(|writer| writer.write_all(data))
        }
        ("tcp-read-line", [Int(id)]) => lookup(*id)?.read(read_line),
        ("tcp-write" | "tcp-write-line", [Int(id), Text(text)]) => lookup(*id)?.write(|stream| {
            stream.write_all(text.as_bytes())?;
            if name == "tcp-write-line" {
                stream.write_all(b"\r\n")?;
            }
            Ok(())
        }),
        ("tcp-close", [Int(id)]) => {
            let socket = {
                let mut table = TABLE.lock().unwrap();
                if matches!(
                    table.sockets.get(id).map(Arc::as_ref),
                    Some(Socket::Service(..) | Socket::Cancellation(_))
                ) {
                    return Err("cannot close HTTP service as socket".into());
                }
                table.sockets.remove(id)
            };
            let socket = socket.ok_or("invalid TCP handle")?;
            if let Socket::Quic(listener, _) = socket.as_ref() {
                listener.stop();
            }
            Ok(Output::Success)
        }
        _ => Err("invalid arguments".into()),
    }
}

unsafe fn argument(ptr: *mut DlispValue) -> Arg {
    unsafe {
        match ptr.as_ref() {
            Some(v) if v.type_ == ValueType::Int => Arg::Int(v.payload.int_val),
            Some(v) if v.type_ == ValueType::String && !v.payload.str_val.is_null() => Arg::Text(
                CStr::from_ptr(v.payload.str_val)
                    .to_string_lossy()
                    .into_owned(),
            ),
            Some(v) if v.type_ == ValueType::Vector => crate::lists::vector_to_vec(ptr)
                .into_iter()
                .map(|elem| {
                    let v = elem.as_ref()?;
                    if v.type_ != ValueType::Int {
                        return None;
                    }
                    u8::try_from(v.payload.int_val).ok()
                })
                .collect::<Option<Vec<_>>>()
                .map_or(Arg::Other, Arg::Bytes),
            _ => Arg::Other,
        }
    }
}

fn byte_vector(bytes: Vec<u8>) -> *mut DlispValue {
    unsafe {
        let result = crate::dlisp_make_vector(bytes.len());
        for byte in bytes {
            crate::dlisp_vector_push(result, dlisp_make_int(byte.into()));
        }
        result
    }
}

unsafe fn compiled(name: &str, args: *mut DlispValue) -> *mut DlispValue {
    let args = unsafe { list_to_vec(args) }.unwrap_or_default();
    let args: Vec<_> = args
        .into_iter()
        .enumerate()
        .map(|(i, ptr)| unsafe {
            if matches!((name, i), ("http-format-headers", 0) | ("http2-reply", 3))
                && ptr.as_ref().is_some_and(|v| v.type_ == ValueType::Map)
            {
                let text = |value: *mut DlispValue| {
                    let v = value.as_ref()?;
                    if v.type_ != ValueType::String || v.payload.str_val.is_null() {
                        return None;
                    }
                    Some(CStr::from_ptr(v.payload.str_val).to_str().ok()?.to_owned())
                };
                crate::maps::map_entries((*ptr).payload.map_val)
                    .map(|(key, value)| Some((text(key)?, text(value)?)))
                    .collect::<Option<Vec<_>>>()
                    .map_or(Arg::Other, Arg::Headers)
            } else if name == "http2-reply"
                && i == 2
                && ptr.as_ref().is_some_and(|v| v.type_ == ValueType::Vector)
            {
                Arg::Parts(
                    crate::lists::vector_to_vec(ptr)
                        .into_iter()
                        .map(|part| argument(part))
                        .collect(),
                )
            } else {
                argument(ptr)
            }
        })
        .collect();
    match call(name, &args) {
        Ok(Output::Int(n)) => dlisp_make_int(n),
        Ok(Output::Text(text)) => gc_string(&text),
        Ok(Output::Bytes(data)) => byte_vector(data),
        Ok(Output::Part(kind, bytes, boundary)) => unsafe {
            let result = crate::dlisp_make_vector(3);
            crate::dlisp_vector_push(result, gc_string(kind));
            crate::dlisp_vector_push(result, byte_vector(bytes));
            crate::dlisp_vector_push(result, gc_string(boundary));
            result
        },
        Ok(Output::Request(req)) => unsafe {
            let result = crate::dlisp_make_vector(4);
            crate::dlisp_vector_push(result, gc_string(&req.method));
            crate::dlisp_vector_push(result, gc_string(&req.target));
            let headers = crate::dlisp_make_map();
            for (key, value) in req.headers {
                crate::maps::insert(
                    (*headers).payload.map_val,
                    gc_string(&key),
                    gc_string(&value),
                );
            }
            crate::dlisp_vector_push(result, headers);
            crate::dlisp_vector_push(
                result,
                if req.streaming {
                    dlisp_make_nil()
                } else {
                    byte_vector(req.body)
                },
            );
            result
        },
        Ok(Output::Success) => dlisp_make_bool(true),
        Ok(Output::Eof) => dlisp_make_nil(),
        Err(error) => raise_message(&error),
    }
}

/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_tcp_listen(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("tcp-listen", args) }
}

/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_tcp_connect(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("tcp-connect", args) }
}

/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_tcp_local_addr(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("tcp-local-addr", args) }
}

/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_tcp_accept(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("tcp-accept", args) }
}

/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_tcp_read_line(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("tcp-read-line", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_negotiate(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-negotiate", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_body_open(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-body-open", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_body_next(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-body-next", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_websocket_open(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("websocket-open", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_websocket_read(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("websocket-read", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_websocket_write(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("websocket-write", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_stream_write(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-stream-write", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_websocket_read_part(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("websocket-read-part", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_websocket_write_part(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("websocket-write-part", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_stream_open(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-stream-open", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http3_listen(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http3-listen", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_settings(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-settings", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_pool(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-pool", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_cancel(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-cancel", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_timeouts(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-timeouts", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_draining(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-draining", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_shutdown(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-shutdown", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_alt_svc(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-alt-svc", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_https_listen(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("https-listen", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http2_next(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http2-next", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http2_reply(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http2-reply", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_format_headers(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-format-headers", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_tls_listen(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("tls-listen", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_read_line(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-read-line", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_read_chunks(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-read-chunks", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_http_write_chunk(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("http-write-chunk", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_tcp_read_bytes(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("tcp-read-bytes", args) }
}
/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_tcp_write_bytes(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("tcp-write-bytes", args) }
}

/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_tcp_write(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("tcp-write", args) }
}

/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_tcp_write_line(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("tcp-write-line", args) }
}

/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_tcp_close(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("tcp-close", args) }
}

/// # Safety
/// `args` must be null or a valid runtime argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_byte_length(args: *mut DlispValue) -> *mut DlispValue {
    unsafe { compiled("string-byte-length", args) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_preserve_boundaries_and_reject_unrepresentable_input() {
        let mut input = &b"one\r\n\nlast"[..];
        for expected in ["one", "", "last"] {
            assert!(matches!(read_line(&mut input), Ok(Output::Text(s)) if s == expected));
        }
        assert!(matches!(read_line(&mut input), Ok(Output::Eof)));
        assert!(read_line(&mut &b"\xff"[..]).is_err());
        assert!(read_line(&mut &b"\0"[..]).is_err());
        assert!(read_line(&mut &[b'x'; 8192][..]).is_ok());
        assert!(read_line(&mut &[b'x'; 8193][..]).is_err());
    }
}

#[cfg(test)]
#[test]
fn cancellation_token_cannot_be_closed_as_socket() {
    let Output::Int(id) = insert(Socket::Service(Server::new(), -1)).unwrap() else {
        unreachable!()
    };
    assert!(call("tcp-close", &[Arg::Int(id)]).is_err());
    assert!(call("http-cancel", &[Arg::Int(id), Arg::Int(0)]).is_ok());
    call("http-pool", &[Arg::Int(id), Arg::Text("finish".into())]).unwrap();
}
