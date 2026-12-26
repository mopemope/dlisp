//! Shared string and lexical path operations. No filesystem access.
use crate::http_cancel::NativeLoop;
use std::path::{Path, PathBuf};

pub enum Output<'a> {
    Text(String),
    Parts(Vec<&'a str>),
    Bool(bool),
    Missing,
}

fn parts<'a>(iter: impl Iterator<Item = &'a str>) -> Result<Output<'a>, String> {
    let mut ticks = NativeLoop::default();
    let mut result = Vec::new();
    for part in iter {
        ticks.step()?;
        result.push(part);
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
        "string-lines" => return parts(text.lines()),
        "string-split-whitespace" => return parts(text.split_whitespace()),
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
