pub(crate) mod atomic;
use crate::errors::{gc_string, raise_message};
use crate::http_cancel::{NativeLoop, native_try};
use crate::lists::list_to_vec;
use crate::value::{DlispValue, ValueType};
use crate::{dlisp_make_bool, dlisp_make_nil};
#[cfg(unix)]
pub(crate) use atomic::startup;
use std::ffi::CStr;
use std::fs;
use std::io::{self, ErrorKind, Read};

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
    dlisp_make_bool(native_try!(file_predicate("file-exists?", path)))
}

pub fn file_predicate(name: &'static str, path: String) -> Result<bool, String> {
    crate::native::run(move || match fs::metadata(path) {
        Ok(metadata) => Ok(match name {
            "is-dir?" => metadata.is_dir(),
            "is-file?" => metadata.is_file(),
            _ => true,
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("{name} error: {error}")),
    })
}

unsafe fn metadata_predicate(val: *mut DlispValue, directory: bool) -> *mut DlispValue {
    let name = if directory { "is-dir?" } else { "is-file?" };
    let path = match unsafe { path_arg(val, &format!("{name} argument must be a string (path)")) } {
        Ok(path) => path,
        Err(error) => return error,
    };
    dlisp_make_bool(native_try!(file_predicate(name, path)))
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
    let files = native_try!(list_dir(path));
    if files.is_empty() {
        return crate::dlisp_make_empty_list();
    }
    let mut list = dlisp_make_nil();
    let mut ticks = NativeLoop::default();
    for file in files.into_iter().rev() {
        native_try!(ticks.step());
        list = unsafe { crate::dlisp_make_cons(gc_string(&file), list) };
    }
    list
}

pub fn list_dir(path: String) -> Result<Vec<String>, String> {
    crate::native::run(move || {
        let entries =
            fs::read_dir(&path).map_err(|e| format!("list-dir error for path '{path}': {e}"))?;
        let mut files = Vec::new();
        let mut ticks = NativeLoop::default();
        for entry in entries {
            ticks.step()?;
            let entry = entry.map_err(|e| format!("list-dir error reading entry: {e}"))?;
            if let Ok(name) = entry.file_name().into_string() {
                files.push(name);
            }
        }
        Ok(files)
    })
}

/// # Safety
/// `val` must be null or a valid value pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_delete_file(val: *mut DlispValue) -> *mut DlispValue {
    let path = match unsafe { path_arg(val, "delete-file argument must be a string (path)") } {
        Ok(path) => path,
        Err(error) => return error,
    };
    dlisp_make_bool(native_try!(delete_file(path)))
}

pub fn delete_file(path: String) -> Result<bool, String> {
    let probe = path.clone();
    let metadata = crate::native::run(move || Ok(fs::metadata(probe)))?;
    let metadata = match metadata {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("delete-file error: {error}")),
    };
    // Never let a detached metadata job perform a delayed deletion.
    crate::http_cancel::check()?;
    let result = if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result
        .map(|_| true)
        .map_err(|e| format!("delete-file error: {e}"))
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

#[cfg(unix)]
fn wait_readable(file: &impl std::os::fd::AsRawFd, op: &str) -> Result<(), String> {
    let Some(request) = crate::http_cancel::current() else {
        return Ok(());
    };
    let mut fd = libc::pollfd {
        fd: file.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        if request.cancelled() {
            return Err(crate::http_cancel::CANCELLED.into());
        }
        // SAFETY: one live descriptor borrowed for the duration of poll.
        let ready = unsafe { libc::poll(&mut fd, 1, crate::http_cancel::STEP.as_millis() as i32) };
        if ready > 0 {
            return crate::http_cancel::check();
        }
        if ready < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != ErrorKind::Interrupted {
                return Err(format!("{op} error: {e}"));
            }
        }
    }
}

pub(crate) const BLOCK: usize = 64 * 1024;

pub fn read_file(path: &str) -> Result<Option<String>, String> {
    crate::http_cancel::check()?;
    let path = path.to_owned();
    crate::native::run(move || read_contents(&path))
}

pub(crate) struct FileReader {
    file: fs::File,
    #[cfg(unix)]
    poll: bool,
}

impl FileReader {
    pub(crate) fn open(path: &str) -> io::Result<Self> {
        let mut options = fs::File::options();
        options.read(true);
        #[cfg(unix)]
        if crate::http_cancel::current().is_some() {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = options.open(path)?;
        #[cfg(unix)]
        let poll = {
            use std::os::unix::fs::FileTypeExt;
            crate::http_cancel::current().is_some() && file.metadata()?.file_type().is_fifo()
        };
        Ok(Self {
            file,
            #[cfg(unix)]
            poll,
        })
    }
}

impl Read for FileReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            crate::http_cancel::check().map_err(io::Error::other)?;
            #[cfg(unix)]
            if self.poll {
                wait_readable(&self.file, "read-file").map_err(io::Error::other)?;
            }
            match self.file.read(buf) {
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                #[cfg(unix)]
                Err(e) if self.poll && e.kind() == ErrorKind::WouldBlock => continue,
                result => return result,
            }
        }
    }
}

