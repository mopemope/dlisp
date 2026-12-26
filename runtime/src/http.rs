//! Wire framing shared by plaintext and TLS. HTTP policy lives in http.lisp.
use crate::net::Output;
use std::io::{BufRead, Read, Write};

pub(crate) fn line(reader: &mut dyn BufRead) -> Result<Option<String>, String> {
    let mut buf = Vec::new();
    match reader.take(8193).read_until(b'\n', &mut buf) {
        Ok(0) => return Ok(None),
        Ok(_) => (),
        Err(e)
            if buf.is_empty()
                && matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e.to_string()),
    }
    if buf.len() > 8192 || !buf.ends_with(b"\r\n") {
        return Err("expected CRLF within 8192 bytes".into());
    }
    buf.truncate(buf.len() - 2);
    if buf.iter().any(|b| b.is_ascii_control() && *b != b'\t') {
        return Err("invalid control character".into());
    }
    String::from_utf8(buf).map(Some).map_err(|e| e.to_string())
}

pub(crate) fn token(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

// Check all fields before committing any bytes, including the HTTP/1.1
// status line. HeaderMap handles case folding and HTTP/2+ normalization.
pub(crate) fn response_headers(fields: &[(String, String)]) -> Result<http::HeaderMap, String> {
    if fields.len() > 64 {
        return Err("too many response headers".into());
    }
    let mut headers = http::HeaderMap::new();
    let mut size = 0;
    for (key, value) in fields {
        let line = key.len() + value.len() + 4;
        size += line;
        if key.len() > 128 || line > 8192 || size > 32768 {
            return Err("response headers too large".into());
        }
        let name = http::HeaderName::from_bytes(key.as_bytes())
            .map_err(|_| "invalid response header name")?;
        if matches!(
            name.as_str(),
            "content-length"
                | "transfer-encoding"
                | "connection"
                | "keep-alive"
                | "proxy-connection"
                | "upgrade"
                | "te"
                | "trailer"
                | "host"
                | "alt-svc"
        ) {
            return Err("reserved response header".into());
        }
        if !value.is_ascii() || value.trim() != value {
            return Err("invalid response header value".into());
        }
        let value =
            http::HeaderValue::from_str(value).map_err(|_| "invalid response header value")?;
        if headers.insert(name, value).is_some() {
            return Err("duplicate response header".into());
        }
    }
    Ok(headers)
}

pub(crate) fn format_headers(
    fields: &[(String, String)],
    default_type: Option<&str>,
) -> Result<Output, String> {
    let headers = response_headers(fields)?;
    let mut fields = fields.iter().collect::<Vec<_>>();
    let default;
    if let Some(value) = default_type
        && !headers.contains_key("content-type")
    {
        default = ("Content-Type".to_owned(), value.to_owned());
        response_headers(std::slice::from_ref(&default))?;
        fields.push(&default);
    }
    fields.sort_unstable();
    let mut text = String::new();
    for (key, value) in fields {
        text.push_str(key);
        text.push_str(": ");
        text.push_str(value);
        text.push_str("\r\n");
    }
    Ok(Output::Text(text))
}

fn trailers(reader: &mut dyn BufRead) -> Result<(), String> {
    for i in 0..=64 {
        let text = line(reader)?.ok_or("missing trailer terminator")?;
        if text.is_empty() {
            return Ok(());
        }
        let (key, _) = text.split_once(':').ok_or("invalid trailer")?;
        if i == 64
            || key.is_empty()
            || !key.bytes().all(token)
            || matches!(
                key.to_ascii_lowercase().as_str(),
                "content-length" | "transfer-encoding" | "host" | "connection"
            )
        {
            return Err("invalid trailer".into());
        }
    }
    Err("too many trailers".into())
}

pub(crate) const MAX_STREAM: usize = 1 << 30;
const BLOCK: usize = 16384;

pub(crate) struct Body {
    chunked: bool,
    left: usize,
    budget: usize,
    overhead: usize,
    pub(crate) done: bool,
    pub(crate) failed: bool,
}

impl Body {
    pub(crate) fn new(length: Option<usize>, limit: usize) -> Self {
        Self {
            chunked: length.is_none(),
            left: length.unwrap_or(0),
            budget: limit,
            overhead: limit,
            done: length == Some(0),
            failed: false,
        }
    }

    pub(crate) fn next(&mut self, reader: &mut dyn BufRead) -> Result<Output, String> {
        if self.failed {
            return Err("body read failed".into());
        }
        if self.done {
            return Ok(Output::Eof);
        }
        self.failed = true;
        if self.left == 0 {
            let text = line(reader)?.ok_or("missing chunk size")?;
            self.overhead = self
                .overhead
                .checked_sub(text.len() + 2)
                .ok_or("body too large")?;
            let size = text.split_once(';').map_or(text.as_str(), |(size, _)| {
                size.trim_end_matches([' ', '\t'])
            });
            if size.is_empty() || !size.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("invalid chunk size".into());
            }
            self.left = usize::from_str_radix(size, 16).map_err(|_| "body too large")?;
            if self.left > self.budget {
                return Err("body too large".into());
            }
            if self.left == 0 {
                trailers(reader)?;
                self.done = true;
                self.failed = false;
                return Ok(Output::Eof);
            }
        }
        let mut data = vec![0; self.left.min(BLOCK)];
        // Signals can interrupt a socket while a request is draining. Retry
        // only this read, since a chunk header may already be consumed.
        let n = loop {
            match reader.read(&mut data) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    crate::http_cancel::check()?
                }
                Err(e) => return Err(e.to_string()),
                Ok(n) => break n,
            }
        };
        if n == 0 {
            return Err("incomplete body".into());
        }
        data.truncate(n);
        self.left -= n;
        self.budget -= n;
        if self.left == 0 {
            if self.chunked {
                let mut end = [0; 2];
                reader.read_exact(&mut end).map_err(|e| e.to_string())?;
                if end != *b"\r\n" {
                    return Err("missing chunk CRLF".into());
                }
            } else {
                self.done = true;
            }
        }
        self.failed = false;
        Ok(Output::Bytes(data))
    }
}

