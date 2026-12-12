use super::parse;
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

pub fn format_parse_errors(
    source_name: impl Display,
    source: &str,
    errors: &[Rich<'_, char>],
) -> String {
    let source_name = escape_controls(&source_name.to_string(), false);
    errors
        .iter()
        .map(|error| {
            let offset = error.span().start;
            let before = &source[..offset];
            let line = before.bytes().filter(|&byte| byte == b'\n').count() + 1;
            let line_start = before.rfind('\n').map_or(0, |pos| pos + 1);
            let column = source[line_start..offset].chars().count() + 1;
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
            let reason = escape_controls(&error.reason().to_string(), false);

            format!("{source_name}:{line}:{column}: Parse Error: {reason}\n{source_line}\n{caret}^")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn escape_controls(text: &str, preserve_tabs: bool) -> String {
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
