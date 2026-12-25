//! Incremental RFC 6455 messages. A single frame may be larger than memory
//! we want to retain. Decode its header separately and track the mask offset.
use super::{
    Transport,
    deflate::{Decoder, Encoder},
};
use crate::net::{Arg, Output};
use std::io::{self, Cursor, Read, Write};
use tungstenite::protocol::frame::{
    FrameHeader,
    coding::{CloseCode, Control, Data, OpCode},
};

const BLOCK: usize = 16384;
const LIMIT: u64 = 1 << 30;

#[derive(Default)]
struct MessageState {
    kind: Option<Data>,
    size: u64,
    // Text may split a Unicode scalar at a frame or read boundary.
    tail: Vec<u8>,
}

impl MessageState {
    fn advance(&mut self, kind: Data, data: &[u8], end: bool) -> Result<(), u16> {
        if self.kind.is_some_and(|k| k != kind) {
            return Err(1002);
        }
        self.kind = Some(kind);
        self.size += data.len() as u64;
        if self.size > LIMIT {
            return Err(1009);
        }
        if kind == Data::Text {
            self.tail.extend_from_slice(data);
            match std::str::from_utf8(&self.tail) {
                Ok(_) => self.tail.clear(),
                Err(e) if !end && e.error_len().is_none() => {
                    self.tail.drain(..e.valid_up_to());
                }
                Err(_) => return Err(1007),
            }
        }
        if end {
            self.kind = None;
            self.size = 0;
        }
        Ok(())
    }
}

struct Frame {
    left: u64,
    mask: [u8; 4],
    offset: usize,
    last: bool,
    kind: Data,
}

pub(crate) struct Parts {
    io: Transport,
    input: MessageState,
    output: MessageState,
    frame: Option<Frame>,
    closed: bool,
    compressed: bool,
    limit: u64,
    encoder: Option<Encoder>,
    decoder: Option<Decoder>,
}

impl Parts {
    pub(super) fn new(io: Transport, compressed: bool, parts: bool) -> Self {
        Self {
            io,
            input: MessageState::default(),
            output: MessageState::default(),
            frame: None,
            closed: false,
            compressed,
            limit: if parts { LIMIT } else { super::MAX as u64 },
            encoder: None,
            decoder: None,
        }
    }

    fn send(&mut self, opcode: OpCode, data: &[u8], end: bool) -> io::Result<()> {
        let header = FrameHeader {
            opcode,
            rsv1: self.compressed && matches!(opcode, OpCode::Data(Data::Text | Data::Binary)),
            is_final: end,
            ..Default::default()
        };
        let mut packet = Vec::with_capacity(data.len() + 10);
        header
            .format(data.len() as u64, &mut packet)
            .map_err(io::Error::other)?;
        packet.extend_from_slice(data);
        self.io.write_all(&packet)
    }

    fn fail(&mut self, code: u16) -> String {
        if !self.closed {
            self.closed = true;
            let _ = self.send(OpCode::Control(Control::Close), &code.to_be_bytes(), true);
        }
        format!("WebSocket protocol error {code}")
    }

    fn header(&mut self) -> Result<(FrameHeader, u64, [u8; 4]), String> {
        let mut buf = [0; 14];
        self.io
            .read_exact(&mut buf[..2])
            .map_err(|e| e.to_string())?;
        if buf[1] & 128 == 0 {
            return Err(self.fail(1002));
        }
        let size = match buf[1] & 127 {
            126 => 8,
            127 => 14,
            _ => 6,
        };
        self.io
            .read_exact(&mut buf[2..size])
            .map_err(|e| e.to_string())?;
        let (h, n) = FrameHeader::parse(&mut Cursor::new(&buf[..size]))
            .ok()
            .flatten()
            .ok_or_else(|| self.fail(1002))?;
        if (h.rsv1
            && (!self.compressed || !matches!(h.opcode, OpCode::Data(Data::Text | Data::Binary))))
            || h.rsv2
            || h.rsv3
            || n > i64::MAX as u64
            || h.len(n) != size
        {
            return Err(self.fail(1002));
        }
        let mask = h.mask.ok_or_else(|| self.fail(1002))?;
        Ok((h, n, mask))
    }

    fn control(&mut self, op: Control, n: u64, mask: [u8; 4], last: bool) -> Result<(), String> {
        if !last || n > 125 {
            return Err(self.fail(1002));
        }
        let mut bytes = [0; 125];
        let data = &mut bytes[..n as usize];
        self.io.read_exact(data).map_err(|e| e.to_string())?;
        for (i, b) in data.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
        match op {
            Control::Ping => self
                .send(OpCode::Control(Control::Pong), data, true)
                .map_err(|e| e.to_string()),
            Control::Pong => Ok(()),
            Control::Close => {
                if n == 1
                    || (n >= 2
                        && !CloseCode::from(u16::from_be_bytes([data[0], data[1]])).is_allowed())
                {
                    return Err(self.fail(1002));
                }
                if n > 2 && std::str::from_utf8(&data[2..]).is_err() {
                    return Err(self.fail(1007));
                }
                self.closed = true;
                self.send(OpCode::Control(Control::Close), data, true)
                    .map_err(|e| e.to_string())
            }
            _ => Err(self.fail(1002)),
        }
    }

