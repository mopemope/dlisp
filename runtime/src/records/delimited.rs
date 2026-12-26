//! Delimited rows cross the same owned-value boundary as JSON Lines, without
//! converting the file to JSON text. Only a single logical record is live.
use super::Format;
use crate::http_cancel::{CANCELLED, NativeLoop};
use serde_json::Value;
use std::io::BufRead;

const BOM: &str = "\u{feff}";

pub(super) fn error(format: Format, action: &str, record: i64, error: String) -> String {
    if error == CANCELLED {
        return error;
    }
    let name = match format {
        Format::Csv => "csv",
        Format::Tsv => "tsv",
        Format::JsonLines => unreachable!(),
    };
    format!("{name} {action} record {record}: {error}")
}

pub(super) fn read(
    format: Format,
    reader: &mut impl BufRead,
    bytes: &mut Vec<u8>,
    first: bool,
) -> Result<Option<Value>, String> {
    let mut fields = Vec::new();
    let mut quoted = None;
    let mut ticks = NativeLoop::default();
    loop {
        bytes.clear();
        if reader.read_until(b'\n', bytes).map_err(|e| e.to_string())? == 0 {
            return if quoted.is_some() {
                Err("unterminated quoted field".into())
            } else {
                Ok(None)
            };
        }
        let mut line = std::str::from_utf8(bytes).map_err(|_| "invalid UTF-8")?;
        if first && quoted.is_none() {
            line = line.strip_prefix(BOM).unwrap_or(line);
            if line.is_empty() {
                return Ok(None);
            }
        }
        if line.contains('\0') {
            return Err("fields must not contain NUL".into());
        }
        let body = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line);
        if format == Format::Tsv {
            if body.contains('\r') {
                return Err("unexpected carriage return".into());
            }
            for field in body.split('\t') {
                ticks.step()?;
                fields.push(Value::String(field.to_owned()));
            }
            break;
        }

        // Continue a quoted field across physical lines, preserving the exact
        // line ending. Never rescan the prefix of a large multiline record.
        let mut rest = body;
        loop {
            ticks.step()?;
            if quoted.is_none()
                && let Some(tail) = rest.strip_prefix('"')
            {
                rest = tail;
                quoted = Some(String::new());
            }
            if let Some(mut field) = quoted.take() {
                let Some((text, tail)) = rest.split_once('"') else {
                    field.push_str(rest);
                    field.push_str(&line[body.len()..]);
                    quoted = Some(field);
                    break;
                };
                field.push_str(text);
                if let Some(tail) = tail.strip_prefix('"') {
                    field.push('"');
                    quoted = Some(field);
                    rest = tail;
                    continue;
                }
                fields.push(Value::String(field));
                rest = tail;
            } else {
                let end = rest.find(',').unwrap_or(rest.len());
                let field = &rest[..end];
                if field.contains(['"', '\r']) {
                    return Err("unexpected quote or carriage return in unquoted field".into());
                }
                fields.push(Value::String(field.to_owned()));
                rest = &rest[end..];
            }
            if rest.is_empty() {
                break;
            }
            rest = rest
                .strip_prefix(',')
                .ok_or("expected comma after closing quote")?;
        }
        if quoted.is_none() {
            break;
        }
    }
    Ok(Some(Value::Array(fields)))
}

pub(super) fn write(
    format: Format,
    row: &Value,
    buffer: &mut Vec<u8>,
    first: bool,
) -> Result<(), String> {
    let fields = row
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or("expected a non-empty vector")?;
    let mut ticks = NativeLoop::default();
    for (i, field) in fields.iter().enumerate() {
        ticks.step()?;
        if i != 0 {
            buffer.push(if format == Format::Csv { b',' } else { b'\t' });
        }
        let number;
        let text = match field {
            Value::Null => "",
            Value::Bool(true) => "true",
            Value::Bool(false) => "false",
            Value::Number(n) => {
                number = n.to_string();
                &number
            }
            Value::String(s) => {
                if s.contains('\0') {
                    return Err(format!("field {} must not contain NUL", i + 1));
                }
                s
            }
            _ => {
                return Err(format!(
                    "field {} must be a string, number, boolean or nil",
                    i + 1
                ));
            }
        };
        // A real initial U+FEFF must survive stripping the file's optional BOM.
        let starts_with_bom = first && i == 0 && text.starts_with(BOM);
        if format == Format::Tsv {
            if text.contains(['\t', '\r', '\n']) {
                return Err(format!("field {} contains a tab or line break", i + 1));
            }
            if starts_with_bom {
                buffer.extend_from_slice(BOM.as_bytes());
            }
        } else if starts_with_bom
            || text.contains([',', '"', '\r', '\n'])
            || (fields.len() == 1 && text.is_empty())
        {
            buffer.push(b'"');
            buffer.extend_from_slice(text.replace('"', "\"\"").as_bytes());
            buffer.push(b'"');
            continue;
        }
        buffer.extend_from_slice(text.as_bytes());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::BufReader;

    #[test]
    fn csv_does_not_split_multiline_or_escaped_fields_at_buffer_boundaries() {
        let data = "\u{feff}\"項目\",a,\r\n\"a,\r\nb\nc\"\"d\",,猫\n\n\"\"";
        for size in 1..=data.len() {
            let mut reader = BufReader::with_capacity(size, data.as_bytes());
            let mut bytes = Vec::new();
            for (i, row) in [
                json!(["項目", "a", ""]),
                json!(["a,\r\nb\nc\"d", "", "猫"]),
                json!([""]),
                json!([""]),
            ]
            .into_iter()
            .enumerate()
            {
                assert_eq!(
                    read(Format::Csv, &mut reader, &mut bytes, i == 0).unwrap(),
                    Some(row)
                );
            }
            assert_eq!(
                read(Format::Csv, &mut reader, &mut bytes, false).unwrap(),
                None
            );
        }
    }

    #[test]
    fn quoting_errors_and_unrepresentable_fields_are_not_silently_repaired() {
        for bad in ["a\"b", "\"a\"x", "\"a\"\"", "\"a\n\n", "a\rb", "a,\0"] {
            assert!(
                read(Format::Csv, &mut bad.as_bytes(), &mut Vec::new(), true).is_err(),
                "{bad:?}"
            );
        }
        for field in ["a\tb", "a\rb", "a\nb"] {
            assert!(write(Format::Tsv, &json!([field]), &mut Vec::new(), true).is_err());
        }
        for format in [Format::Csv, Format::Tsv] {
            for row in [json!([]), json!(null), json!([[]]), json!([{}])] {
                assert!(write(format, &row, &mut Vec::new(), true).is_err());
            }
            for data in ["", BOM] {
                assert_eq!(
                    read(format, &mut data.as_bytes(), &mut Vec::new(), true).unwrap(),
                    None
                );
            }
        }
    }

    #[test]
    fn scalar_cells_and_leading_bom_text_round_trip_as_strings() {
        for format in [Format::Csv, Format::Tsv] {
            let mut bytes = Vec::new();
            write(
                format,
                &json!([
                    "\u{feff}abc",
                    " 001 ",
                    "\"",
                    null,
                    true,
                    false,
                    -23,
                    1.25,
                    ""
                ]),
                &mut bytes,
                true,
            )
            .unwrap();
            bytes.push(b'\n');
            assert_eq!(
                read(format, &mut bytes.as_slice(), &mut Vec::new(), true).unwrap(),
                Some(json!([
                    "\u{feff}abc",
                    " 001 ",
                    "\"",
                    "",
                    "true",
                    "false",
                    "-23",
                    "1.25",
                    ""
                ]))
            );
        }
    }
}
