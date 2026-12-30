//! Adapters for builtins used as Lisp values. Direct calls still use their
//! normal lowering. Each adapter takes (environment, list of Lisp arguments).
use crate::errors::{gc_string, raise_message};
use crate::http_cancel::{NativeLoop, native_try};
use crate::lists::{collect_sequence, list_cell, visit_sequence};
use crate::value::{ClosureData, DlispValue};

use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

static SYMBOL_COUNTER: AtomicUsize = AtomicUsize::new(0);

pub fn next_symbol_id() -> usize {
    SYMBOL_COUNTER.fetch_add(1, Ordering::SeqCst)
}

pub fn symbol_count() -> usize {
    SYMBOL_COUNTER.load(Ordering::SeqCst)
}

/// Keep symbols embedded by macro expansion distinct from runtime gensyms.
#[unsafe(no_mangle)]
pub extern "C" fn dlisp_reserve_symbol_ids(count: i64) {
    if let Ok(count) = usize::try_from(count) {
        SYMBOL_COUNTER.fetch_max(count, Ordering::SeqCst);
    }
}

type Ptr = *mut DlispValue;
type Entry = unsafe extern "C" fn(Ptr, Ptr) -> Ptr;

// Use the builtin's own argument error, including on indirect calls.
macro_rules! unary {
    ($name:literal, $handler:ident) => {
        ($name, {
            unsafe extern "C" fn apply(_: Ptr, args: Ptr) -> Ptr {
                unsafe {
                    if let Some((item, tail)) = list_cell(args)
                        && list_cell(tail).is_none()
                    {
                        return crate::$handler(item);
                    }
                    raise_message(concat!($name, " requires exactly 1 argument"))
                }
            }
            apply
        })
    };
}

// Each adapter has the closure ABI (environment, evaluated rest list).
// Validate the list before calling a fixed-arity runtime entry point.
macro_rules! fixed {
    ($name:literal, $handler:path, $error:literal $(, $arg:ident)*) => {
        ($name, {
            unsafe extern "C" fn apply(_: Ptr, args: Ptr) -> Ptr {
                unsafe {
                    $(let Some(($arg, args)) = list_cell(args) else {
                        return raise_message(concat!($name, $error));
                    };)*
                    if list_cell(args).is_some() {
                        return raise_message(concat!($name, $error));
                    }
                    $handler($($arg),*)
                }
            }
            apply
        })
    };
}

macro_rules! variadic {
    ($name:literal, $handler:path) => {
        ($name, {
            unsafe extern "C" fn apply(_: Ptr, args: Ptr) -> Ptr {
                unsafe { $handler(args) }
            }
            apply
        })
    };
}

macro_rules! custom {
    ($name:literal) => {
        custom!($name, dispatch)
    };
    ($name:literal, $handler:ident) => {
        ($name, {
            unsafe extern "C" fn apply(_: Ptr, args: Ptr) -> Ptr {
                unsafe {
                    let values = native_try!(collect_sequence(args)).unwrap_or_default();
                    let result = $handler($name, &values);
                    std::hint::black_box(args);
                    result
                }
            }
            apply
        })
    };
}

pub mod extra;
pub mod method;
use extra::*;