pub(crate) fn chunks(reader: &mut dyn BufRead) -> Result<Output, String> {
    let mut body = Body::new(None, 65536);
    let mut bytes = Vec::new();
    loop {
        match body.next(reader) {
            Ok(Output::Bytes(data)) => bytes.extend(data),
            Ok(_) => return Ok(Output::Bytes(bytes)),
            Err(msg) if msg == "body too large" => return Ok(Output::Eof),
            Err(msg) => return Err(msg),
        }
    }
}

pub(crate) fn write_chunk(writer: &mut dyn Write, data: &[u8]) -> std::io::Result<()> {
    write!(writer, "{:x}\r\n", data.len())?;
    writer.write_all(data)?;
    writer.write_all(b"\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_header_limits_apply_before_default_content_type() {
        let mut fields = (0..64)
            .map(|i| (format!("X-{i}"), "ok".to_owned()))
            .collect::<Vec<_>>();
        assert!(format_headers(&fields, Some("text/plain")).is_ok());
        fields.push(("X-extra".into(), "too many".into()));
        assert!(response_headers(&fields).is_err());
        let mut lines = (0..4)
            .map(|i| (format!("X-{i}"), "x".repeat(8185)))
            .collect::<Vec<_>>();
        assert!(format_headers(&lines, Some("text/plain")).is_ok());
        lines.push(("Y".into(), "too large".into()));
        assert!(response_headers(&lines).is_err());
        assert!(response_headers(&[("X-1".into(), "x".repeat(8186))]).is_err());
        assert!(response_headers(&[("x".repeat(129), "value".into())]).is_err());
        assert!(format_headers(&[], Some("text/plain\r\nX: invalid")).is_err());
    }

    #[test]
    fn response_headers_reject_control_fields_and_invalid_values() {
        for key in [
            "",
            "bad name",
            ":status",
            "Connection",
            "content-LENGTH",
            "transfer-encoding",
            "Keep-Alive",
            "Proxy-Connection",
            "Upgrade",
            "TE",
            "Trailer",
            "Host",
            "Alt-Svc",
        ] {
            assert!(
                response_headers(&[(key.into(), "v".into())]).is_err(),
                "{key}"
            );
        }
        for value in [" bad", "bad\t", "x\ry", "x\ny", "x\0y", "x\x7fy", "猫"] {
            assert!(
                response_headers(&[("X-Name".into(), value.into())]).is_err(),
                "{value:?}"
            );
        }
    }
    #[test]
    fn interrupted_body_read_resumes_after_the_chunk_header() {
        struct InterruptOnce(bool);
        impl Read for InterruptOnce {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                if !self.0 {
                    self.0 = true;
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                Ok(0)
            }
        }
        let mut input = std::io::BufReader::new(
            b"3\r\n"
                .as_slice()
                .chain(InterruptOnce(false))
                .chain(b"abc\r\n".as_slice()),
        );
        let mut body = Body::new(None, 10);
        assert!(matches!(body.next(&mut input), Ok(Output::Bytes(v)) if v==b"abc"));
    }

    #[test]
    fn consumes_exactly_one_message() {
        let mut src = &b"A;ext=x\r\n0123456789\r\n1\r\n\xff\r\n0\r\nX-Check: ok\r\n\r\nGET"[..];
        assert!(matches!(chunks(&mut src), Ok(Output::Bytes(v)) if v==b"0123456789\xff"));
        assert_eq!(src, b"GET");
        for bad in [
            "+1\r\n",
            "0\n\n",
            "0\r\n",
            "1\r\naXX",
            "2\r\na",
            "0\r\nContent-Length: 1\r\n\r\n",
        ] {
            assert!(chunks(&mut bad.as_bytes()).is_err(), "{bad:?}");
        }
        assert!(matches!(
            chunks(&mut &b"ffffffffffffffffffff\r\n"[..]),
            Ok(Output::Eof)
        ));
    }
}
