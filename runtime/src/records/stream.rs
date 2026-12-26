//! One record is handed to Lisp at a time. The I/O worker owns only Rust
//! data, never a GC pointer or callback, and cannot publish the destination.
use super::delimited;

use crate::http_cancel::{self, CANCELLED};
use crate::io::{BLOCK, FileReader, atomic};
use serde_json::Value;
use std::io::{BufRead, BufReader};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    JsonLines,
    Csv,
    Tsv,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Reduce,
    Map,
    Filter,
    Generate,
}

pub struct Plan {
    format: Format,
    input: Option<String>,
    count: i64,
    destination: Option<String>,
}

impl Operation {
    pub fn name(self) -> &'static str {
        self.name_for(Format::JsonLines)
    }

    pub fn name_for(self, format: Format) -> &'static str {
        match (self, format) {
            (Self::Reduce, Format::JsonLines) => "reduce-json-lines",
            (Self::Map, Format::JsonLines) => "map-json-lines",
            (Self::Filter, Format::JsonLines) => "filter-json-lines",
            (Self::Generate, Format::JsonLines) => "generate-json-lines",
            (Self::Reduce, Format::Csv) => "reduce-csv",
            (Self::Map, Format::Csv) => "map-csv",
            (Self::Filter, Format::Csv) => "filter-csv",
            (Self::Generate, Format::Csv) => "generate-csv",
            (Self::Reduce, Format::Tsv) => "reduce-tsv",
            (Self::Map, Format::Tsv) => "map-tsv",
            (Self::Filter, Format::Tsv) => "filter-tsv",
            (Self::Generate, Format::Tsv) => "generate-tsv",
        }
    }

    // For reduce the second argument is the accumulator and stays with Lisp.
    pub fn plan(
        self,
        source: Option<&str>,
        count: Option<i64>,
        path: Option<&str>,
    ) -> Result<Plan, String> {
        self.plan_for(Format::JsonLines, source, count, path)
    }

    pub fn plan_for(
        self,
        format: Format,
        source: Option<&str>,
        count: Option<i64>,
        path: Option<&str>,
    ) -> Result<Plan, String> {
        let name = self.name_for(format);
        let path = path.ok_or_else(|| format!("{name} requires a string path"))?;
        let mut plan = Plan {
            format,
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
                    .ok_or_else(|| format!("{name} requires a non-negative integer count"))?;
            } else {
                plan.input = Some(
                    source
                        .ok_or_else(|| format!("{name} requires a string input path"))?
                        .to_owned(),
                );
            }
        }
        Ok(plan)
    }
}

pub struct Stream {
    input_format: Format,
    output_format: Format,
    reader: Option<BufReader<FileReader>>,
    remaining: i64,
    pub(super) line: i64,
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
        let format = self.format;
        crate::native::run(move || self.open(format)?.step(None))
    }

    pub(super) fn open(self, output_format: Format) -> Result<Box<Stream>, String> {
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
        Ok(Box::new(Stream {
            input_format: self.format,
            output_format,
            reader,
            remaining: self.count,
            line: 0,
            bytes: Vec::new(),
            writer,
            buffer: Vec::new(),
            written: 0,
        }))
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
        match self.output_format {
            Format::JsonLines => line_error("json-lines-stringify", self.line, error),
            format => delimited::error(format, "write", self.line, error),
        }
    }

    pub(super) fn read_with(
        &mut self,
        parse_json: impl FnOnce(&str) -> Result<Value, String>,
    ) -> Result<Option<Value>, String> {
        http_cancel::check()?;
        let Some(reader) = &mut self.reader else {
            if self.remaining == 0 {
                return Ok(None);
            }
            self.remaining -= 1;
            let index = self.line;
            self.line += 1;
            return Ok(Some(Value::from(index)));
        };
        if self.input_format != Format::JsonLines {
            let row = delimited::read(self.input_format, reader, &mut self.bytes, self.line == 0)
                .map_err(|e| delimited::error(self.input_format, "read", self.line + 1, e))?;
            if row.is_some() {
                self.line += 1;
            }
            return Ok(row);
        }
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
            .and_then(parse_json)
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
            self.write(&value, None)?;
        }
        if let Some(row) = self.read_with(crate::json::parse)? {
            return Ok(Step::Row(self, row));
        }
        Ok(Step::Done(self.finish()?))
    }

    pub(super) fn write(&mut self, row: &Value, columns: Option<&[String]>) -> Result<(), String> {
        match self.output_format {
            Format::JsonLines => {
                let result = if let Some(names) = columns {
                    super::convert::write_object(&mut self.buffer, names, row)
                } else {
                    serde_json::to_writer(&mut self.buffer, row).map_err(|e| e.to_string())
                };
                result.map_err(|e| self.encode_error(e))?;
            }
            format => delimited::write(format, row, &mut self.buffer, self.written == 0)
                .map_err(|e| self.encode_error(e))?,
        }
        self.buffer.push(b'\n');
        self.written += 1;
        if self.buffer.len() >= BLOCK {
            self.flush()?;
        }
        Ok(())
    }

    pub(super) fn finish(mut self: Box<Self>) -> Result<Finished, String> {
        self.flush()?;
        let prepared = self.writer.map(atomic::Writer::finish).transpose()?;
        Ok(Finished {
            prepared,
            written: self.written,
        })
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
    fn invalid_delimited_text_cannot_replace_a_file_via_the_public_stream_api() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows");
        fs::write(&path, "original\n").unwrap();
        for format in [Format::Csv, Format::Tsv] {
            let plan = Operation::Generate
                .plan_for(format, None, Some(1), path.to_str())
                .unwrap();
            let Step::Row(writer, _) = plan.start().unwrap() else {
                panic!("no first record");
            };
            let result = writer.advance(Some(serde_json::json!(["a\0b"])));
            assert!(matches!(result, Err(e) if e.contains("write record 1:") && e.contains("NUL")));
            assert_eq!(fs::read(&path).unwrap(), b"original\n");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn cancellation_after_a_buffer_flush_preserves_the_destination() {
        for format in [Format::JsonLines, Format::Csv, Format::Tsv] {
            cancelled_write(format);
        }
    }

    fn cancelled_write(format: Format) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows");
        fs::write(&path, "0\n").unwrap();
        let plan = Operation::Generate
            .plan_for(format, None, Some(2), path.to_str())
            .unwrap();
        let (guard, stream) = watch::channel(Server::new());
        http_cancel::enter(-18, -18, Request::new(Source::Stream(stream)));
        let Step::Row(writer, _) = plan.start().unwrap() else {
            panic!("no first record")
        };
        let Step::Row(writer, _) = writer
            .advance(Some(serde_json::json!(["x".repeat(BLOCK)])))
            .unwrap()
        else {
            panic!("no second record")
        };
        assert!(writer.buffer.is_empty());
        drop(guard);
        let result = writer.advance(Some(serde_json::json!([null])));
        http_cancel::leave(-18);
        assert!(matches!(result, Err(e) if e == CANCELLED));
        assert_eq!(fs::read(&path).unwrap(), b"0\n");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
