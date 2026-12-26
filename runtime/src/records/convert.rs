//! Conversions stay in a single I/O job until a Lisp callback is needed.
use super::{Finished, Format, Operation, Plan};
use crate::http_cancel::NativeLoop;
use crate::json::ObjectEntries;
use serde::Serializer;
use serde_json::{Value, value::RawValue};
use std::collections::{HashMap, HashSet};

mod options;
pub use options::Argument;
use options::{Action, Options, Projection};

impl Argument<'_> {
    fn format(&self) -> Result<Format, String> {
        match self {
            Self::Text("csv") | Self::Keyword("csv") => Ok(Format::Csv),
            Self::Text("tsv") | Self::Keyword("tsv") => Ok(Format::Tsv),
            Self::Text("json-lines" | "jsonl") | Self::Keyword("json-lines" | "jsonl") => {
                Ok(Format::JsonLines)
            }
            _ => Err("convert-records formats must be :csv, :tsv or :json-lines".into()),
        }
    }
}

pub struct Conversion {
    plan: Plan,
    from: Format,
    to: Format,
    options: Options,
}

impl Conversion {
    pub fn new(args: &[Argument<'_>]) -> Result<Self, String> {
        let [from, to, src, dst, ..] = args else {
            return Err("convert-records requires at least 4 arguments".into());
        };
        let (from, to) = (from.format()?, to.format()?);
        if from == to {
            return Err("convert-records requires different input and output formats".into());
        }
        let (Argument::Text(src), Argument::Text(dst)) = (src, dst) else {
            return Err("convert-records requires string input and output paths".into());
        };
        let options = Options::parse(args)?;
        let plan = Operation::Map.plan_for(from, Some(src), None, Some(dst))?;
        Ok(Self {
            plan,
            from,
            to,
            options,
        })
    }

    pub fn has_callbacks(&self) -> bool {
        self.options.has_callbacks()
    }

    pub fn run(self) -> Result<i64, String> {
        if self.has_callbacks() {
            return Err("convert-records needs a Lisp callback context".into());
        }
        let ConversionStep::Done(file, records) = self.start()? else {
            unreachable!("no callbacks requested")
        };
        file.commit()?;
        Ok(records)
    }

    pub fn start(self) -> Result<ConversionStep, String> {
        crate::native::run(move || self.prepare())
    }

    fn prepare(self) -> Result<ConversionStep, String> {
        let mut stream = self.plan.open(self.to)?;
        let mut names = self.options.header.then(Vec::new);
        let mut first = None;
        if let Some(input) = &mut names {
            let Some(row) = stream.read_with(|line| json_row(line, Some(input)))? else {
                self.options.validate_empty_header()?;
                return Ok(ConversionStep::Done(stream.finish()?, 0));
            };
            // JSON establishes the schema with its first data row. Only
            // delimited input consumes a separate header record.
            if self.from == Format::JsonLines {
                first = Some(row);
            } else {
                *input = table_header(&row)?;
            }
        }
        let projection = self.options.resolve(names.as_deref())?;
        if let Some(output) = &projection.output
            && self.to != Format::JsonLines
        {
            stream.write(
                &Value::Array(output.iter().cloned().map(Value::String).collect()),
                None,
            )?;
        }
        let cursor = Cursor {
            stream,
            names,
            projection,
            count: 0,
        };
        cursor.step(first, 0)
    }
}

/// Only owned data crosses the worker boundary. Callback indices refer to
/// the original Lisp arguments, which stay on the calling thread.
pub enum ConversionStep {
    Row(Box<PendingRow>, Value),
    Done(Finished, i64),
}

struct Cursor {
    stream: Box<super::Stream>,
    names: Option<Vec<String>>,
    projection: Projection,
    count: i64,
}

pub struct PendingRow {
    cursor: Cursor,
    row: Value,
    action: usize,
    callback: usize,
}

impl PendingRow {
    pub fn callback_index(&self) -> usize {
        self.callback
    }

    pub fn is_filter(&self) -> bool {
        matches!(
            self.cursor.projection.actions[self.action],
            Action::Filter(_)
        )
    }

    pub fn result_error(&self, error: String) -> String {
        if error == crate::http_cancel::CANCELLED {
            return error;
        }
        let column = match self.cursor.projection.actions[self.action] {
            Action::Transform(index, _) => index,
            Action::Compute(_) => self.row.as_array().unwrap().len(),
            Action::Filter(_) | Action::Cast(..) => return error,
        };
        self.cursor.column_error(column, &error)
    }

