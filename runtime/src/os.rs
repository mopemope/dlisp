use crate::errors::{gc_string, raise_message};
use crate::value::{DlispValue, ValueType};
use std::ffi::CStr;
use std::process::{Command, Output, Stdio};
use tokio::io::AsyncReadExt;

// An evaluator LocalSet can be dropped before the cancellation timer
// wakes. Tokio's kill_on_drop only covers the immediate process.
struct Shell(tokio::process::Child);

impl Shell {
    fn kill_group(&self) {
        #[cfg(unix)]
        if let Some(pid) = self.0.id() {
            // SAFETY: this unreaped child leads its own process group.
            unsafe {
                libc::killpg(pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.kill_group();
    }
}

/// Drain both pipes concurrently. Keep the child unreaped until the pipes
/// close, so the process group id cannot be recycled while we may signal it.
pub async fn command_output(
    mut command: tokio::process::Command,
) -> Result<std::io::Result<Output>, String> {
    let Some(request) = crate::http_cancel::current() else {
        return Ok(command.output().await);
    };
    crate::http_cancel::check()?;
    #[cfg(unix)]
    command.process_group(0);
    let mut child = match command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => Shell(child),
        Err(e) => return Ok(Err(e)),
    };
    let mut out = child.0.stdout.take().unwrap();
    let mut err = child.0.stderr.take().unwrap();
    let result = tokio::select! {
        biased;
        _ = crate::http_cancel::cancelled(Some(request)) => Err(crate::http_cancel::CANCELLED.to_string()),
        result = async {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            tokio::try_join!(out.read_to_end(&mut stdout), err.read_to_end(&mut stderr))?;
            let status = child.0.wait().await?;
            Ok(Output { status, stdout, stderr })
        } => Ok(result),
    };
    if !matches!(result, Ok(Ok(_))) {
        child.kill_group();
        let _ = child.0.kill().await;
    }
    result
}

fn blocking_output(mut command: Command) -> Result<std::io::Result<Output>, String> {
    if crate::http_cancel::current().is_none() {
        return Ok(command.output());
    }
    let _enter = crate::http2::DRIVER
        .as_ref()
        .map_err(|e| e.to_string())?
        .enter();
    futures::executor::block_on(command_output(command.into()))
}

unsafe fn result_map(status: i64, stdout: &str, stderr: &str) -> *mut DlispValue {
    unsafe {
        let mut map = crate::dlisp_make_map();
        for (key, value) in [
            (c"status", crate::dlisp_make_int(status)),
            (c"stdout", gc_string(stdout)),
            (c"stderr", gc_string(stderr)),
        ] {
            let keyword = crate::dlisp_make_keyword(key.as_ptr().cast_mut());
            map = crate::dlisp_map_assoc(map, keyword, value);
        }
        map
    }
}

/// # Safety
/// `val` must be null or a valid value pointer containing a list of strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_sh(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let mut args = Vec::new();
        let mut current = val;
        while !current.is_null() && (*current).type_ == ValueType::List {
            let node = (*current).payload.list_val;
            if node.is_null() {
                break;
            }
            let item = (*node).car;
            if item.is_null() || (*item).type_ != ValueType::String {
                return raise_message("sh arguments must be strings");
            }
            args.push(
                CStr::from_ptr((*item).payload.str_val)
                    .to_string_lossy()
                    .into_owned(),
            );
            current = (*node).cdr;
        }
        if !current.is_null() && (*current).type_ != ValueType::Nil {
            return raise_message("sh requires a list of strings");
        }
        if args.is_empty() {
            return raise_message("sh requires at least 1 argument (command)");
        }
        let command = if args.len() == 1 {
            let mut command = Command::new("sh");
            command.arg("-c").arg(&args[0]);
            command
        } else {
            let mut command = Command::new(&args[0]);
            command.args(&args[1..]);
            command
        };
        let output = match blocking_output(command) {
            Ok(output) => output,
            Err(error) => return raise_message(&error),
        };
        match output {
            Ok(output) => {
                if output.stdout.contains(&0) || output.stderr.contains(&0) {
                    return raise_message("sh output contains NUL");
                }
                let status = output.status.code().map(i64::from).unwrap_or(-1);
                result_map(
                    status,
                    &String::from_utf8_lossy(&output.stdout),
                    &String::from_utf8_lossy(&output.stderr),
                )
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                result_map(-1, "", &format!("Command not found: {error}"))
            }
            Err(error) => raise_message(&format!("sh command execution failed: {error}")),
        }
    }
}
