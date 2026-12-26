//! Shared string and lexical path operations. No filesystem access.
use crate::http_cancel::NativeLoop;
use std::path::{Path, PathBuf};

pub enum Output<'a> {
    Text(String),
    Parts(Vec<&'a str>),
    Bool(bool),
    Missing,
}

enum Split {
    Lines,
    Whitespace,
}

fn parts(text: &str, split: Split) -> Result<Output<'_>, String> {
    let mut ticks = NativeLoop::default();
    let mut result = Vec::new();
    let mut start = 0;
    // Check the input as we scan. A long line, word, or run of whitespace
    // can take arbitrarily long before a split iterator yields its next item.
    for (i, c) in text.char_indices() {
        ticks.step()?;
        match split {
            Split::Lines if c == '\n' => {
                let line = &text[start..i];
                result.push(line.strip_suffix('\r').unwrap_or(line));
            }
            Split::Whitespace if c.is_whitespace() => {
                if start < i {
                    result.push(&text[start..i]);
                }
            }
            _ => continue,
        }
        start = i + c.len_utf8();
    }
    if start < text.len() {
        result.push(&text[start..]);
    }
    Ok(Output::Parts(result))
}

/// A missing input denotes a non-string argument in either value representation.
pub fn call<'a>(name: &str, args: &[Option<&'a str>]) -> Result<Output<'a>, String> {
    let string = |s: Option<&'a str>| s.ok_or_else(|| format!("{name} requires string arguments"));
    let optional = |s: Option<&str>| s.map_or(Output::Missing, |s| Output::Text(s.to_owned()));
    if name == "path-join" {
        if args.is_empty() {
            return Err("path-join requires at least 1 argument".into());
        }
        let mut path = PathBuf::new();
        let mut ticks = NativeLoop::default();
        for &part in args {
            ticks.step()?;
            path.push(string(part)?);
        }
        return Ok(Output::Text(path.to_string_lossy().into_owned()));
    }
    if matches!(
        name,
        "string-split-once" | "string-strip-prefix" | "string-strip-suffix"
    ) {
        let &[text, pattern] = args else {
            return Err(format!("{name} requires exactly 2 arguments"));
        };
        let (text, pattern) = (string(text)?, string(pattern)?);
        return Ok(match name {
            "string-strip-prefix" => optional(text.strip_prefix(pattern)),
            "string-strip-suffix" => optional(text.strip_suffix(pattern)),
            _ => text
                .split_once(pattern)
                .map_or(Output::Missing, |(a, b)| Output::Parts(vec![a, b])),
        });
    }
    let &[arg] = args else {
        return Err(format!("{name} requires exactly 1 argument"));
    };
    let text = string(arg)?;
    let path = Path::new(text);
    Ok(match name {
        "string-lines" => return parts(text, Split::Lines),
        "string-split-whitespace" => return parts(text, Split::Whitespace),
        "path-absolute?" => Output::Bool(path.is_absolute()),
        "path-parent" => optional(
            path.parent()
                .and_then(Path::to_str)
                .map(|p| if p.is_empty() { "." } else { p }),
        ),
        "path-name" => optional(path.file_name().and_then(|s| s.to_str())),
        "path-stem" => optional(path.file_stem().and_then(|s| s.to_str())),
        "path-extension" => optional(path.extension().and_then(|s| s.to_str())),
        _ => return Err(format!("unknown text operation {name}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_scans_preserve_line_and_unicode_whitespace_boundaries() {
        for text in [
            "",
            "\n",
            "\r",
            "a\r\r\n\r\n猫\r",
            "　a\t猫\u{a0}b\n\n",
            "a\u{2028}b",
        ] {
            for (split, expected) in [
                (Split::Lines, text.lines().collect::<Vec<_>>()),
                (
                    Split::Whitespace,
                    text.split_whitespace().collect::<Vec<_>>(),
                ),
            ] {
                let Output::Parts(actual) = parts(text, split).unwrap() else {
                    panic!("expected parts");
                };
                assert_eq!(actual, expected, "{text:?}");
            }
        }
    }
}
