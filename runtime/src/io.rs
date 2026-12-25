use crate::errors::{gc_string, raise_message};
use crate::http_cancel::{NativeLoop, native_try};
use crate::lists::list_to_vec;
use crate::value::{DlispValue, ValueType};
use crate::{dlisp_make_bool, dlisp_make_nil};
use std::ffi::CStr;
use std::fs;
use std::io::{self, BufRead, ErrorKind, Read, Write};

unsafe fn path_arg(val: *mut DlispValue, message: &str) -> Result<String, *mut DlispValue> {
    unsafe {
        if val.is_null() || (*val).type_ != ValueType::String {
            return Err(raise_message(message));
        }
        Ok(CStr::from_ptr((*val).payload.str_val)
            .to_string_lossy()
            .into_owned())
    }
}

/// # Safety
/// `val` must be null or a valid value pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_file_exists(val: *mut DlispValue) -> *mut DlispValue {
    let path = match unsafe { path_arg(val, "file-exists? argument must be a string (path)") } {
        Ok(path) => path,
        Err(error) => return error,
    };
    match fs::exists(path) {
        Ok(exists) => dlisp_make_bool(exists),
        Err(error) => raise_message(&format!("file-exists? error: {error}")),
    }
}

unsafe fn metadata_predicate(val: *mut DlispValue, directory: bool) -> *mut DlispValue {
    let name = if directory { "is-dir?" } else { "is-file?" };
    let path = match unsafe { path_arg(val, &format!("{name} argument must be a string (path)")) } {
        Ok(path) => path,
        Err(error) => return error,
    };
    match fs::metadata(path) {
        Ok(metadata) => dlisp_make_bool(if directory {
            metadata.is_dir()
        } else {
            metadata.is_file()
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => dlisp_make_bool(false),
        Err(error) => raise_message(&format!("{name} error: {error}")),
    }
}

/// # Safety
/// `val` must be null or a valid value pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_is_dir(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { metadata_predicate(val, true) }
}

/// # Safety
/// `val` must be null or a valid value pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_is_file(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { metadata_predicate(val, false) }
}

/// # Safety
/// `val` must be null or a valid value pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_list_dir(val: *mut DlispValue) -> *mut DlispValue {
    let path = match unsafe { path_arg(val, "list-dir argument must be a string (path)") } {
        Ok(path) => path,
        Err(error) => return error,
    };
    let entries = match fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) => return raise_message(&format!("list-dir error for path '{path}': {error}")),
    };
    let mut files = Vec::new();
    let mut ticks = NativeLoop::default();
    for entry in entries {
        native_try!(ticks.step());
        match entry {
            Ok(entry) => {
                if let Ok(name) = entry.file_name().into_string() {
                    files.push(name);
                }
            }
            Err(error) => return raise_message(&format!("list-dir error reading entry: {error}")),
        }
    }
    let mut list = dlisp_make_nil();
    let mut ticks = NativeLoop::default();
    for file in files.into_iter().rev() {
        native_try!(ticks.step());
        list = unsafe { crate::dlisp_make_cons(gc_string(&file), list) };
    }
    list
}

/// # Safety
/// `val` must be null or a valid value pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_delete_file(val: *mut DlispValue) -> *mut DlispValue {
    let path = match unsafe { path_arg(val, "delete-file argument must be a string (path)") } {
        Ok(path) => path,
        Err(error) => return error,
    };
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return dlisp_make_bool(false),
        Err(error) => return raise_message(&format!("delete-file error: {error}")),
    };
    let result = if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Ok(()) => dlisp_make_bool(true),
        Err(error) => raise_message(&format!("delete-file error: {error}")),
    }
}

/// # Safety
/// `val` must be null or a valid value pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_read_file(val: *mut DlispValue) -> *mut DlispValue {
    let path = match unsafe { path_arg(val, "read-file requires a string argument") } {
        Ok(path) => path,
        Err(error) => return error,
    };
    match read_file(&path) {
        Ok(Some(content)) => gc_string(&content),
        Ok(None) => dlisp_make_nil(),
        Err(error) => raise_message(&error),
    }
}

const BLOCK: usize = 64 * 1024;

pub fn read_file(path: &str) -> Result<Option<String>, String> {
    crate::http_cancel::check()?;
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("read-file error: {error}")),
    };
    let mut bytes = Vec::new();
    loop {
        crate::http_cancel::check()?;
        let n = (&mut file)
            .take(BLOCK as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("read-file error: {error}"))?;
        if n < BLOCK {
            break;
        }
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| "read-file error: stream did not contain valid UTF-8")?;
    if text.contains('\0') {
        return Err("read-file result contains NUL".into());
    }
    Ok(Some(text))
}

pub fn write_file(path: &str, content: &str) -> Result<(), String> {
    crate::http_cancel::check()?;
    let mut file = fs::File::create(path).map_err(|error| format!("write-file error: {error}"))?;
    for block in content.as_bytes().chunks(BLOCK) {
        crate::http_cancel::check()?;
        file.write_all(block)
            .map_err(|error| format!("write-file error: {error}"))?;
    }
    Ok(())
}

/// Reads one line from the process's shared stdin buffer.
pub fn read_line() -> Result<Option<String>, String> {
    let line = io::stdin()
        .lock()
        .lines()
        .next()
        .transpose()
        .map_err(|error| format!("read-line error: {error}"))?;
    if line.as_ref().is_some_and(|line| line.contains('\0')) {
        return Err("read-line result contains NUL".to_string());
    }
    Ok(line)
}

/// Reads the rest of the same stdin buffer, preserving line endings.
pub fn read_stdin() -> Result<String, String> {
    let mut content = String::new();
    io::stdin()
        .lock()
        .read_to_string(&mut content)
        .map_err(|error| format!("read-stdin error: {error}"))?;
    if content.contains('\0') {
        return Err("read-stdin result contains NUL".to_string());
    }
    Ok(content)
}

/// # Safety
/// `args` must be null or point to a valid argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_read_line(args: *mut DlispValue) -> *mut DlispValue {
    if !unsafe { list_to_vec(args) }.is_some_and(|args| args.is_empty()) {
        return raise_message("read-line requires no arguments");
    }
    match read_line() {
        Ok(Some(line)) => gc_string(&line),
        Ok(None) => dlisp_make_nil(),
        Err(error) => raise_message(&error),
    }
}

/// # Safety
/// `args` must be null or point to a valid argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_read_stdin(args: *mut DlispValue) -> *mut DlispValue {
    if !unsafe { list_to_vec(args) }.is_some_and(|args| args.is_empty()) {
        return raise_message("read-stdin requires no arguments");
    }
    match read_stdin() {
        Ok(content) => gc_string(&content),
        Err(error) => raise_message(&error),
    }
}

/// # Safety
/// `args` must be null or point to a valid argument list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_write_file(args: *mut DlispValue) -> *mut DlispValue {
    let args = unsafe { list_to_vec(args) }.unwrap_or_default();
    let &[path, content] = args.as_slice() else {
        return raise_message("write-file requires exactly 2 arguments (path content)");
    };
    let path = match unsafe { path_arg(path, "write-file first argument must be a string (path)") }
    {
        Ok(path) => path,
        Err(error) => return error,
    };
    let content = match unsafe {
        path_arg(
            content,
            "write-file second argument must be a string (content)",
        )
    } {
        Ok(content) => content,
        Err(error) => return error,
    };
    match write_file(&path, &content) {
        Ok(()) => dlisp_make_bool(true),
        Err(error) => raise_message(&error),
    }
}