    pub fn advance(self: Box<Self>, result: Value) -> Result<ConversionStep, String> {
        crate::native::run(move || {
            crate::http_cancel::check()?;
            if !self.is_filter() && (result.is_object() || result.is_array()) {
                return Err(self.result_error("expected a string, number, boolean or nil".into()));
            }
            let Self {
                cursor,
                mut row,
                action,
                ..
            } = *self;
            let fields = row.as_array_mut().ok_or("expected a row")?;
            match cursor.projection.actions[action] {
                Action::Filter(_) if result != Value::Bool(true) => return cursor.step(None, 0),
                Action::Filter(_) => (),
                Action::Transform(index, _) => fields[index] = result,
                Action::Compute(_) => fields.push(result),
                Action::Cast(..) => unreachable!("casts never suspend"),
            }
            cursor.step(Some(row), action + 1)
        })
    }
}

impl Cursor {
    fn column_error(&self, index: usize, reason: &str) -> String {
        let column = match &self.projection.names {
            Some(names) => format!("{:?}", names[index]),
            None => index.to_string(),
        };
        format!(
            "convert-records record {}: column {column}: {reason}",
            self.stream.line
        )
    }

    fn validate_width(&self, width: usize) -> Result<(), String> {
        if let Some(names) = &self.names {
            if width != names.len() {
                return Err(self
                    .stream
                    .encode_error(format!("expected {} fields, got {width}", names.len())));
            }
            return Ok(());
        }
        // Headerless input may change width. Validate even rows that the
        // predicate will discard, distinguishing input and appended fields.
        for action in &self.projection.actions {
            if let Action::Cast(i, _) | Action::Transform(i, _) = *action
                && i >= width
            {
                return Err(self.column_error(i, "input column out of range"));
            }
        }
        let fields = width + self.projection.appended;
        if let Some(indices) = &self.projection.indices
            && let Some(index) = indices.iter().find(|&&i| i >= fields)
        {
            return Err(format!(
                "convert-records record {}: column {index} out of range for {fields} fields",
                self.stream.line
            ));
        }
        Ok(())
    }

    fn step(mut self, mut first: Option<Value>, mut next: usize) -> Result<ConversionStep, String> {
        let mut ticks = NativeLoop::default();
        loop {
            let mut row = match first.take() {
                Some(row) => row,
                None => match self
                    .stream
                    .read_with(|line| json_row(line, self.names.as_mut()))?
                {
                    Some(row) => row,
                    None => return Ok(ConversionStep::Done(self.stream.finish()?, self.count)),
                },
            };
            let fields = row.as_array_mut().ok_or("expected a row")?;
            if next == 0 {
                self.validate_width(fields.len())?;
            }
            for action in next..self.projection.actions.len() {
                ticks.step()?;
                let (callback, input) = match self.projection.actions[action] {
                    Action::Cast(index, kind) => {
                        kind.apply(&mut fields[index])
                            .map_err(|e| self.column_error(index, e))?;
                        continue;
                    }
                    Action::Transform(index, callback) => (callback, fields[index].take()),
                    Action::Filter(callback) | Action::Compute(callback) => {
                        // Zip only the fields available so far. A calculation
                        // can read earlier results but never future columns.
                        let input = match &self.projection.names {
                            Some(names) => Value::Object(
                                names.iter().cloned().zip(fields.iter().cloned()).collect(),
                            ),
                            None => Value::Array(fields.clone()),
                        };
                        (callback, input)
                    }
                };
                return Ok(ConversionStep::Row(
                    Box::new(PendingRow {
                        cursor: self,
                        row,
                        action,
                        callback,
                    }),
                    input,
                ));
            }
            self.write(row)?;
            next = 0;
        }
    }

