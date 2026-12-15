use dlisp_core::parser::{
    diagnostics::{escape_source_name, line_column, parse_with_diagnostics},
    parse,
};
use serde_json::json;
use std::{fs, path::Path};

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Format {
    Text,
    Json,
}

/// Parse only, before any logging or interpreter setup.
pub fn run(file: &Path, format: Format) -> bool {
    let source = fs::read_to_string(file);
    if matches!(format, Format::Text) {
        let result = source
            .map_err(|error| {
                format!(
                    "{}: Read Error: {error}",
                    escape_source_name(file.display())
                )
            })
            .and_then(|text| parse_with_diagnostics(file.display(), &text));
        if let Err(message) = result {
            eprintln!("{message}");
            return false;
        }
        return true;
    }

    let diagnostics = match source {
        Err(error) => vec![json!({
            "code": "read_error", "message": error.to_string(),
            "byte_start": null, "byte_end": null, "line": null, "column": null
        })],
        Ok(text) => match parse(&text) {
            Ok(_) => Vec::new(),
            Err(errors) => errors
                .iter()
                .map(|error| {
                    let span = error.span();
                    let (line, column) = line_column(&text, span.start);
                    json!({
                        "code": "parse_error", "message": error.reason().to_string(),
                        "byte_start": span.start, "byte_end": span.end,
                        "line": line, "column": column
                    })
                })
                .collect(),
        },
    };
    let report = json!({"version": 1, "file": file.to_string_lossy(), "diagnostics": diagnostics});
    println!("{report}");
    diagnostics.is_empty()
}
