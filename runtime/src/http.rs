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

fn token(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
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

pub(crate) fn chunks(reader: &mut dyn BufRead) -> Result<Output, String> {
    const MAX: usize = 65536;
    let mut body = Vec::new();
    let mut overhead = 0;
    loop {
        let text = line(reader)?.ok_or("missing chunk size")?;
        overhead += text.len() + 2;
        // Ignore extension metadata while bounding framing work independently.
        let size = text.split_once(';').map_or(text.as_str(), |(size, _)| {
            size.trim_end_matches([' ', '\t'])
        });
        if size.is_empty() || !size.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid chunk size".into());
        }
        let n = usize::from_str_radix(size, 16).unwrap_or(usize::MAX);
        if n > MAX - body.len() || overhead > MAX {
            return Ok(Output::Eof); // nil denotes a size limit, never partial data
        }
        if n == 0 {
            trailers(reader)?;
            return Ok(Output::Bytes(body));
        }
        let offset = body.len();
        body.resize(offset + n, 0);
        reader
            .read_exact(&mut body[offset..])
            .map_err(|e| e.to_string())?;
        let mut end = [0; 2];
        reader.read_exact(&mut end).map_err(|e| e.to_string())?;
        if end != *b"\r\n" {
            return Err("missing chunk CRLF".into());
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