// AOT embeds these indices. Append new entries so a separately built
// runtime never dispatches an existing ID to a different function.
static FUNCTIONS: &[(&str, Entry)] = &[
    ("+", add),
    ("-", subtract),
    ("*", multiply),
    ("str", stringify),
    variadic!("zip", crate::dlisp_zip),
    ("list", list),
    ("vector", vector),
    ("append", append),
    unary!("count", dlisp_vector_count),
    unary!("string-upper", dlisp_string_upper),
    unary!("string-lower", dlisp_string_lower),
    unary!("string-trim", dlisp_string_trim),
    unary!("nil?", dlisp_nil_p),
    unary!("string?", dlisp_string_p),
    unary!("number?", dlisp_number_p),
    unary!("read-file", dlisp_read_file),
    variadic!("read-line", crate::dlisp_read_line),
    variadic!("read-stdin", crate::dlisp_read_stdin),
    variadic!("tcp-listen", crate::dlisp_tcp_listen),
    variadic!("tcp-local-addr", crate::dlisp_tcp_local_addr),
    variadic!("tcp-accept", crate::dlisp_tcp_accept),
    variadic!("tcp-read-line", crate::dlisp_tcp_read_line),
    variadic!("http-negotiate", crate::dlisp_http_negotiate),
    variadic!("http2-next", crate::dlisp_http2_next),
    variadic!("http3-listen", crate::dlisp_http3_listen),
    variadic!("http-settings", crate::dlisp_http_settings),
    variadic!("http-pool", crate::dlisp_http_pool),
    variadic!("http-cancel", crate::dlisp_http_cancel),
    variadic!("http-timeouts", crate::dlisp_http_timeouts),
    variadic!("http-draining", crate::dlisp_http_draining),
    variadic!("http-shutdown", crate::dlisp_http_shutdown),
    variadic!("http-alt-svc", crate::dlisp_http_alt_svc),
    variadic!("https-listen", crate::dlisp_https_listen),
    variadic!("http-stream-open", crate::dlisp_http_stream_open),
    variadic!("websocket-write-part", crate::dlisp_websocket_write_part),
    variadic!("websocket-read-part", crate::dlisp_websocket_read_part),
    variadic!("http-stream-write", crate::dlisp_http_stream_write),
    variadic!("websocket-write", crate::dlisp_websocket_write),
    variadic!("websocket-read", crate::dlisp_websocket_read),
    variadic!("websocket-open", crate::dlisp_websocket_open),
    variadic!("http-body-next", crate::dlisp_http_body_next),
    variadic!("http-body-open", crate::dlisp_http_body_open),
    variadic!("http2-reply", crate::dlisp_http2_reply),
    variadic!("tls-listen", crate::dlisp_tls_listen),
    variadic!("http-read-line", crate::dlisp_http_read_line),
    variadic!("http-read-chunks", crate::dlisp_http_read_chunks),
    variadic!("http-write-chunk", crate::dlisp_http_write_chunk),
    variadic!("tcp-read-bytes", crate::dlisp_tcp_read_bytes),
    variadic!("tcp-write-bytes", crate::dlisp_tcp_write_bytes),
    variadic!("tcp-write", crate::dlisp_tcp_write),
    variadic!("tcp-write-line", crate::dlisp_tcp_write_line),
    variadic!("tcp-close", crate::dlisp_tcp_close),
    variadic!("string-byte-length", crate::dlisp_string_byte_length),
    variadic!("write-file", crate::dlisp_write_file),
    fixed!(
        "cons",
        crate::dlisp_cons,
        " requires exactly 2 arguments",
        x,
        y
    ),
    fixed!(">", crate::dlisp_gt, " requires exactly 2 arguments", x, y),
    fixed!("<", crate::dlisp_lt, " requires exactly 2 arguments", x, y),
    fixed!("=", crate::dlisp_eq, " requires exactly 2 arguments", x, y),
    fixed!(
        "nth",
        crate::dlisp_vector_get,
        " requires exactly 2 arguments",
        x,
        y
    ),
    fixed!("keys", crate::dlisp_keys, " requires 1 argument", x),
    variadic!("vals", crate::dlisp_vals),
    variadic!("contains?", crate::dlisp_contains),
    variadic!("dissoc", crate::dlisp_dissoc),
    variadic!("merge", crate::dlisp_merge),
    variadic!("select-keys", crate::dlisp_select_keys),
    fixed!("%", crate::dlisp_mod, " requires exactly 2 arguments", x, y),
    fixed!(
        ">=",
        crate::dlisp_gte,
        " requires exactly 2 arguments",
        x,
        y
    ),
    fixed!(
        "<=",
        crate::dlisp_lte,
        " requires exactly 2 arguments",
        x,
        y
    ),
    fixed!(
        "/=",
        crate::dlisp_neq,
        " requires exactly 2 arguments",
        x,
        y
    ),
    unary!("string-length", dlisp_string_length),
    unary!("list?", dlisp_list_p),
    unary!("symbol?", dlisp_symbol_p),
    unary!("keyword?", dlisp_keyword_p),
    unary!("map?", dlisp_map_p),
    unary!("vector?", dlisp_vector_p),
    unary!("error?", dlisp_error_p),
    custom!("error-value"),
    fixed!(
        "file-exists?",
        crate::io::dlisp_file_exists,
        " requires exactly 1 argument (path)",
        x
    ),
    fixed!(
        "is-dir?",
        crate::io::dlisp_is_dir,
        " requires exactly 1 argument (path)",
        x
    ),
    fixed!(
        "is-file?",
        crate::io::dlisp_is_file,
        " requires exactly 1 argument (path)",
        x
    ),
    fixed!(
        "list-dir",
        crate::io::dlisp_list_dir,
        " requires exactly 1 argument (path)",
        x
    ),
    fixed!(
        "delete-file",
        crate::io::dlisp_delete_file,
        " requires exactly 1 argument (path)",
        x
    ),
    fixed!("cwd", crate::sys::dlisp_cwd, " requires no arguments"),
    fixed!("args", crate::sys::dlisp_args, " requires no arguments"),
    variadic!("script-args", crate::dlisp_script_args),
    unary!("reverse", dlisp_reverse),
    unary!("flatten", dlisp_flatten),
    unary!("empty?", dlisp_is_empty),
    fixed!(
        "string-split",
        crate::dlisp_string_split,
        " requires exactly 2 arguments (string separator)",
        x,
        y
    ),
    fixed!(
        "string-replace",
        crate::dlisp_string_replace,
        " requires exactly 3 arguments (string from to)",
        x,
        y,
        z
    ),
    unary!("string-trim-left", dlisp_string_trim_left),
    unary!("string-trim-right", dlisp_string_trim_right),
    fixed!(
        "string-starts-with?",
        crate::dlisp_string_starts_with,
        " requires exactly 2 arguments",
        x,
        y
    ),
    fixed!(
        "string-ends-with?",
        crate::dlisp_string_ends_with,
        " requires exactly 2 arguments",
        x,
        y
    ),
    fixed!(
        "string-contains?",
        crate::dlisp_string_contains,
        " requires exactly 2 arguments",
        x,
        y
    ),
    fixed!(
        "string-index-of",
        crate::dlisp_string_index_of,
        " requires exactly 2 arguments",
        x,
        y
    ),
    unary!("string->number", dlisp_string_to_number),
    unary!("number->string", dlisp_number_to_string),
    fixed!(
        "char-at",
        crate::dlisp_char_at,
        " requires exactly 2 arguments (string index)",
        x,
        y
    ),
    custom!("chan"),
    custom!("send"),
    custom!("recv"),
    custom!("try-recv"),
    custom!("close"),
    unary!("channel?", dlisp_channel_p),
    unary!("atom", dlisp_atom_new),
    custom!("deref"),
    custom!("reset!"),
    unary!("atom?", dlisp_atom_p),
    custom!("sleep"),
    custom!("print"),
    unary!("car", dlisp_car),
    unary!("cdr", dlisp_cdr),
    custom!("not"),
    custom!("/"),
    custom!("conj"),
    custom!("hash-map"),
    custom!("assoc"),
    custom!("get"),
    custom!("string-append"),
    custom!("substring"),
    custom!("exit"),
    variadic!("sh", crate::os::dlisp_sh),
    custom!("last"),
    custom!("butlast"),
    custom!("take"),
    custom!("drop"),
    unary!("type-of", dlisp_type_of),
    fixed!(
        "setenv",
        crate::sys::dlisp_setenv,
        " requires exactly 2 arguments (name value)",
        name,
        value
    ),
    fixed!(
        "getenv",
        crate::sys::dlisp_getenv,
        " requires exactly 1 argument (name)",
        name
    ),
    fixed!(
        "set-cwd",
        crate::sys::dlisp_set_cwd,
        " requires exactly 1 argument (path)",
        path
    ),
    custom!("abs"),
    custom!("pow"),
    custom!("max"),
    custom!("min"),
    custom!("sort"),
    custom!("format"),
    custom!("gensym"),
    custom!("print-str"),
    custom!("println"),
    custom!("eprintln"),
    custom!("string-lines", text_call),
    custom!("string-split-whitespace", text_call),
    custom!("string-split-once", text_call),
    custom!("string-strip-prefix", text_call),
    custom!("string-strip-suffix", text_call),
    custom!("path-join", text_call),
    custom!("path-parent", text_call),
    custom!("path-name", text_call),
    custom!("path-stem", text_call),
    custom!("path-extension", text_call),
    custom!("path-absolute?", text_call),
    variadic!("convert-records", crate::dlisp_convert_records),
    custom!("hash-set"),
    custom!("set"),
    custom!("set?"),
    custom!("disj"),
    custom!("set-items"),
    custom!("ref"),
    custom!("ref?"),
    custom!("txn-snapshot"),
    custom!("txn-commit!"),
    custom!("task"),
    custom!("task-timeout"),
    custom!("await"),
    custom!("join"),
    custom!("cancel"),
    custom!("task-status"),
    custom!("task?"),
    custom!("utf8-encode"),
    custom!("utf8-decode"),
    custom!("unix-ms"),
    custom!("monotonic-ms"),
    custom!("deadline-ms"),
    custom!("remaining-ms"),
    custom!("gc-root-count"),
    custom!("http-fetch"),
    custom!("try-send"),
    custom!("send-timeout"),
    custom!("recv-timeout"),
    custom!("select"),
    custom!("chan-count"),
    variadic!("http-format-headers", crate::dlisp_http_format_headers),
    variadic!("tcp-connect", crate::dlisp_tcp_connect),
    custom!("db-open"),
    custom!("db-close"),
    custom!("db-execute"),
    custom!("db-query"),
    custom!("db-transaction"),
    custom!("pmap"),
    ("local-cell", local_cell),
];

