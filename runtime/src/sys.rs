use crate::errors::{gc_string, raise_message};
use crate::lists::list_to_vec;
use crate::value::{DlispValue, ValueType};
use crate::{dlisp_make_bool, dlisp_make_nil};
use std::ffi::{CStr, OsString};
use std::sync::{Mutex, Once, OnceLock, mpsc};
use std::time::{Duration, Instant};

static SCRIPT_ARGS: OnceLock<Result<Vec<String>, &'static str>> = OnceLock::new();
static SCRIPT_EXIT_HOOK: OnceLock<ScriptExitHook> = OnceLock::new();
const EXIT_DIAGNOSTIC_TIMEOUT: Duration = Duration::from_millis(50);

struct ScriptExitHook {
    once: Once,
    callback: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// Installs a process-wide diagnostic to run before script exit.
/// The callback must not exit the process or call the hook recursively.
#[doc(hidden)]
pub fn register_script_exit_hook(callback: impl FnOnce() + Send + 'static) {
    SCRIPT_EXIT_HOOK.get_or_init(|| ScriptExitHook {
        once: Once::new(),
        callback: Mutex::new(Some(Box::new(callback))),
    });
}

/// Runs the exit diagnostic once, including when a compiled task exits.
#[doc(hidden)]
pub fn run_script_exit_hook() {
    if let Some(hook) = SCRIPT_EXIT_HOOK.get() {
        hook.once.call_once(|| {
            let callback = hook.callback.lock().ok().and_then(|mut slot| slot.take());
            if let Some(callback) = callback {
                // Never unwind through the compiled exit FFI.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback));
            }
        });
    }
}

#[doc(hidden)]
pub fn exit_script(code: i32) -> ! {
    let deadline = Instant::now() + EXIT_DIAGNOSTIC_TIMEOUT;
    if SCRIPT_EXIT_HOOK
        .get()
        .is_some_and(|hook| !hook.once.is_completed())
    {
        // Keep exit independent of a blocked stderr, even if a different
        // thread is already writing the report through the same hook.
        let (finished, completion) = mpsc::channel();
        if std::thread::Builder::new()
            .spawn(move || {
                run_script_exit_hook();
                let _ = finished.send(());
            })
            .is_ok()
        {
            let _ = completion.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        }
    }
    std::process::exit(crate::telemetry::flush_until(code, deadline))
}

/// The caller already reported the error. Do not run the JIT explanation
/// hook again, in particular when emitting machine-readable diagnostics.
#[doc(hidden)]
pub fn exit_failure() -> ! {
    let deadline = Instant::now() + EXIT_DIAGNOSTIC_TIMEOUT;
    std::process::exit(crate::telemetry::flush_until(1, deadline))
}

/// Initializes the application arguments once, before a script starts.
pub fn init_script_args(args: impl IntoIterator<Item = OsString>) {
    SCRIPT_ARGS.get_or_init(|| {
        #[cfg(unix)]
        crate::io::startup();
        args.into_iter()
            .map(|arg| {
                arg.into_string()
                    .map_err(|_| "script-args requires valid UTF-8 arguments")
            })
            .collect()
    });
}

/// Retrieves the application arguments. REPL and embedded evaluations
/// without initialization see an empty list.
pub fn script_args() -> Result<&'static [String], &'static str> {
    SCRIPT_ARGS
        .get()
        .map_or(Ok(&[]), |args| args.as_deref().map_err(|&error| error))
}

/// Validate before calling set_var, which panics on malformed input.
pub fn validate_setenv(name: &str, value: &str) -> Result<(), &'static str> {
    if name.is_empty() || name.contains(['=', '\0']) {
        return Err("invalid environment variable name");
    }
    if value.contains('\0') {
        return Err("invalid environment variable value");
    }
    Ok(())
}

/// Unlike args(), args_os() lets Lisp catch an encoding error.
pub fn process_args() -> Result<Vec<String>, &'static str> {
    std::env::args_os()
        .map(|arg| {
            arg.into_string()
                .map_err(|_| "args requires valid UTF-8 arguments")
        })
        .collect()
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_getenv(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if val.is_null() || (*val).type_ != ValueType::String {
            return raise_message("getenv argument must be a string");
        }
        let c_str = CStr::from_ptr((*val).payload.str_val);
        let name = c_str.to_string_lossy().to_string();

        match std::env::var(&name) {
            Ok(value) => gc_string(&value),
            Err(_) => dlisp_make_nil(),
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_setenv(
    name_val: *mut DlispValue,
    value_val: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        if name_val.is_null() || (*name_val).type_ != ValueType::String {
            return raise_message("setenv first argument must be a string");
        }
        if value_val.is_null() || (*value_val).type_ != ValueType::String {
            return raise_message("setenv second argument must be a string");
        }
        let c_name = CStr::from_ptr((*name_val).payload.str_val);
        let name = c_name.to_string_lossy().to_string();
        let c_value = CStr::from_ptr((*value_val).payload.str_val);
        let value = c_value.to_string_lossy().to_string();

        if let Err(message) = validate_setenv(&name, &value) {
            return raise_message(message);
        }
        // SAFETY: setenv is unsafe in multi-threaded contexts, but
        // we maintain the same pattern as the interpreter builtins.
        std::env::set_var(&name, &value);
        dlisp_make_bool(true)
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_cwd() -> *mut DlispValue {
    match std::env::current_dir() {
        Ok(path) => gc_string(&path.to_string_lossy()),
        Err(e) => raise_message(&format!("cwd error: {e}")),
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_set_cwd(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if val.is_null() || (*val).type_ != ValueType::String {
            return raise_message("set-cwd argument must be a string");
        }
        let c_str = CStr::from_ptr((*val).payload.str_val);
        let path = c_str.to_string_lossy().to_string();

        match std::env::set_current_dir(&path) {
            Ok(_) => dlisp_make_bool(true),
            Err(e) => raise_message(&format!("set-cwd error: {e}")),
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_args() -> *mut DlispValue {
    unsafe {
        let args = match process_args() {
            Ok(args) => args,
            Err(message) => return raise_message(message),
        };
        let mut list = dlisp_make_nil();
        for arg in args.into_iter().rev() {
            let lisp_str = gc_string(&arg);
            list = crate::dlisp_make_cons(lisp_str, list);
        }
        list
    }
}

/// # Safety
/// `args` must be null or point to a valid argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_script_args(args: *mut DlispValue) -> *mut DlispValue {
    if !unsafe { list_to_vec(args) }.is_some_and(|args| args.is_empty()) {
        return raise_message("script-args requires no arguments");
    }
    let args = match script_args() {
        Ok(args) => args,
        Err(error) => return raise_message(error),
    };
    if args.is_empty() {
        return crate::dlisp_make_empty_list();
    }
    let mut list = dlisp_make_nil();
    for arg in args.iter().rev() {
        list = unsafe { crate::dlisp_make_cons(gc_string(arg), list) };
    }
    list
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_exit(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if val.is_null() || (*val).type_ != ValueType::Int {
            return raise_message("exit argument must be an integer");
        }
        exit_script((*val).payload.int_val as i32);
    }
}