    fn write(&mut self, mut row: Value) -> Result<(), String> {
        if let Some(indices) = &self.projection.indices {
            let fields = row.as_array_mut().ok_or("expected a row")?;
            // The indices are distinct and already checked for this row.
            row = Value::Array(indices.iter().map(|&i| fields[i].take()).collect());
        }
        self.stream.write(&row, self.projection.output.as_deref())?;
        self.count += 1;
        Ok(())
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
    if values.is_empty() {
        return Err("expected a non-empty array".into());
    }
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
        crate::json::check_string(&field)?;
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
        let mut args = vec![Keyword(from), Keyword(to), file.clone(), file];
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
    fn invalid_options_cannot_truncate_an_empty_header_conversion() {
        use Argument::Data;
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("empty");
        let dst = dir.path().join("existing");
        fs::write(&src, "").unwrap();
        fs::write(&dst, "saved").unwrap();
        for options in [
            vec![Keyword("columns"), Data(json!([1, 1]))],
            vec![Keyword("columns"), Data(json!(["a", "a"]))],
            vec![Keyword("rename"), Data(json!({"a":"dup", "b":"dup"}))],
            vec![
                Keyword("columns"),
                Data(json!([0])),
                Keyword("rename"),
                Data(json!({"a":"A","b":"B"})),
            ],
            vec![
                Keyword("columns"),
                Data(json!(["a", 1])),
                Keyword("rename"),
                Data(json!({"b":"B","c":"C"})),
            ],
            vec![
                Keyword("columns"),
                Data(json!(["a", "b"])),
                Keyword("rename"),
                Data(json!({"a":"b"})),
            ],
            vec![
                Keyword("columns"),
                Data(json!(["a"])),
                Keyword("rename"),
                Data(json!({"b":"c"})),
            ],
        ] {
            let mut args = vec![
                Keyword("csv"),
                Keyword("tsv"),
                Text(src.to_str().unwrap()),
                Text(dst.to_str().unwrap()),
                Keyword("header"),
            ];
            args.extend(options);
            let result = Conversion::new(&args).and_then(Conversion::run);
            assert!(result.is_err(), "{result:?}");
            assert_eq!(fs::read(&dst).unwrap(), b"saved");
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);

        // One name and one index can legitimately account for both keys.
        fs::write(&src, "a,b,c\n1,2,3\n").unwrap();
        let valid = Conversion::new(&[
            Keyword("csv"),
            Keyword("tsv"),
            Text(src.to_str().unwrap()),
            Text(dst.to_str().unwrap()),
            Keyword("header"),
            Keyword("columns"),
            Data(json!(["a", 1])),
            Keyword("rename"),
            Data(json!({"a":"A","b":"B"})),
        ])
        .unwrap();
        assert_eq!(valid.run().unwrap(), 1);
        assert_eq!(fs::read(&dst).unwrap(), b"A\tB\n1\t2\n");
    }

    #[test]
    fn computed_names_reject_nul_before_writing_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records");
        let file = Text(path.to_str().unwrap());
        fs::write(&path, "id\n1\n").unwrap();
        let plan = Conversion::new(&[
            Keyword("csv"),
            Keyword("jsonl"),
            file.clone(),
            file,
            Keyword("header"),
            Keyword("compute"),
            Text("a\0b"),
            Argument::Function,
        ]);
        assert!(matches!(plan, Err(e) if e.contains("NUL")));
        assert_eq!(fs::read_to_string(path).unwrap(), "id\n1\n");
    }

    #[test]
    fn computed_names_check_indexed_renames_on_empty_input() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("empty");
        let dst = dir.path().join("out");
        fs::write(&src, "").unwrap();
        for (columns, rename, valid) in [
            (json!([0]), json!({"x":"X"}), false),
            (json!([1]), json!({"y":"Y"}), false),
            (json!([1, 3]), json!({"x":"X","y":"Y"}), false),
            (json!([2, 1]), json!({"x":"X","y":"Y"}), true),
            (json!([0, 2]), json!({"a":"A","x":"X"}), true),
        ] {
            fs::write(&dst, "saved").unwrap();
            let result = Conversion::new(&[
                Keyword("csv"),
                Keyword("tsv"),
                Text(src.to_str().unwrap()),
                Text(dst.to_str().unwrap()),
                Keyword("header"),
                Keyword("compute"),
                Text("x"),
                Argument::Function,
                Keyword("compute"),
                Text("y"),
                Argument::Function,
                Keyword("columns"),
                Argument::Data(columns.clone()),
                Keyword("rename"),
                Argument::Data(rename),
            ])
            .and_then(Conversion::start)
            .and_then(|step| {
                let ConversionStep::Done(file, 0) = step else {
                    panic!()
                };
                file.commit()
            });
            if valid {
                assert!(result.is_ok(), "{columns}");
                assert!(fs::read(&dst).unwrap().is_empty());
            } else {
                assert!(
                    matches!(result, Err(e) if e.contains(":rename")),
                    "{columns}"
                );
                assert_eq!(fs::read(&dst).unwrap(), b"saved");
            }
        }
    }

