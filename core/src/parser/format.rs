use super::diagnostics::parse_with_diagnostics;
use super::tokens::{Kind, Token, tokens};
use std::fmt::Display;

/// Format one complete source without evaluating it or serializing parsed values.
/// Only whitespace between tokens may change.
pub fn format_source(name: impl Display, source: &str) -> Result<String, String> {
    parse_with_diagnostics(&name, source)?;
    let formatted = render(source);
    // Refuse output if a reader boundary changed (e.g. comma followed by @).
    if !significant(source).eq(significant(&formatted)) {
        return Err(format!(
            "{}: formatting changed source tokens",
            super::diagnostics::escape_source_name(name)
        ));
    }
    Ok(formatted)
}

fn significant(source: &str) -> impl Iterator<Item = (Kind, &str)> {
    tokens(source)
        .filter(|t| t.kind != Kind::Whitespace)
        .map(|t| (t.kind, t.text))
}

fn space_between(prev: &Token<'_>, next: &Token<'_>) -> bool {
    if next.kind == Kind::Comment {
        return true;
    }
    if prev.kind == Kind::Prefix {
        // The reader consumes an adjacent @ as part of the comma prefix.
        return prev.text == "," && next.text.starts_with('@');
    }
    prev.kind != Kind::Open && next.kind != Kind::Close
}

fn render(source: &str) -> String {
    // Ignore newlines inside strings. A bare CR at the end of a comment
    // needs its own CRLF separator so it remains part of the comment.
    let crlf = tokens(source).any(|t| match t.kind {
        Kind::Whitespace => t.text.contains("\r\n"),
        Kind::Comment => t.text.ends_with('\r'),
        _ => false,
    });
    let eol = if crlf { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(source.len());
    let mut depth = 0;
    let mut previous: Option<Token<'_>> = None;
    let mut breaks = 0;
    for token in tokens(source) {
        if token.kind == Kind::Whitespace {
            breaks = token.text.matches('\n').count().min(2);
            continue;
        }
        if let Some(prev) = &previous {
            if depth == 0
                && !matches!(prev.kind, Kind::Prefix | Kind::Comment)
                && token.kind != Kind::Comment
            {
                breaks = breaks.max(1);
            }
            if token.kind == Kind::Close {
                depth -= 1;
            }
            if breaks > 0 {
                for _ in 0..breaks {
                    out.push_str(eol);
                }
                out.extend(std::iter::repeat_n(' ', depth * 2));
            } else if space_between(prev, &token) {
                out.push(' ');
            }
        }
        out.push_str(token.text);
        if token.kind == Kind::Open {
            depth += 1;
        }
        previous = Some(token);
        breaks = 0;
    }
    if !out.is_empty() {
        out.push_str(eol);
    }
    out
}
