//! RFC 7692, fixed 15-bit window, no history shared between messages.
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

const RESPONSE: &str = "permessage-deflate; server_no_context_takeover; client_no_context_takeover";

pub(super) fn negotiate(extensions: &str) -> Option<&'static str> {
    // Do not split quoted extension values on embedded commas.
    if extensions.contains('"') {
        return None;
    }
    extensions.split(',').find_map(|item| {
        let mut params = item.split(';').map(str::trim);
        if params.next() != Some("permessage-deflate") {
            return None;
        }
        let mut seen = std::collections::HashSet::new();
        let accepted = params.all(|param| {
            let (name, value) = param
                .split_once('=')
                .map_or((param, None), |(k, v)| (k.trim(), Some(v.trim())));
            seen.insert(name)
                && match name {
                    "server_no_context_takeover" | "client_no_context_takeover" => value.is_none(),
                    "server_max_window_bits" => value == Some("15"),
                    "client_max_window_bits" => {
                        value.is_none()
                            || matches!(
                                value,
                                Some("8" | "9" | "10" | "11" | "12" | "13" | "14" | "15")
                            )
                    }
                    _ => false,
                }
        });
        accepted.then(|| if seen.contains("server_max_window_bits") {
            "permessage-deflate; server_no_context_takeover; client_no_context_takeover; server_max_window_bits=15"
        } else {
            RESPONSE
        })
    })
}

pub(super) struct Encoder(Compress);
impl Encoder {
    pub fn new() -> Self {
        Self(Compress::new(Compression::fast(), false))
    }

    pub fn encode(&mut self, data: &[u8], end: bool) -> Result<Vec<u8>, String> {
        // Each input piece is at most 16 KiB. Sync flush ensures immediate
        // delivery even if the producer waits for the peer before continuing.
        let mut out = Vec::with_capacity(data.len() + 256);
        let before = self.0.total_in();
        self.0
            .compress_vec(data, &mut out, FlushCompress::Sync)
            .map_err(|e| e.to_string())?;
        if self.0.total_in() - before != data.len() as u64 {
            return Err("deflate input incomplete".into());
        }
        if out.is_empty() && data.is_empty() {
            // A repeated flush can produce no bytes at a block boundary.
            if end {
                out.push(0);
            }
        } else if end {
            if !out.ends_with(&[0, 0, 255, 255]) {
                return Err("deflate flush incomplete".into());
            }
            out.truncate(out.len() - 4);
        }
        Ok(out)
    }
}

pub(super) struct Decoder {
    inflater: Decompress,
    data: Vec<u8>,
    pos: usize,
    last: bool,
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            inflater: Decompress::new(false),
            data: Vec::new(),
            pos: 0,
            last: false,
        }
    }
    pub fn pending(&self) -> bool {
        self.pos < self.data.len() || self.last
    }
    pub fn feed(&mut self, mut data: Vec<u8>, end: bool) {
        if end {
            // Restore the stripped sync marker. An empty final block lets
            // the decoder verify that the compressed input ended cleanly.
            data.extend_from_slice(&[0, 0, 255, 255, 1, 0, 0, 255, 255]);
        }
        self.data = data;
        self.pos = 0;
        self.last = end;
    }
    pub fn next(&mut self) -> Result<(Vec<u8>, bool), u16> {
        let mut out = Vec::with_capacity(16384);
        while self.pending() && out.len() < 16384 {
            let before = self.inflater.total_in();
            let old = out.len();
            let status = self
                .inflater
                .decompress_vec(&self.data[self.pos..], &mut out, FlushDecompress::None)
                .map_err(|_| 1002u16)?;
            let consumed = (self.inflater.total_in() - before) as usize;
            if consumed == 0 && old == out.len() {
                return Err(1002);
            }
            self.pos += consumed;
            if status == Status::StreamEnd {
                if self.last && self.pos == self.data.len() {
                    return Ok((out, true));
                }
                // RFC 7692 section 7.2.3.4 permits BFINAL before the
                // trailing empty block, even across fragment boundaries.
                if self.last && self.pos > self.data.len() - 9 {
                    return Err(1002);
                }
                self.inflater.reset(false);
            }
        }
        Ok((out, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn final_block_before_sync_marker() {
        let mut d = Decoder::new();
        d.feed(vec![0xf3, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00, 0x00], true);
        assert_eq!(d.next().unwrap(), (b"Hello".to_vec(), true));
    }
    #[test]
    fn expands_across_read_boundaries() {
        let source = b"xyz".repeat(20000);
        let mut c = Compress::new(Compression::default(), false);
        let mut wire = Vec::with_capacity(source.len());
        c.compress_vec(&source, &mut wire, FlushCompress::Sync)
            .unwrap();
        wire.truncate(wire.len() - 4);
        let mut d = Decoder::new();
        d.feed(wire, true);
        let mut result = Vec::new();
        loop {
            let (bytes, end) = d.next().unwrap();
            result.extend(bytes);
            if end {
                break;
            }
        }
        assert_eq!(result, source);
    }
}
