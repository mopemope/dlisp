//! One record is handed to Lisp at a time. The I/O worker owns only Rust
//! data, never a GC pointer or callback, and cannot publish the destination.
use crate::http_cancel::{self, CANCELLED};
use crate::io::{BLOCK, FileReader, atomic};
use serde_json::Value;
use std::io::{BufRead, BufReader};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Reduce,
    Map,
    Filter,
    Generate,
}

pub struct Plan {
    input: Option<String>,
    count: i64,
    destination: Option<String>,
}

impl Operation {
    pub fn name(self) -> &'static str {
        match self {
            Self::Reduce => "reduce-json-lines",
            Self::Map => "map-json-lines",
            Self::Filter => "filter-json-lines",
            Self::Generate => "generate-json-lines",
        }
    }

    // For reduce the second argument is the accumulator and stays with Lisp.
    pub fn plan(
        self,
        source: Option<&str>,
        count: Option<i64>,
        path: Option<&str>,
    ) -> Result<Plan, String> {
        let path = path.ok_or_else(|| format!("{} requires a string path", self.name()))?;
        let mut plan = Plan {
            input: None,
            count: 0,
            destination: None,
        };
        if self == Self::Reduce {
            plan.input = Some(path.to_owned());
        } else {
            plan.destination = Some(path.to_owned());
            if self == Self::Generate {
                plan.count = count
                    .filter(|n| *n >= 0)
                    .ok_or("generate-json-lines requires a non-negative integer count")?;
            } else {
                plan.input = Some(
                    source
                        .ok_or_else(|| format!("{} requires a string input path", self.name()))?
                        .to_owned(),
                );
            }
        }
        Ok(plan)
    }
}

pub struct Stream {
    reader: Option<BufReader<FileReader>>,
    remaining: i64,
    line: i64,
    bytes: Vec<u8>,
    writer: Option<atomic::Writer>,
    buffer: Vec<u8>,
    written: i64,
}

pub struct Finished {
    prepared: Option<atomic::Prepared>,
    written: i64,
}

pub enum Step {
    Row(Box<Stream>, Value),
    Done(Finished),
}

impl Finished {
    pub fn commit(self) -> Result<i64, String> {
        if let Some(file) = self.prepared {
            file.commit()?;
        }
        Ok(self.written)
    }
}

impl Plan {
    pub fn start(self) -> Result<Step, String> {
        crate::native::run(move || self.open())
    }

    fn open(self) -> Result<Step, String> {
        http_cancel::check()?;
        let reader = self
            .input
            .map(|path| {
                FileReader::open(&path)
                    .map(|file| BufReader::with_capacity(BLOCK, file))
                    .map_err(|e| format!("read-file error: {e}"))
            })
            .transpose()?;
        let writer = self.destination.map(atomic::Writer::open).transpose()?;
        Box::new(Stream {
            reader,
            remaining: self.count,
            line: 0,
            bytes: Vec::new(),
            writer,
            buffer: Vec::new(),
            written: 0,
        })
        .step(None)
    }
}

fn line_error(name: &str, line: i64, error: String) -> String {
    if error == CANCELLED {
        error
    } else {
        format!("{name} line {line}: {error}")
    }
}

impl Stream {
    pub fn encode_error(&self, error: String) -> String {
        line_error("json-lines-stringify", self.line, error)
    }

    fn read(&mut self) -> Result<Option<Value>, String> {
        let Some(reader) = &mut self.reader else {
            if self.remaining == 0 {
                return Ok(None);
            }
            self.remaining -= 1;
            let index = self.line;
            self.line += 1;
            return Ok(Some(Value::from(index)));
        };
        self.bytes.clear();
        let size = reader.read_until(b'\n', &mut self.bytes).map_err(|e| {
            if e.to_string() == CANCELLED {
                CANCELLED.to_owned()
            } else {
                format!("read-file error at line {}: {e}", self.line + 1)
            }
        })?;
        if size == 0 {
            return Ok(None);
        }
        self.line += 1;
        std::str::from_utf8(&self.bytes)
            .map_err(|_| "invalid UTF-8".to_string())
            .and_then(super::parse)
            .map(Some)
            .map_err(|e| line_error("json-lines-parse", self.line, e))
    }

    // None skips a record. Some(Null) writes a real JSON null.
    pub fn advance(self: Box<Self>, output: Option<Value>) -> Result<Step, String> {
        crate::native::run(move || self.step(output))
    }

    fn step(mut self: Box<Self>, output: Option<Value>) -> Result<Step, String> {
        http_cancel::check()?;
        if let Some(value) = output {
            let text = super::stringify(&value).map_err(|e| self.encode_error(e))?;
            self.buffer.extend_from_slice(text.as_bytes());
            self.buffer.push(b'\n');
            self.written += 1;
            if self.buffer.len() >= BLOCK {
                self.flush()?;
            }
        }
        if let Some(row) = self.read()? {
            return Ok(Step::Row(self, row));
        }
        self.flush()?;
        let prepared = self.writer.map(atomic::Writer::finish).transpose()?;
        Ok(Step::Done(Finished {
            prepared,
            written: self.written,
        }))
    }

    fn flush(&mut self) -> Result<(), String> {
        if let Some(writer) = &mut self.writer {
            writer.append(&self.buffer)?;
            self.buffer.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_cancel::{Request, Source};
    use crate::http_server::Server;
    use std::fs;
    use tokio::sync::watch;

    #[test]
    fn cancellation_after_a_buffer_flush_preserves_the_destination() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows.jsonl");
        fs::write(&path, "0\n").unwrap();
        let plan = Operation::Generate
            .plan(None, Some(2), path.to_str())
            .unwrap();
        let (guard, stream) = watch::channel(Server::new());
        http_cancel::enter(-18, -18, Request::new(Source::Stream(stream)));
        let Step::Row(writer, _) = plan.start().unwrap() else {
            panic!("no first record")
        };
        let Step::Row(writer, _) = writer
            .advance(Some(Value::String("x".repeat(BLOCK))))
            .unwrap()
        else {
            panic!("no second record")
        };
        assert!(writer.buffer.is_empty());
        drop(guard);
        let result = writer.advance(Some(Value::Null));
        http_cancel::leave(-18);
        assert!(matches!(result, Err(e) if e == CANCELLED));
        assert_eq!(fs::read(&path).unwrap(), b"0\n");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