const ALIASES: &[(&str, &str)] = &[
    ("first", "car"),
    ("rest", "cdr"),
    ("mod", "%"),
    ("exec", "sh"),
];

pub fn names() -> impl Iterator<Item = &'static str> {
    FUNCTIONS
        .iter()
        .map(|f| f.0)
        .chain(ALIASES.iter().map(|a| a.0))
        .chain(["json-parse", "json-stringify"])
}

pub fn id(name: &str) -> Option<i64> {
    let name = ALIASES.iter().find(|a| a.0 == name).map_or(name, |a| a.1);
    FUNCTIONS
        .iter()
        .position(|(n, _)| *n == name)
        .map(|i| i as i64)
}

pub fn name(closure: &ClosureData) -> Option<&'static str> {
    if let Some(kind) = crate::json::JsonFunction::from_closure(closure) {
        return Some(match kind {
            crate::json::JsonFunction::Parse => "json-parse",
            crate::json::JsonFunction::Stringify => "json-stringify",
        });
    }
    FUNCTIONS
        .iter()
        .find_map(|(name, entry)| (closure.func_ptr == *entry as *const _).then_some(*name))
}

/// The closure has zero fixed parameters and a single rest list. This gives
/// both entries the same ABI and keeps each builtin's map-key identity stable.
#[unsafe(no_mangle)]
pub extern "C" fn dlisp_builtin_function(id: i64) -> *mut DlispValue {
    let Some(&(_, entry)) = FUNCTIONS.get(id as usize) else {
        return raise_message("Unknown builtin function");
    };
    unsafe {
        crate::dlisp_make_compiled_closure(
            std::ptr::null_mut(),
            entry as *const _,
            0,
            std::ptr::null(),
            entry as *const _,
            0,
            true,
        )
    }
}