    #[test]
    fn empty_header_rejects_forced_duplicate_names_and_casts() {
        use Argument::{Data, Function};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty");
        let file = Text(path.to_str().unwrap());
        fs::write(&path, "").unwrap();
        for (columns, rename, cast_index, valid) in [
            (json!([0, 2]), json!({"b":"B","x":"X"}), Some(1), false),
            (json!([0, 2]), json!({"b":"B","x":"X"}), Some(0), true),
            (json!([0, 1]), json!({"x":"a"}), None, false),
            (json!([0, 2]), json!({"x":"a"}), None, true),
            (json!(["a", 1, 2]), json!({"x":"X"}), Some(0), false),
            (json!(["a", 1, 2]), json!({"x":"X"}), Some(1), true),
            (json!([0, 2]), json!({"a":"A","x":"X"}), Some(0), false),
            (json!([0, 2]), json!({"a":"A","x":"X"}), Some(1), true),
        ] {
            let mut args = vec![
                Keyword("csv"),
                Keyword("tsv"),
                file.clone(),
                file.clone(),
                Keyword("header"),
                Keyword("cast"),
                Text("a"),
                Keyword("int"),
                Keyword("compute"),
                Text("x"),
                Function,
                Keyword("columns"),
                Data(columns.clone()),
                Keyword("rename"),
                Data(rename),
            ];
            if let Some(index) = cast_index {
                args.extend([Keyword("cast"), Data(json!(index)), Keyword("int")]);
            }
            let result = Conversion::new(&args).and_then(Conversion::start);
            assert_eq!(result.is_ok(), valid, "{columns} {cast_index:?}");
        }
    }

