//! File-to-file conversion stays in one I/O job. The worker holds only
//! owned Rust values and returns an unpublished file to its caller.
use super::{Finished, Format, Operation, Plan};
use crate::http_cancel::NativeLoop;
use crate::json::ObjectEntries;
use serde::Serializer;
use serde_json::{Value, value::RawValue};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
pub enum Argument<'a> {
    Keyword(&'a str),
    Text(&'a str),
    Other,
}

impl Argument<'_> {
    fn format(self) -> Result<Format, String> {
        let name = match self {
            Self::Text(name) | Self::Keyword(name) => name,
            Self::Other => "",
        };
        match name {
            "csv" => Ok(Format::Csv),
            "tsv" => Ok(Format::Tsv),
            "json-lines" | "jsonl" => Ok(Format::JsonLines),
            _ => Err("convert-records formats must be :csv, :tsv or :json-lines".into()),
        }
    }
}

pub struct Conversion {
    plan: Plan,
    to: Format,
    header: bool,
}

impl Conversion {
    pub fn new(args: &[Argument<'_>]) -> Result<Self, String> {
        let (from, to, source, target, header) = match *args {
            [from, to, src, dst] => (from, to, src, dst, false),
            [from, to, src, dst, Argument::Keyword("header")] => (from, to, src, dst, true),
            [_, _, _, _, _] => return Err("convert-records option must be :header".into()),
            _ => return Err("convert-records requires 4 or 5 arguments".into()),
        };
        let (from, to) = (from.format()?, to.format()?);
        if from == to {
            return Err("convert-records requires different input and output formats".into());
        }
        if header && from != Format::JsonLines && to != Format::JsonLines {
            return Err("convert-records :header requires a JSON Lines input or output".into());
        }
        let (Argument::Text(src), Argument::Text(dst)) = (source, target) else {
            return Err("convert-records requires string input and output paths".into());
        };
        let plan = Operation::Map.plan_for(from, Some(src), None, Some(dst))?;
        Ok(Self { plan, to, header })
    }

    pub fn run(self) -> Result<i64, String> {
        let (file, records) = crate::native::run(move || self.prepare())?;
        file.commit()?;
        Ok(records)
    }

    fn prepare(self) -> Result<(Finished, i64), String> {
        let mut stream = self.plan.open(self.to)?;
        let mut columns = self.header.then(Vec::new);
        let mut count = 0;
        while let Some(row) = stream.read_with(|line| json_row(line, columns.as_mut()))? {
            if let Some(names) = &mut columns
                && stream.line == 1
            {
                if self.to == Format::JsonLines {
                    *names = table_header(&row)?;
                    continue;
                }
                // json_row established the order from the first object.
                let header = Value::Array(names.iter().cloned().map(Value::String).collect());
                stream.write(&header, None)?;
            }
            stream.write(&row, columns.as_deref())?;
            count += 1;
        }
        Ok((stream.finish()?, count))
    }
}

fn table_header(row: &Value) -> Result<Vec<String>, String> {
    let fields = row.as_array().ok_or("expected header row")?;
    let mut unique = HashSet::with_capacity(fields.len());
    let mut ticks = NativeLoop::default();
    fields
        .iter()
        .map(|field| {
            ticks.step()?;
            let name = field.as_str().ok_or("expected a string header")?;
            if name.is_empty() || !unique.insert(name) {
                return Err(
                    "convert-records record 1: header names must be non-empty and unique".into(),
                );
            }
            Ok(name.to_owned())
        })
        .collect()
}

pub(super) fn write_object(
    buffer: &mut Vec<u8>,
    names: &[String],
    row: &Value,
) -> Result<(), String> {
    let fields = row.as_array().ok_or("expected a row")?;
    if fields.len() != names.len() {
        return Err(format!(
            "expected {} fields, got {}",
            names.len(),
            fields.len()
        ));
    }
    // Serialize in header order, independent of serde_json::Map's sort order.
    serde_json::Serializer::new(buffer)
        .collect_map(names.iter().zip(fields))
        .map_err(|e| e.to_string())
}

fn json_row(text: &str, columns: Option<&mut Vec<String>>) -> Result<Value, String> {
    let mut ticks = NativeLoop::default();
    let values = if let Some(names) = columns {
        let ObjectEntries(entries) = serde_json::from_str(text)
            .map_err(|e| format!("expected an object for :header: {e}"))?;
        if entries.is_empty() {
            return Err("expected a non-empty object for :header".into());
        }
        let first = names.is_empty();
        let mut fields = HashMap::with_capacity(entries.len());
        for (key, value) in entries {
            ticks.step()?;
            crate::json::check_string(&key)?;
            if first {
                names.push(key.clone());
            }
            if key.is_empty() || fields.insert(key, value).is_some() {
                return Err("object keys must be non-empty and unique".into());
            }
        }
        let mismatch = "object keys differ from the first record";
        if names.len() != fields.len() {
            return Err(mismatch.into());
        }
        names
            .iter()
            .map(|name| fields.remove(name).ok_or(mismatch))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        serde_json::from_str::<Vec<&RawValue>>(text)
            .map_err(|e| format!("expected an array (use :header for objects): {e}"))?
    };
    let mut cells = Vec::with_capacity(values.len());
    for (i, raw) in values.into_iter().enumerate() {
        ticks.step()?;
        let token = raw.get();
        let field = match token.as_bytes()[0] {
            b'[' | b'{' => return Err(format!("nested value in field {}", i + 1)),
            b'"' => serde_json::from_str::<String>(token).map_err(|e| e.to_string())?,
            b'n' => String::new(),
            // Preserve the spelling of validated numbers, even beyond f64/i64.
            _ => token.to_owned(),
        };
        cells.push(Value::String(field));
    }
    Ok(Value::Array(cells))
}

#[cfg(test)]
mod tests {
    use super::Argument::{Keyword, Text};
    use super::*;
    use crate::http_cancel::{self, CANCELLED, Request, Source};
    use crate::http_server::Server;
    use std::fs;
    use tokio::sync::watch;

