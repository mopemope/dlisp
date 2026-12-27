//! Opt-in script diagnostics. Keep application output on stdout untouched.
use dlisp_core::{
    ast::Value,
    eval_failure::EvalFailure,
    parser::{
        diagnostics::{format_parse_errors, line_column},
        parse_with_source, LocatedForm,
    },
};
use std::{fs, path::Path};

pub fn enabled() -> bool {
    std::env::var_os("DLISP_DIAGNOSTICS").is_some_and(|v| v == "json")
}

pub fn fail(
    file: &str,
    code: &str,
    phase: &str,
    message: &str,
    location: Option<(&str, usize, usize)>,
) -> ! {
    let (start, end, line, column) = match location {
        Some((src, start, end)) => {
            let (line, col) = line_column(src, start);
            (Some(start), Some(end), Some(line), Some(col))
        }
        None => (None, None, None, None),
    };
    eprintln!(
        "{}",
        serde_json::json!({"version":1,"file":file,"diagnostics":[{
            "code":code,"phase":phase,"message":message,"byte_start":start,"byte_end":end,
            "line":line,"column":column
        }]})
    );
    dlisp_runtime::sys::exit_failure()
}

pub fn read(path: &Path) -> std::io::Result<String> {
    fs::read_to_string(path).inspect_err(|e| {
        if enabled() {
            fail(
                &path.to_string_lossy(),
                "read_error",
                "read",
                &e.to_string(),
                None,
            );
        }
    })
}

pub fn parse(file: &Path, src: &str) -> Result<Vec<LocatedForm>, String> {
    let name = file.to_string_lossy();
    parse_with_source(name.as_ref(), src).map_err(|errors| {
        if let Some(error) = errors.first().filter(|_| enabled()) {
            let span = error.span();
            fail(
                &name,
                "parse_error",
                "parse",
                &error.reason().to_string(),
                Some((src, span.start, span.end)),
            );
        }
        format_parse_errors(&name, src, &errors)
    })
}

pub fn runtime(file: &Path, failure: &EvalFailure, thrown: Option<&Value>, phase: &str) {
    if !enabled() {
        return;
    }
    let raw = failure.to_string();
    let message = if raw == "DLISP_THROW" {
        thrown.map(ToString::to_string).unwrap_or(raw)
    } else {
        raw
    };
    if let EvalFailure::Located { span, .. } = failure {
        fail(
            span.source_id.name(),
            "runtime_error",
            phase,
            &message,
            Some((span.source_id.text(), span.range.start, span.range.end)),
        );
    }
    fail(
        &file.to_string_lossy(),
        "runtime_error",
        phase,
        &message,
        None,
    );
}
