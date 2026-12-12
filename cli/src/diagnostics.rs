use chumsky::error::Rich;
use std::fmt::Display;
use unicode_width::UnicodeWidthStr;

pub fn report_parse_errors(source_name: impl Display, source: &str, errors: &[Rich<'_, char>]) {
    for error in errors {
        let offset = error.span().start;
        let before = &source[..offset];
        let line = before.bytes().filter(|&byte| byte == b'\n').count() + 1;
        let line_start = before.rfind('\n').map_or(0, |pos| pos + 1);
        let prefix = &source[line_start..offset];
        let column = prefix.chars().count() + 1;
        let source_line = source[line_start..]
            .split('\n')
            .next()
            .unwrap_or_default()
            .trim_end_matches('\r');
        let caret = prefix
            .split('\t')
            .map(|part| " ".repeat(part.width()))
            .collect::<Vec<_>>()
            .join("\t");

        eprintln!(
            "{source_name}:{line}:{column}: Parse Error: {}\n{source_line}\n{caret}^",
            error.reason()
        );
    }
}
