//! Incremental RFC 6455 messages. A single frame may be larger than memory
//! we want to retain. Decode its header separately and track the mask offset.
use super::Transport;
use crate::net::Output;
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
}

impl Parts {
    pub(super) fn new(io: Transport) -> Self {
        Self {
            io,
            input: MessageState::default(),
            output: MessageState::default(),
            frame: None,
            closed: false,
        }
    }

    fn send(&mut self, opcode: OpCode, data: &[u8], end: bool) -> io::Result<()> {
        let header = FrameHeader {
            opcode,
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
        if h.rsv1 || h.rsv2 || h.rsv3 || n > i64::MAX as u64 || h.len(n) != size {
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
        if self.closed {
            return Ok(Output::Eof);
        }
        while self.frame.is_none() {
            let (header, n, mask) = self.header()?;
            let kind = match header.opcode {
                OpCode::Control(op) => {
                    self.control(op, n, mask, header.is_final)?;
                    if self.closed {
                        return Ok(Output::Eof);
                    }
                    continue;
                }
                OpCode::Data(Data::Continue) => self.input.kind.ok_or_else(|| self.fail(1002))?,
                OpCode::Data(k @ (Data::Text | Data::Binary)) if self.input.kind.is_none() => k,
                _ => return Err(self.fail(1002)),
            };
            if n > LIMIT - self.input.size {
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
        self.input
            .advance(kind, &bytes, end)
            .map_err(|code| self.fail(code))?;
        Ok(Output::Part(
            if kind == Data::Text { "text" } else { "binary" },
            bytes,
            if end { "final" } else { "more" },
        ))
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