    pub(crate) fn read(&mut self) -> Result<Output, String> {
        loop {
            if self.closed {
                return Ok(Output::Eof);
            }
            let kind = if self.decoder.as_ref().is_some_and(Decoder::pending) {
                self.input.kind.ok_or("missing compressed message")?
            } else {
                let Some((kind, bytes, end)) = self.wire_part()? else {
                    return Ok(Output::Eof);
                };
                if let Some(decoder) = self.decoder.as_mut() {
                    decoder.feed(bytes, end);
                } else {
                    return self.part(kind, bytes, end);
                }
                kind
            };
            let (bytes, end) = self
                .decoder
                .as_mut()
                .unwrap()
                .next()
                .map_err(|code| self.fail(code))?;
            if end {
                self.decoder = None;
            }
            let skip = bytes.is_empty() && !end;
            let part = self.part(kind, bytes, end)?;
            if !skip {
                return Ok(part);
            }
        }
    }

    fn wire_part(&mut self) -> Result<Option<(Data, Vec<u8>, bool)>, String> {
        if self.closed {
            return Ok(None);
        }
        while self.frame.is_none() {
            let (header, n, mask) = self.header()?;
            let kind = match header.opcode {
                OpCode::Control(op) => {
                    self.control(op, n, mask, header.is_final)?;
                    if self.closed {
                        return Ok(None);
                    }
                    continue;
                }
                OpCode::Data(Data::Continue) => self.input.kind.ok_or_else(|| self.fail(1002))?,
                OpCode::Data(k @ (Data::Text | Data::Binary)) if self.input.kind.is_none() => k,
                _ => return Err(self.fail(1002)),
            };
            if header.rsv1 {
                self.decoder = Some(Decoder::new());
            }
            if self.decoder.is_none() && n > self.limit - self.input.size {
                return Err(self.fail(1009));
            }
            self.frame = Some(Frame {
                kind,
                left: n,
                last: header.is_final,
                mask,
                offset: 0,
            });
        }
        let frame = self.frame.as_mut().expect("header read");
        let mut bytes = vec![0; frame.left.min(BLOCK as u64) as usize];
        if !bytes.is_empty() {
            let got = self.io.read(&mut bytes).map_err(|e| e.to_string())?;
            if got == 0 {
                return Err("truncated WebSocket frame".into());
            }
            bytes.truncate(got);
            for (i, b) in bytes.iter_mut().enumerate() {
                *b ^= frame.mask[(frame.offset + i) % 4];
            }
            frame.offset = (frame.offset + got) % 4;
            frame.left -= got as u64;
        }
        let kind = frame.kind;
        let end = frame.last && frame.left == 0;
        if frame.left == 0 {
            self.frame = None;
        }
        Ok(Some((kind, bytes, end)))
    }

    fn part(&mut self, kind: Data, bytes: Vec<u8>, end: bool) -> Result<Output, String> {
        if bytes.len() as u64 > self.limit - self.input.size {
            return Err(self.fail(1009));
        }
        self.input
            .advance(kind, &bytes, end)
            .map_err(|code| self.fail(code))?;
        Ok(Output::Part(
            if kind == Data::Text { "text" } else { "binary" },
            bytes,
            if end { "final" } else { "more" },
        ))
    }

    pub(crate) fn message(&mut self) -> Result<Output, String> {
        let mut all = Vec::new();
        loop {
            let Output::Part(kind, data, boundary) = self.read()? else {
                return Ok(Output::Eof);
            };
            all.extend(data);
            if boundary == "final" {
                return if kind == "binary" {
                    Ok(Output::Bytes(all))
                } else if all.contains(&0) {
                    Err("NUL in WebSocket text".into())
                } else {
                    String::from_utf8(all)
                        .map(Output::Text)
                        .map_err(|e| e.to_string())
                };
            }
        }
    }

    pub(crate) fn send_message(&mut self, arg: &Arg) -> Result<Output, String> {
        let (kind, data) = match arg {
            Arg::Text(text) => ("text", text.as_bytes()),
            Arg::Bytes(data) => ("binary", data.as_slice()),
            _ => return Err("expected string or bytes".into()),
        };
        if data.len() > super::MAX {
            return Err("message exceeds 1 MiB".into());
        }
        if data.is_empty() {
            return self.write(kind, data, "final");
        }
        let mut pieces = data.chunks(BLOCK).peekable();
        while let Some(piece) = pieces.next() {
            self.write(
                kind,
                piece,
                if pieces.peek().is_none() {
                    "final"
                } else {
                    "more"
                },
            )?;
        }
        Ok(Output::Success)
    }

    pub(crate) fn write(
        &mut self,
        kind: &str,
        data: &[u8],
        boundary: &str,
    ) -> Result<Output, String> {
        if self.closed || data.len() > BLOCK {
            return Err("closed WebSocket or part exceeds 16 KiB".into());
        }
        let kind = match kind {
            "binary" => Data::Binary,
            "text" => Data::Text,
            _ => return Err("expected text or binary".into()),
        };
        let end = match boundary {
            "final" => true,
            "more" => false,
            _ => return Err("expected more or final".into()),
        };
        let op = if self.output.kind.is_some() {
            Data::Continue
        } else {
            kind
        };
        self.output
            .advance(kind, data, end)
            .map_err(|code| self.fail(code))?;
        let encoded;
        let data = if self.compressed {
            encoded = self
                .encoder
                .get_or_insert_with(Encoder::new)
                .encode(data, end)?;
            if end {
                self.encoder = None;
            }
            encoded.as_slice()
        } else {
            data
        };
        self.send(OpCode::Data(op), data, end)
            .map_err(|e| e.to_string())?;
        Ok(Output::Success)
    }
}

impl Drop for Parts {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.send(OpCode::Control(Control::Close), &[], true);
        }
    }
}