    fn convert(from: &str, to: &str, text: &str, header: bool) -> Result<(i64, String), String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records");
        let file = Text(path.to_str().unwrap());
        fs::write(&path, text).unwrap();
        let mut args = vec![Keyword(from), Keyword(to), file, file];
        if header {
            args.push(Keyword("header"));
        }
        let result = Conversion::new(&args).and_then(Conversion::run);
        let saved = fs::read_to_string(path).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        if result.is_err() {
            assert_eq!(text, saved);
        }
        result.map(|count| (count, saved))
    }

    #[test]
    fn array_rows_and_headers_follow_input_order_without_rounding_numbers() {
        let input = r#"{"z":1234567890123456789012345,"a":null,"b":true}
{"b":false,"z":1.2300e+99,"a":"x,y"}"#;
        assert_eq!(
            convert("json-lines", "csv", input, true).unwrap(),
            (
                2,
                "z,a,b\n1234567890123456789012345,,true\n1.2300e+99,\"x,y\",false\n".into()
            )
        );
        let input = r#"[null,"",0,false,1.0,-0,1e-600,1234567890123456789012345]"#;
        assert_eq!(
            convert("jsonl", "tsv", input, false).unwrap(),
            (
                1,
                "\t\t0\tfalse\t1.0\t-0\t1e-600\t1234567890123456789012345\n".into()
            )
        );
        assert_eq!(
            convert(
                "csv",
                "jsonl",
                "\"z,\"\"q\",a\r\n001,\"multi\r\nline\"\r\n",
                true
            )
            .unwrap(),
            (
                1,
                "{\"z,\\\"q\":\"001\",\"a\":\"multi\\r\\nline\"}\n".into()
            )
        );
        for (from, to) in [("jsonl", "csv"), ("tsv", "jsonl")] {
            for header in [false, true] {
                assert_eq!(convert(from, to, "", header).unwrap(), (0, String::new()));
            }
        }
        assert_eq!(
            convert("tsv", "jsonl", "id\tname", true).unwrap(),
            (0, String::new())
        );
    }

    #[test]
    fn schema_mismatches_and_invalid_cells_preserve_the_input() {
        for (from, to, data, header, reason) in [
            ("csv", "jsonl", "a,a\n1,2", true, "unique"),
            ("tsv", "jsonl", "a\t\n1\t2", true, "non-empty"),
            ("csv", "jsonl", "a,b\n1", true, "expected 2 fields, got 1"),
            (
                "tsv",
                "jsonl",
                "a\tb\n1\t2\t3",
                true,
                "expected 2 fields, got 3",
            ),
            ("jsonl", "csv", r#"{"a":1,"\u0061":2}"#, true, "unique"),
            ("jsonl", "csv", "{\"a\":1}\n{\"b\":2}", true, "line 2"),
            (
                "jsonl",
                "tsv",
                "{\"a\":1}\n{\"a\":2,\"b\":3}",
                true,
                "keys differ",
            ),
            (
                "jsonl",
                "tsv",
                "{\"a\":1,\"b\":2}\n{\"a\":2}",
                true,
                "keys differ",
            ),
            ("jsonl", "tsv", "{}", true, "non-empty"),
            ("jsonl", "csv", "[]", false, "non-empty"),
            ("jsonl", "csv", "[1,{}]", false, "nested value in field 2"),
            (
                "jsonl",
                "csv",
                r#"{"a":[]}"#,
                true,
                "nested value in field 1",
            ),
            ("jsonl", "csv", "null", false, "expected an array"),
            ("jsonl", "csv", r#"{"a":1}"#, false, ":header"),
            ("jsonl", "csv", "[1]", true, "expected an object"),
            ("jsonl", "csv", r#"["\u0000"]"#, false, "NUL"),
            ("csv", "tsv", "\"a\nb\"", false, "tab or line break"),
            ("jsonl", "tsv", r#"{"a\tb":1}"#, true, "tab or line break"),
        ] {
            let error = convert(from, to, data, header).unwrap_err();
            assert!(error.contains(reason), "{data:?}: {error}");
        }
    }

    #[test]
    fn cancelled_conversion_cannot_commit_the_prepared_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records");
        let file = Text(path.to_str().unwrap());
        fs::write(&path, "a,b\n").unwrap();
        let plan = Conversion::new(&[Keyword("csv"), Keyword("tsv"), file, file]).unwrap();
        let (guard, stream) = watch::channel(Server::new());
        http_cancel::enter(-31, -31, Request::new(Source::Stream(stream)));
        let (output, _) = plan.prepare().unwrap();
        drop(guard);
        let result = output.commit();
        http_cancel::leave(-31);
        assert!(matches!(result,Err(e) if e == CANCELLED));
        assert_eq!(fs::read(&path).unwrap(), b"a,b\n");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