// The compiled cell is a rest-list closure. Its environment is the
// traced handle, giving every invocation of the constructor a distinct key.
unsafe extern "C" fn local_cell(_: Ptr, args: Ptr) -> Ptr {
    unsafe {
        let Some((initial, tail)) = list_cell(args) else {
            return raise_message("local-cell requires exactly 1 argument");
        };
        if list_cell(tail).is_some() {
            return raise_message("local-cell requires exactly 1 argument");
        }
        // Match a JIT shared capture: one independently traced atomic word.
        let slot = crate::gc::dlisp_gc_malloc(size_of::<AtomicPtr<DlispValue>>())
            .cast::<AtomicPtr<DlispValue>>();
        if slot.is_null() {
            std::alloc::handle_alloc_error(std::alloc::Layout::new::<AtomicPtr<DlispValue>>());
        }
        slot.write(AtomicPtr::new(initial));
        let entry = access_cell as *const _;
        crate::dlisp_make_compiled_closure(slot.cast(), entry, 0, std::ptr::null(), entry, 0, true)
    }
}

/// Only the cell constructor gives this entry a traced one-word environment.
pub fn local_cell_slot(closure: &ClosureData) -> Option<*mut AtomicPtr<DlispValue>> {
    (closure.func_ptr == access_cell as *const _ && !closure.env.is_null())
        .then_some(closure.env.cast())
}