    #[test]
    fn filter_errors_do_not_index_a_nonexistent_result_column() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records");
        let file = Text(path.to_str().unwrap());
        fs::write(&path, "id\n1\n").unwrap();
        let plan = Conversion::new(&[
            Keyword("csv"),
            Keyword("jsonl"),
            file.clone(),
            file,
            Keyword("header"),
            Keyword("filter"),
            Argument::Function,
        ])
        .unwrap();
        let ConversionStep::Row(pending, _) = plan.start().unwrap() else {
            panic!()
        };
        assert_eq!(pending.result_error("error".into()), "error");
    }

    #[test]
    fn invalid_operations_preserve_destination_even_without_a_schema() {
        use Argument::{Data, Function};
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("empty");
        let dst = dir.path().join("out");
        fs::write(&src, "").unwrap();
        fs::write(&dst, "saved").unwrap();
        for options in [
            vec![Keyword("cast"), Data(0.into()), Keyword("date")],
            vec![Keyword("cast"), Data((-1).into()), Keyword("int")],
            vec![Keyword("transform"), Text("a"), Function],
            vec![Keyword("transform"), Data(0.into()), Text("f")],
            vec![Keyword("compute"), Keyword("append"), Data(0.into())],
            vec![Keyword("compute"), Text("total"), Function],
            vec![
                Keyword("header"),
                Keyword("compute"),
                Keyword("append"),
                Function,
            ],
            vec![
                Keyword("header"),
                Keyword("compute"),
                Text("x"),
                Function,
                Keyword("compute"),
                Text("x"),
                Function,
            ],
            vec![
                Keyword("header"),
                Keyword("compute"),
                Text("x"),
                Function,
                Keyword("cast"),
                Text("x"),
                Keyword("int"),
            ],
            vec![
                Keyword("header"),
                Keyword("compute"),
                Text("x"),
                Function,
                Keyword("rename"),
                Data(serde_json::json!({"y":"x"})),
            ],
        ] {
            let mut args = vec![
                Keyword("csv"),
                Keyword("tsv"),
                Text(src.to_str().unwrap()),
                Text(dst.to_str().unwrap()),
            ];
            args.extend(options);
            assert!(Conversion::new(&args).is_err());
            assert_eq!(fs::read(&dst).unwrap(), b"saved");
        }
    }

    #[test]
    fn cast_only_validates_values_and_normalizes_numbers_without_lisp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records");
        let file = Text(path.to_str().unwrap());
        for (kind, input, expected) in [
            ("int", "001", "1"),
            ("integer", "-9223372036854775808", "-9223372036854775808"),
            ("float", "-2.5e1", "-25.0"),
            ("bool", "0", "false"),
            ("boolean", "1", "true"),
            ("string", "001", "\"001\""),
            ("float", "NaN", ""),
            ("float", "1e999", ""),
            ("int", " 2", ""),
            ("bool", "yes", ""),
            ("int", "", ""),
        ] {
            let input = format!("x,{input}\n");
            fs::write(&path, &input).unwrap();
            let plan = Conversion::new(&[
                Keyword("csv"),
                Keyword("jsonl"),
                file.clone(),
                file.clone(),
                Keyword("cast"),
                Argument::Data(1.into()),
                Keyword(kind),
            ])
            .unwrap();
            assert!(!plan.has_callbacks());
            let result = plan.run();
            if expected.is_empty() {
                assert!(result.unwrap_err().contains("record 1: column 1:"));
                assert_eq!(fs::read_to_string(&path).unwrap(), input);
            } else {
                assert_eq!(result.unwrap(), 1);
                assert_eq!(
                    fs::read_to_string(&path).unwrap(),
                    format!("[\"x\",{expected}]\n")
                );
            }
        }
    }

    #[test]
    fn cancelled_predicate_cannot_publish_even_after_a_flush() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows");
        let original = format!("id,name\n1,{}\n2,b\n", "a".repeat(100000));
        fs::write(&path, &original).unwrap();
        let file = Text(path.to_str().unwrap());
        let plan = Conversion::new(&[
            Keyword("csv"),
            Keyword("tsv"),
            file.clone(),
            file,
            Keyword("header"),
            Keyword("columns"),
            Argument::Data(serde_json::json!(["name"])),
            Keyword("filter"),
            Argument::Function,
        ])
        .unwrap();
        let ConversionStep::Row(first, _) = plan.start().unwrap() else {
            panic!()
        };
        let ConversionStep::Row(second, row) = first.advance(true.into()).unwrap() else {
            panic!()
        };
        assert_eq!(row, serde_json::json!({"id":"2", "name":"b"}));
        let (guard, stream) = watch::channel(Server::new());
        http_cancel::enter(-32, -32, Request::new(Source::Stream(stream)));
        drop(guard);
        let result = second.advance(true.into());
        http_cancel::leave(-32);
        assert!(matches!(result, Err(e) if e == CANCELLED));
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn filtering_cannot_hide_invalid_input_or_change_the_original_record_number() {
        for (data, reason) in [
            ("[1,2]\n[3,\"\\u0000\"]\n", "NUL"),
            ("[1,2]\n[]\n", "non-empty"),
            ("[1,2]\n[3,{}]\n", "nested"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("rows");
            fs::write(&path, data).unwrap();
            let file = Text(path.to_str().unwrap());
            let plan = Conversion::new(&[
                Keyword("jsonl"),
                Keyword("csv"),
                file.clone(),
                file,
                Keyword("filter"),
                Argument::Function,
                Keyword("columns"),
                Argument::Data(serde_json::json!([0])),
            ])
            .unwrap();
            let ConversionStep::Row(row, _) = plan.start().unwrap() else {
                panic!()
            };
            let Err(error) = row.advance(false.into()) else {
                panic!()
            };
            assert!(
                error.contains("line 2") && error.contains(reason),
                "{error}"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), data);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn cancelled_conversion_cannot_commit_the_prepared_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records");
        let file = Text(path.to_str().unwrap());
        fs::write(&path, "a,b\n").unwrap();
        let plan = Conversion::new(&[Keyword("csv"), Keyword("tsv"), file.clone(), file]).unwrap();
        let (guard, stream) = watch::channel(Server::new());
        http_cancel::enter(-31, -31, Request::new(Source::Stream(stream)));
        let ConversionStep::Done(output, _) = plan.prepare().unwrap() else {
            panic!()
        };
        drop(guard);
        let result = output.commit();
        http_cancel::leave(-31);
        assert!(matches!(result,Err(e) if e == CANCELLED));
        assert_eq!(fs::read(&path).unwrap(), b"a,b\n");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
