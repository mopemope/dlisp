//! Use the HTTP reader for the entire upgrade: it may already contain a
//! frame. This also preserves bytes buffered by rustls on WSS connections.
use crate::net::{Arg, Output, Socket};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::{self, Read, Write};
use std::sync::Arc;
use tungstenite::{
    Message, WebSocket,
    protocol::{Role, WebSocketConfig},
};

mod deflate;
mod parts;
pub(crate) use parts::Parts;

const MAX: usize = 1 << 20;
enum Transport {
    Http1(Arc<Socket>),
    Http2(crate::http2::Tunnel),
}

impl Read for Transport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let socket = match self {
            Self::Http1(socket) => socket,
            Self::Http2(tunnel) => return tunnel.read(buf),
        };
        match socket.as_ref() {
            Socket::Stream { reader, .. } => reader.lock().unwrap().read(buf),
            Socket::Tls(state, ..) => state
                .lock()
                .unwrap()
                .raw()
                .map_err(io::Error::other)?
                .read(buf),
            _ => Err(io::Error::other("expected HTTP stream")),
        }
    }
}

impl Write for Transport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let socket = match self {
            Self::Http1(socket) => socket,
            Self::Http2(tunnel) => return tunnel.write(buf),
        };
        socket
            .write(|out| out.write_all(buf))
            .map_err(io::Error::other)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn negotiate(selected: &str, offered: &str, extensions: &str) -> Result<http::HeaderMap, String> {
    let mut headers = http::HeaderMap::new();
    let mut names = std::collections::HashSet::new();
    if !offered.is_empty() {
        for part in offered.split(',') {
            let name = part.trim_matches([' ', '\t']);
            if name.is_empty() || !name.bytes().all(crate::http::token) || !names.insert(name) {
                return Err("invalid WebSocket subprotocol list".into());
            }
        }
    }
    if !selected.is_empty() {
        if !names.contains(selected) {
            return Err("WebSocket subprotocol not offered".into());
        }
        headers.insert(
            "sec-websocket-protocol",
            http::HeaderValue::from_str(selected).map_err(|e| e.to_string())?,
        );
    }
    if let Some(response) = deflate::negotiate(extensions) {
        headers.insert(
            "sec-websocket-extensions",
            http::HeaderValue::from_static(response),
        );
    }
    Ok(headers)
}

pub(crate) struct Session(WebSocket<Transport>);
impl Session {
    pub(crate) fn open(
        socket: Arc<Socket>,
        key: &str,
        parts: bool,
        selected: &str,
        offered: &str,
        extensions: &str,
    ) -> Result<Socket, String> {
        let headers = negotiate(selected, offered, extensions)?;
        let compressed = headers.contains_key("sec-websocket-extensions");
        if let Socket::Exchange(exchange) = socket.as_ref() {
            let tunnel = exchange.lock().unwrap().tunnel(headers)?;
            return Ok(Self::session(Transport::Http2(tunnel), parts, compressed));
        }
        if key.len() != 24 || !STANDARD.decode(key).is_ok_and(|v| v.len() == 16) {
            return Err("invalid WebSocket key".into());
        }
        let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
        let advertisement = socket.advertisement();
        let mut transport = Transport::Http1(socket);
        let mut response = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n"
        );
        if let Some(value) = advertisement {
            response.push_str(&format!("Alt-Svc: {value}\r\n"));
        }
        for (key, value) in &headers {
            response.push_str(key.as_str());
            response.push_str(": ");
            response.push_str(value.to_str().map_err(|e| e.to_string())?);
            response.push_str("\r\n");
        }
        response.push_str("\r\n");
        transport
            .write_all(response.as_bytes())
            .map_err(|e| e.to_string())?;
        Ok(Self::session(transport, parts, compressed))
    }

    fn session(transport: Transport, parts: bool, compressed: bool) -> Socket {
        if parts || compressed {
            return Socket::WsParts(
                parts,
                std::sync::Mutex::new(Box::new(Parts::new(transport, compressed, parts))),
            );
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX))
            .max_frame_size(Some(MAX));
        Socket::Ws(std::sync::Mutex::new(Self(WebSocket::from_raw_socket(
            transport,
            Role::Server,
            Some(config),
        ))))
    }

    pub(crate) fn read(&mut self) -> Result<Output, String> {
        loop {
            match self.0.read().map_err(|e| e.to_string())? {
                Message::Text(text) if text.contains('\0') => {
                    return Err("NUL in WebSocket text".into());
                }
                Message::Text(text) => return Ok(Output::Text(text.to_string())),
                Message::Binary(data) => return Ok(Output::Bytes(data.to_vec())),
                Message::Close(_) => {
                    let _ = self.0.flush();
                    return Ok(Output::Eof);
                }
                Message::Ping(_) => self.0.flush().map_err(|e| e.to_string())?,
                _ => (),
            }
        }
    }

    pub(crate) fn write(&mut self, part: &Arg) -> Result<Output, String> {
        let message = match part {
            Arg::Text(text) if text.len() <= MAX => Message::text(text.clone()),
            Arg::Bytes(data) if data.len() <= MAX => Message::binary(data.clone()),
            _ => return Err("expected WebSocket string or bytes up to 1 MiB".into()),
        };
        self.0.send(message).map_err(|e| e.to_string())?;
        Ok(Output::Success)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.0.can_write() {
            let _ = self.0.close(None);
        }
    }
}