unsafe extern "C" fn access_cell(cell: Ptr, args: Ptr) -> Ptr {
    unsafe {
        let slot = &*cell.cast::<AtomicPtr<DlispValue>>();
        match list_cell(args) {
            None => {
                let value = slot.load(Ordering::Acquire);
                if (*value).type_ == crate::gc::TraceMarker::TAG {
                    return raise_message("local cell requires the interpreter");
                }
                value
            }
            Some((value, tail)) if list_cell(tail).is_none() => {
                slot.store(value, Ordering::Release);
                value
            }
            _ => raise_message("local cell expects zero or one argument"),
        }
    }
}

unsafe fn fold(mut args: Ptr, mut acc: Ptr, op: unsafe extern "C" fn(Ptr, Ptr) -> Ptr) -> Ptr {
    unsafe {
        while let Some((x, tail)) = list_cell(args) {
            acc = op(acc, x);
            if acc == crate::dlisp_throw_sentinel() {
                return acc;
            }
            args = tail;
        }
        acc
    }
}

/// Only the original rest-list adapter may bypass callback dispatch.
pub(crate) fn is_builtin_add(closure: &ClosureData) -> bool {
    closure.func_ptr == add as *const _
        && closure.apply_ptr == closure.func_ptr
        && closure.env.is_null()
        && closure.fixed_arity == 0
        && closure.has_rest
}

unsafe extern "C" fn add(_: Ptr, args: Ptr) -> Ptr {
    unsafe { fold(args, crate::dlisp_make_int(0), crate::dlisp_add) }
}

unsafe extern "C" fn multiply(_: Ptr, args: Ptr) -> Ptr {
    unsafe { fold(args, crate::dlisp_make_int(1), crate::dlisp_mul) }
}

unsafe extern "C" fn subtract(_: Ptr, args: Ptr) -> Ptr {
    unsafe {
        let Some((first, rest)) = list_cell(args) else {
            return raise_message("Expected at least one argument");
        };
        if list_cell(rest).is_none() {
            return crate::dlisp_mul(crate::dlisp_make_int(-1), first);
        }
        fold(rest, first, crate::dlisp_sub)
    }
}

unsafe extern "C" fn stringify(_: Ptr, mut args: Ptr) -> Ptr {
    let mut result = String::new();
    unsafe {
        while let Some((x, tail)) = list_cell(args) {
            result.push_str(&crate::print::format_lisp_value(x));
            args = tail;
        }
    }
    gc_string(&result)
}

unsafe extern "C" fn list(_: Ptr, args: Ptr) -> Ptr {
    if unsafe { list_cell(args) }.is_none() {
        crate::dlisp_make_empty_list()
    } else {
        args
    }
}

unsafe extern "C" fn vector(_: Ptr, args: Ptr) -> Ptr {
    unsafe {
        let items = native_try!(collect_sequence(args)).unwrap_or_default();
        let result = crate::higher_order::build_collection(true, &items);
        std::hint::black_box(args);
        result
    }
}

unsafe extern "C" fn append(_: Ptr, args: Ptr) -> Ptr {
    unsafe {
        let mut items = Vec::new();
        let mut tail = args;
        let mut ticks = NativeLoop::default();
        while let Some((value, rest)) = list_cell(tail) {
            if !native_try!(visit_sequence(value, &mut ticks, |item, _| {
                items.push(item);
                Ok(())
            })) {
                return raise_message("append requires lists or vectors");
            }
            tail = rest;
        }
        let result = crate::lists::build_list(&items);
        std::hint::black_box(args);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::id;

    #[test]
    fn new_builtins_preserve_indices_embedded_in_aot_function_values() {
        for (name, expected) in [
            ("write-file", 53),
            ("cons", 54),
            (">", 55),
            ("<", 56),
            ("list-dir", 80),
            ("delete-file", 81),
            ("path-absolute?", 151),
            ("convert-records", 152),
            ("hash-set", 153),
            ("txn-commit!", 161),
            ("http-fetch", 176),
            ("tcp-connect", 183),
        ] {
            assert_eq!(id(name), Some(expected), "{name}");
        }
    }
}
