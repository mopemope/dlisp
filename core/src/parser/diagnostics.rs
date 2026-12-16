use super::{LocatedForm, parse, parse_with_source};
use crate::ast::Value;
use chumsky::error::Rich;
use std::fmt::Display;
use unicode_width::UnicodeWidthStr;

pub fn parse_with_diagnostics(
    source_name: impl Display,
    source: &str,
) -> Result<Vec<Value>, String> {
    parse(source).map_err(|errors| format_parse_errors(source_name, source, &errors))
}

pub fn parse_located_with_diagnostics(
    source_name: impl Display,
    source: &str,
) -> Result<Vec<LocatedForm>, String> {
    let name = source_name.to_string();
    parse_with_source(&name, source).map_err(|errors| format_parse_errors(name, source, &errors))
}

/// One-based line and Unicode scalar column at a parser byte boundary.
pub fn line_column(source: &str, offset: usize) -> (usize, usize) {
    let before = &source[..offset];
    let line = before.bytes().filter(|&byte| byte == b'\n').count() + 1;
    let prefix = before.rsplit_once('\n').map_or(before, |(_, tail)| tail);
    (line, prefix.chars().count() + 1)
}

pub fn format_parse_errors(
    source_name: impl Display,
    source: &str,
    errors: &[Rich<'_, char>],
) -> String {
    let source_name = escape_source_name(source_name);
    errors
        .iter()
        .map(|error| {
            let reason = escape_controls(&error.reason().to_string(), false);
            format_at(
                &source_name,
                source,
                error.span().start,
                &format!("Parse Error: {reason}"),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn format_at(source_name: &str, source: &str, offset: usize, message: &str) -> String {
    let (line, column) = line_column(source, offset);
    let line_start = source[..offset].rfind('\n').map_or(0, |pos| pos + 1);
    let source_line = match source[line_start..].split_once('\n') {
        Some((line, _)) => line.strip_suffix('\r').unwrap_or(line),
        None => &source[line_start..],
    };
    let prefix = &source_line[..(offset - line_start).min(source_line.len())];
    let caret = escape_controls(prefix, true)
        .split('\t')
        .map(|part| " ".repeat(part.width()))
        .collect::<Vec<_>>()
        .join("\t");
    let source_line = escape_controls(source_line, true);
    format!("{source_name}:{line}:{column}: {message}\n{source_line}\n{caret}^")
}

/// Keep filenames on one line in terminal diagnostics.
pub fn escape_source_name(source_name: impl Display) -> String {
    escape_controls(&source_name.to_string(), false)
}

pub(crate) fn escape_controls(text: &str, preserve_tabs: bool) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        // Escape line separators and directional controls as well as control codes.
        let affects_layout = matches!(
            ch,
            '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        );
        if (ch.is_control() || affects_layout) && !(preserve_tabs && ch == '\t') {
            escaped.extend(ch.escape_default());
        } else {
            escaped.push(ch);
        }
    }
    escaped
}
