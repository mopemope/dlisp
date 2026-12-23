use dlisp_core::{
    forms::check_imports,
    parser::{
        diagnostics::{escape_source_name, format_parse_errors, line_column},
        parse, parse_with_source,
    },
};
use serde_json::json;
use std::{fs, path::Path};

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Format {
    Text,
    Json,
}

/// Run before logging or interpreter setup.
pub fn run(file: &Path, format: Format, modules: bool) -> bool {
    let name = file.to_string_lossy();
    let text = matches!(format, Format::Text);
    let diagnostics = match fs::read_to_string(file) {
        Err(error) => {
            if text {
                eprintln!("{}: Read Error: {error}", escape_source_name(&name));
                return false;
            }
            vec![json!({
                "code": "read_error", "message": error.to_string(),
                "byte_start": null, "byte_end": null, "line": null, "column": null
            })]
        }
        Ok(source) => {
            let diagnostic = |code: &str, message: String, start: usize, end: usize| {
                let (line, column) = line_column(&source, start);
                json!({
                    "code": code, "message": message,
                    "byte_start": start, "byte_end": end,
                    "line": line, "column": column
                })
            };
            let parsed = if modules {
                parse_with_source(name.as_ref(), &source).map(|forms| check_imports(file, &forms))
            } else {
                parse(&source).map(|_| Ok(()))
            };
            match parsed {
                Err(errors) => {
                    if text {
                        eprintln!("{}", format_parse_errors(&name, &source, &errors));
                        return false;
                    }
                    errors
                        .iter()
                        .map(|error| {
                            let span = error.span();
                            diagnostic(
                                "parse_error",
                                error.reason().to_string(),
                                span.start,
                                span.end,
                            )
                        })
                        .collect()
                }
                Ok(Ok(())) => Vec::new(),
                Ok(Err((range, message))) => {
                    if text {
                        let (line, column) = line_column(&source, range.start);
                        eprintln!(
                            "{}:{line}:{column}: Module Error: {}",
                            escape_source_name(&name),
                            escape_source_name(message)
                        );
                        return false;
                    }
                    vec![diagnostic("module_error", message, range.start, range.end)]
                }
            }
        }
    };
    if !text {
        let report = json!({"version": 1, "file": name, "diagnostics": diagnostics});
        println!("{report}");
    }
    diagnostics.is_empty()
}