fn read_contents(path: &str) -> Result<Option<String>, String> {
    let mut file = match FileReader::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("read-file error: {error}")),
    };
    let mut bytes = Vec::new();
    let mut block = vec![0; BLOCK];
    loop {
        let n = file
            .read(&mut block)
            .map_err(|e| format!("read-file error: {e}"))?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&block[..n]);
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| "read-file error: stream did not contain valid UTF-8")?;
    if text.contains('\0') {
        return Err("read-file result contains NUL".into());
    }
    Ok(Some(text))
}

pub fn write_file(path: &str, content: &str) -> Result<(), String> {
    // FIFOs and character devices have stream semantics outside requests.
    // Never create or truncate here, even if the path changes after lstat.
    #[cfg(unix)]
    if crate::http_cancel::current().is_none() && !atomic::trust::enabled() {
        use std::io::Write;
        use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
        let stream = |m: &fs::Metadata| m.file_type().is_fifo() || m.file_type().is_char_device();
        if fs::symlink_metadata(path).as_ref().is_ok_and(stream) {
            let mut file = fs::File::options()
                .write(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)
                .map_err(atomic::error)?;
            if !stream(&file.metadata().map_err(atomic::error)?) {
                return Err("write-file error: changed stream".into());
            }
            return file.write_all(content.as_bytes()).map_err(atomic::error);
        }
    }
    atomic::write(path.to_owned(), content.to_owned())
}

// Serialize readers, including the cancellation-aware wait for stdin.
// Keep partial input and read-ahead available to the next call.
type Pending = tokio::sync::Mutex<std::collections::VecDeque<u8>>;
static INPUT: Pending = Pending::const_new(std::collections::VecDeque::new());

fn input(line: bool) -> Result<String, String> {
    let mut stdin = io::stdin();
    input_with(&INPUT, line, move |block| {
        #[cfg(unix)]
        wait_readable(&stdin, if line { "read-line" } else { "read-stdin" })
            .map_err(io::Error::other)?;
        stdin.read(block)
    })
}

fn input_with(
    input: &'static Pending,
    line: bool,
    mut read: impl FnMut(&mut [u8]) -> io::Result<usize> + Send + 'static,
) -> Result<String, String> {
    let op = if line { "read-line" } else { "read-stdin" };
    let mut pending = loop {
        crate::http_cancel::check()?;
        if let Ok(lock) = input.try_lock() {
            break lock;
        }
        std::thread::sleep(crate::http_cancel::STEP);
    };
    // A redirected file may block even after poll. Only the caller may
    // consume data, including when the OS finishes a read after cancellation.
    let (mut pending, end) = crate::native::run(move || {
        let mut block = vec![0; BLOCK];
        let mut start = 0;
        let end = loop {
            if line && let Some(i) = pending.range(start..).position(|b| *b == b'\n') {
                break start + i + 1;
            }
            start = pending.len();
            crate::http_cancel::check()?;
            match read(&mut block) {
                Ok(0) => break pending.len(),
                Ok(n) => pending.extend(&block[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("{op} error: {e}")),
            }
        };
        Ok((pending, end))
    })?;
    crate::http_cancel::check()?;
    let bytes = pending.drain(..end).collect();
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("{op} error: stream did not contain valid UTF-8"))?;
    if text.contains('\0') {
        return Err(format!("{op} result contains NUL"));
    }
    Ok(text)
}

pub fn read_line() -> Result<Option<String>, String> {
    let mut line = input(true)?;
    if line.is_empty() {
        return Ok(None);
    }
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    Ok(Some(line))
}

pub fn read_stdin() -> Result<String, String> {
    input(false)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_cancel::{self, CANCELLED, Request, Source};
    use crate::http_server::Server;
    use std::sync::mpsc;
    use std::time::Duration;
    use tokio::sync::watch;

    #[test]
    fn delayed_stdin_read_preserves_late_bytes() {
        static TEST_INPUT: Pending = Pending::const_new(std::collections::VecDeque::new());
        let (guard, stream) = watch::channel(Server::new());
        let mut guard = Some(guard);
        let (tx, rx) = mpsc::channel();
        http_cancel::enter(-12, -12, Request::new(Source::Stream(stream)));
        let result = input_with(&TEST_INPUT, true, move |buf| {
            drop(guard.take());
            rx.recv_timeout(Duration::from_secs(3)).unwrap();
            buf[..2].copy_from_slice(b"x\n");
            Ok(2)
        });
        http_cancel::leave(-12);
        assert_eq!(result.unwrap_err(), CANCELLED);
        tx.send(()).unwrap();
        assert_eq!(
            input_with(&TEST_INPUT, true, |_| panic!("unexpected read")).unwrap(),
            "x\n"
        );
    }
}
