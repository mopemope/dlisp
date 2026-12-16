use dlisp_core::parser::{diagnostics::escape_source_name, format_source};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// Exit 1 is reserved for valid input that needs formatting.
pub fn run(path: &Path, check: bool) -> Result<i32, String> {
    let name = escape_source_name(path.display());
    let source = fs::read_to_string(path).map_err(|e| format!("{name}: Read Error: {e}"))?;
    let formatted = format_source(path.display(), &source)?;
    if check {
        if source != formatted {
            eprintln!("{name}: needs formatting");
            return Ok(1);
        }
    } else {
        let mut out = io::stdout().lock();
        out.write_all(formatted.as_bytes())
            .and_then(|_| out.flush())
            .map_err(|e| format!("stdout: {e}"))?;
    }
    Ok(0)
}
