use crate::ast::Value;
use crate::environment::Environment;

pub mod add;
mod client;
pub mod cmp;
pub mod concurrency;
mod db;
pub mod div;
pub mod eq;
pub mod error_ops;
pub mod gt;
pub mod io;
pub(crate) mod jobs;
pub(crate) mod json;
pub mod list;
pub mod list_ops;
pub mod lt;
pub mod macro_ops;
pub mod map;
pub mod math;
pub mod mul;
mod net;
pub mod os;
pub mod print;
mod services;
pub mod sleep;
pub mod string_ops;
pub mod sub;
pub mod sys;
mod text;
pub mod type_ops;
pub mod vector;

type Native = fn(&[Value]) -> futures::future::LocalBoxFuture<'static, Result<Value, String>>;

// Derive the original bindings from install once. Keep only function pointers
// here, since a general Value can hold a thread-local Lisp environment.
pub(crate) static TRACKED_COMPILED_BUILTINS: std::sync::LazyLock<Vec<(&'static str, Native)>> =
    std::sync::LazyLock::new(|| {
        let mut env = Environment::new(None);
        install(&mut env);
        dlisp_runtime::builtin_values::names()
            .map(|name| {
                let Some(Value::NativeFunc(f)) = env.get(name) else {
                    panic!("missing builtin {name}");
                };
                (name, f)
            })
            .collect()
    });

/// Registers every builtin function into `env` under its source-level name.
///
/// The set of names bound here is the authoritative language surface for
/// builtins; language docs must stay in sync with it.
pub fn install(env: &mut Environment) {
    env.set("db-open".to_string(), Value::NativeFunc(db::open));
    env.set("db-close".to_string(), Value::NativeFunc(db::close));
    env.set("db-execute".to_string(), Value::NativeFunc(db::execute));
    env.set("db-query".to_string(), Value::NativeFunc(db::query));
    env.set(
        "db-transaction".to_string(),
        Value::NativeFunc(db::transaction),
    );
    env.set("pmap".to_string(), Value::NativeFunc(jobs::pmap));
    env.set("task".to_string(), Value::NativeFunc(jobs::task));
    env.set(
        "task-timeout".to_string(),
        Value::NativeFunc(jobs::task_timeout),
    );
    env.set("await".to_string(), Value::NativeFunc(jobs::await_job));
    env.set("join".to_string(), Value::NativeFunc(jobs::join));
    env.set("cancel".to_string(), Value::NativeFunc(jobs::cancel));
    env.set(
        "task-status".to_string(),
        Value::NativeFunc(jobs::task_status),
    );
    env.set("task?".to_string(), Value::NativeFunc(jobs::task_p));
    env.set(
        "utf8-encode".to_string(),
        Value::NativeFunc(services::utf8_encode),
    );
    env.set(
        "utf8-decode".to_string(),
        Value::NativeFunc(services::utf8_decode),
    );
    env.set("unix-ms".to_string(), Value::NativeFunc(services::unix_ms));
    env.set(
        "monotonic-ms".to_string(),
        Value::NativeFunc(services::monotonic_ms),
    );
    env.set(
        "deadline-ms".to_string(),
        Value::NativeFunc(services::deadline_ms),
    );
    env.set(
        "remaining-ms".to_string(),
        Value::NativeFunc(services::remaining_ms),
    );
    env.set(
        "gc-root-count".to_string(),
        Value::NativeFunc(services::gc_root_count),
    );
    env.set(
        "http-fetch".to_string(),
        Value::NativeFunc(client::http_fetch),
    );
    env.set(
        "try-send".to_string(),
        Value::NativeFunc(concurrency::try_send),
    );
    env.set(
        "send-timeout".to_string(),
        Value::NativeFunc(concurrency::send_timeout),
    );
    env.set(
        "recv-timeout".to_string(),
        Value::NativeFunc(concurrency::recv_timeout),
    );
    env.set("select".to_string(), Value::NativeFunc(concurrency::select));
    env.set(
        "chan-count".to_string(),
        Value::NativeFunc(concurrency::chan_count),
    );
    env.set(
        "http-format-headers".to_string(),
        Value::NativeFunc(net::http_format_headers),
    );
    env.set(
        "tcp-connect".to_string(),
        Value::NativeFunc(net::tcp_connect),
    );
    // Arithmetic
    env.set("+".to_string(), Value::NativeFunc(add::add));
    env.set("-".to_string(), Value::NativeFunc(sub::sub));
    env.set("*".to_string(), Value::NativeFunc(mul::mul));
    env.set("/".to_string(), Value::NativeFunc(div::div));
    env.set("%".to_string(), Value::NativeFunc(div::modulo));
    env.set("mod".to_string(), Value::NativeFunc(div::modulo));

    // Comparison
    env.set(">".to_string(), Value::NativeFunc(gt::gt));
    env.set("<".to_string(), Value::NativeFunc(lt::lt));
    env.set("=".to_string(), Value::NativeFunc(eq::eq));
    env.set(">=".to_string(), Value::NativeFunc(cmp::gte));
    env.set("<=".to_string(), Value::NativeFunc(cmp::lte));
    env.set("/=".to_string(), Value::NativeFunc(cmp::neq));
    env.set("max".to_string(), Value::NativeFunc(cmp::max));
    env.set("min".to_string(), Value::NativeFunc(cmp::min));
    env.set("abs".to_string(), Value::NativeFunc(math::abs));
    env.set("pow".to_string(), Value::NativeFunc(math::pow));

    // I/O
    env.set("print".to_string(), Value::NativeFunc(print::print));
    env.set("println".to_string(), Value::NativeFunc(print::println_fn));
    env.set(
        "print-str".to_string(),
        Value::NativeFunc(print::print_str_fn),
    );
    env.set(
        "eprintln".to_string(),
        Value::NativeFunc(print::eprintln_fn),
    );
    env.set("format".to_string(), Value::NativeFunc(print::format_str));
    env.set("sleep".to_string(), Value::NativeFunc(sleep::sleep_fn));
    env.set("read-line".to_string(), Value::NativeFunc(io::read_line));
    env.set("read-stdin".to_string(), Value::NativeFunc(io::read_stdin));
    env.set("read-file".to_string(), Value::NativeFunc(io::read_file));
    env.set("tcp-listen".to_string(), Value::NativeFunc(net::tcp_listen));
    env.set(
        "tcp-local-addr".to_string(),
        Value::NativeFunc(net::tcp_local_addr),
    );
    env.set("tcp-accept".to_string(), Value::NativeFunc(net::tcp_accept));
    env.set(
        "tcp-read-line".to_string(),
        Value::NativeFunc(net::tcp_read_line),
    );
    env.set(
        "http-negotiate".to_string(),
        Value::NativeFunc(net::http_negotiate),
    );
    env.set("http2-next".to_string(), Value::NativeFunc(net::http2_next));
    env.set(
        "http3-listen".to_string(),
        Value::NativeFunc(net::http3_listen),
    );
    env.set(
        "http-settings".to_string(),
        Value::NativeFunc(net::http_settings),
    );
    env.set("http-pool".to_string(), Value::NativeFunc(net::http_pool));
    env.set(
        "http-cancel".to_string(),
        Value::NativeFunc(net::http_cancel),
    );
    env.set(
        "http-timeouts".to_string(),
        Value::NativeFunc(net::http_timeouts),
    );
    env.set(
        "http-draining".to_string(),
        Value::NativeFunc(net::http_draining),
    );
    env.set(
        "http-shutdown".to_string(),
        Value::NativeFunc(net::http_shutdown),
    );
    env.set(
        "http-alt-svc".to_string(),
        Value::NativeFunc(net::http_alt_svc),
    );
    env.set(
        "https-listen".to_string(),
        Value::NativeFunc(net::https_listen),
    );
    env.set(
        "http-stream-open".to_string(),
        Value::NativeFunc(net::http_stream_open),
    );
    env.set(
        "websocket-write-part".to_string(),
        Value::NativeFunc(net::websocket_write_part),
    );
    env.set(
        "websocket-read-part".to_string(),
        Value::NativeFunc(net::websocket_read_part),
    );
    env.set(
        "http-stream-write".to_string(),
        Value::NativeFunc(net::http_stream_write),
    );
    env.set(
        "websocket-write".to_string(),
        Value::NativeFunc(net::websocket_write),
    );
    env.set(
        "websocket-read".to_string(),
        Value::NativeFunc(net::websocket_read),
    );
    env.set(
        "websocket-open".to_string(),
        Value::NativeFunc(net::websocket_open),
    );
    env.set(
        "http-body-next".to_string(),
        Value::NativeFunc(net::http_body_next),
    );
    env.set(
        "http-body-open".to_string(),
        Value::NativeFunc(net::http_body_open),
    );
    env.set(
        "http2-reply".to_string(),
        Value::NativeFunc(net::http2_reply),
    );
    env.set("tls-listen".to_string(), Value::NativeFunc(net::tls_listen));
    env.set(
        "http-read-line".to_string(),
        Value::NativeFunc(net::http_read_line),
    );
    env.set(
        "http-read-chunks".to_string(),
        Value::NativeFunc(net::http_read_chunks),
    );
    env.set(
        "http-write-chunk".to_string(),
        Value::NativeFunc(net::http_write_chunk),
    );
    env.set(
        "tcp-read-bytes".to_string(),
        Value::NativeFunc(net::tcp_read_bytes),
    );
    env.set(
        "tcp-write-bytes".to_string(),
        Value::NativeFunc(net::tcp_write_bytes),
    );
    env.set("tcp-write".to_string(), Value::NativeFunc(net::tcp_write));
    env.set(
        "tcp-write-line".to_string(),
        Value::NativeFunc(net::tcp_write_line),
    );
    env.set("tcp-close".to_string(), Value::NativeFunc(net::tcp_close));
    env.set(
        "string-byte-length".to_string(),
        Value::NativeFunc(net::string_byte_length),
    );
    env.set("write-file".to_string(), Value::NativeFunc(io::write_file));
    env.set(
        "convert-records".to_string(),
        Value::NativeFunc(io::convert_records),
    );
    env.set(
        "file-exists?".to_string(),
        Value::NativeFunc(io::file_exists),
    );
    env.set("is-dir?".to_string(), Value::NativeFunc(io::is_dir));
    env.set("is-file?".to_string(), Value::NativeFunc(io::is_file));
    env.set(
        "delete-file".to_string(),
        Value::NativeFunc(io::delete_file),
    );
    env.set("list-dir".to_string(), Value::NativeFunc(io::list_dir));

    // JSON
    env.set("json-parse".to_string(), Value::NativeFunc(json::parse));
    env.set(
        "json-stringify".to_string(),
        Value::NativeFunc(json::stringify),
    );

    // Sys
    env.set("getenv".to_string(), Value::NativeFunc(sys::getenv));
    env.set("setenv".to_string(), Value::NativeFunc(sys::setenv));
    env.set("cwd".to_string(), Value::NativeFunc(sys::cwd));
    env.set("set-cwd".to_string(), Value::NativeFunc(sys::set_cwd));
    env.set("exit".to_string(), Value::NativeFunc(sys::exit));
    env.set("args".to_string(), Value::NativeFunc(sys::get_args));
    env.set(
        "script-args".to_string(),
        Value::NativeFunc(sys::get_script_args),
    );

    // OS
    env.set("sh".to_string(), Value::NativeFunc(os::sh));
    env.set("exec".to_string(), Value::NativeFunc(os::sh));

    // List
    env.set("list".to_string(), Value::NativeFunc(list::list));
    env.set("not".to_string(), Value::NativeFunc(list_ops::not));
    env.set("car".to_string(), Value::NativeFunc(list_ops::car));
    env.set("first".to_string(), Value::NativeFunc(list_ops::car));
    env.set("cdr".to_string(), Value::NativeFunc(list_ops::cdr));
    env.set("rest".to_string(), Value::NativeFunc(list_ops::cdr));
    env.set("cons".to_string(), Value::NativeFunc(list_ops::cons));
    env.set("append".to_string(), Value::NativeFunc(list_ops::append));
    env.set("reverse".to_string(), Value::NativeFunc(list_ops::reverse));
    env.set("sort".to_string(), Value::NativeFunc(list_ops::sort));
    env.set("last".to_string(), Value::NativeFunc(list_ops::last));
    env.set("butlast".to_string(), Value::NativeFunc(list_ops::butlast));
    env.set("flatten".to_string(), Value::NativeFunc(list_ops::flatten));
    env.set("take".to_string(), Value::NativeFunc(list_ops::take));
    env.set("drop".to_string(), Value::NativeFunc(list_ops::drop_fn));
    env.set("zip".to_string(), Value::NativeFunc(list_ops::zip));

    // Vector
    env.set("vector".to_string(), Value::NativeFunc(vector::vector));
    env.set("nth".to_string(), Value::NativeFunc(vector::nth));
    env.set("count".to_string(), Value::NativeFunc(vector::count));
    env.set("conj".to_string(), Value::NativeFunc(vector::conj));

    // Map
    env.set("hash-map".to_string(), Value::NativeFunc(map::hash_map));
    env.set("get".to_string(), Value::NativeFunc(map::get));
    env.set("assoc".to_string(), Value::NativeFunc(map::assoc));
    env.set("dissoc".to_string(), Value::NativeFunc(map::dissoc));
    env.set("keys".to_string(), Value::NativeFunc(map::keys));
    env.set("vals".to_string(), Value::NativeFunc(map::vals));
    env.set("contains?".to_string(), Value::NativeFunc(map::contains_q));
    env.set("merge".to_string(), Value::NativeFunc(map::merge));
    env.set(
        "select-keys".to_string(),
        Value::NativeFunc(map::select_keys),
    );

    // Macro utils
    env.set("gensym".to_string(), Value::NativeFunc(macro_ops::gensym));

    // String operations
    env.set("str".to_string(), Value::NativeFunc(string_ops::str_fn));
    env.set(
        "string-length".to_string(),
        Value::NativeFunc(string_ops::string_length),
    );
    env.set(
        "substring".to_string(),
        Value::NativeFunc(string_ops::substring),
    );
    env.set(
        "string-append".to_string(),
        Value::NativeFunc(string_ops::string_append),
    );
    env.set(
        "string-lines".to_string(),
        Value::NativeFunc(text::string_lines),
    );
    env.set(
        "string-split-whitespace".to_string(),
        Value::NativeFunc(text::string_split_whitespace),
    );
    env.set(
        "string-split-once".to_string(),
        Value::NativeFunc(text::string_split_once),
    );
    env.set(
        "string-strip-prefix".to_string(),
        Value::NativeFunc(text::string_strip_prefix),
    );
    env.set(
        "string-strip-suffix".to_string(),
        Value::NativeFunc(text::string_strip_suffix),
    );
    env.set("path-join".to_string(), Value::NativeFunc(text::path_join));
    env.set(
        "path-parent".to_string(),
        Value::NativeFunc(text::path_parent),
    );
    env.set("path-name".to_string(), Value::NativeFunc(text::path_name));
    env.set("path-stem".to_string(), Value::NativeFunc(text::path_stem));
    env.set(
        "path-extension".to_string(),
        Value::NativeFunc(text::path_extension),
    );
    env.set(
        "path-absolute?".to_string(),
        Value::NativeFunc(text::path_absolute_p),
    );
    env.set(
        "string-split".to_string(),
        Value::NativeFunc(string_ops::string_split),
    );
    env.set(
        "string-replace".to_string(),
        Value::NativeFunc(string_ops::string_replace),
    );
    env.set(
        "string-upper".to_string(),
        Value::NativeFunc(string_ops::string_upper),
    );
    env.set(
        "string-lower".to_string(),
        Value::NativeFunc(string_ops::string_lower),
    );
    env.set(
        "string-trim".to_string(),
        Value::NativeFunc(string_ops::string_trim),
    );
    env.set(
        "string-trim-left".to_string(),
        Value::NativeFunc(string_ops::string_trim_left),
    );
    env.set(
        "string-trim-right".to_string(),
        Value::NativeFunc(string_ops::string_trim_right),
    );
    env.set(
        "string-starts-with?".to_string(),
        Value::NativeFunc(string_ops::string_starts_with),
    );
    env.set(
        "string-ends-with?".to_string(),
        Value::NativeFunc(string_ops::string_ends_with),
    );
    env.set(
        "string-contains?".to_string(),
        Value::NativeFunc(string_ops::string_contains),
    );
    env.set(
        "string-index-of".to_string(),
        Value::NativeFunc(string_ops::string_index_of),
    );
    env.set(
        "string->number".to_string(),
        Value::NativeFunc(string_ops::string_to_number),
    );
    env.set(
        "number->string".to_string(),
        Value::NativeFunc(string_ops::number_to_string),
    );
    env.set(
        "char-at".to_string(),
        Value::NativeFunc(string_ops::char_at),
    );

    // Type predicates
    env.set("nil?".to_string(), Value::NativeFunc(type_ops::is_nil));
    env.set("error?".to_string(), Value::NativeFunc(type_ops::is_error));
    env.set("empty?".to_string(), Value::NativeFunc(type_ops::is_empty));
    env.set("list?".to_string(), Value::NativeFunc(type_ops::is_list));
    env.set(
        "number?".to_string(),
        Value::NativeFunc(type_ops::is_number),
    );
    env.set(
        "string?".to_string(),
        Value::NativeFunc(type_ops::is_string),
    );
    env.set(
        "symbol?".to_string(),
        Value::NativeFunc(type_ops::is_symbol),
    );
    env.set(
        "keyword?".to_string(),
        Value::NativeFunc(type_ops::is_keyword),
    );
    env.set(
        "vector?".to_string(),
        Value::NativeFunc(type_ops::is_vector),
    );
    env.set("map?".to_string(), Value::NativeFunc(type_ops::is_map));
    env.set("type-of".to_string(), Value::NativeFunc(type_ops::type_of));

    // Errors
    env.set(
        "error-value".to_string(),
        Value::NativeFunc(error_ops::error_value),
    );

    // Concurrency
    env.set("chan".to_string(), Value::NativeFunc(concurrency::chan));
    env.set("send".to_string(), Value::NativeFunc(concurrency::send));
    env.set("recv".to_string(), Value::NativeFunc(concurrency::recv));
    env.set(
        "try-recv".to_string(),
        Value::NativeFunc(concurrency::try_recv),
    );
    env.set("close".to_string(), Value::NativeFunc(concurrency::close));
    env.set(
        "channel?".to_string(),
        Value::NativeFunc(concurrency::channel_p),
    );
    env.set("hash-set".to_string(), Value::NativeFunc(sets::hash_set));
    env.set("set".to_string(), Value::NativeFunc(sets::set));
    env.set("set?".to_string(), Value::NativeFunc(sets::set_p));
    env.set("disj".to_string(), Value::NativeFunc(sets::disj));
    env.set("set-items".to_string(), Value::NativeFunc(sets::items));
    env.set("ref".to_string(), Value::NativeFunc(concurrency::ref_new));
    env.set("ref?".to_string(), Value::NativeFunc(concurrency::ref_p));
    env.set(
        "txn-snapshot".to_string(),
        Value::NativeFunc(concurrency::snapshot),
    );
    env.set(
        "txn-commit!".to_string(),
        Value::NativeFunc(concurrency::commit),
    );
    env.set(
        "local-cell".to_string(),
        Value::NativeFunc(concurrency::local_cell),
    );
    env.set("atom".to_string(), Value::NativeFunc(concurrency::atom_new));
    env.set("deref".to_string(), Value::NativeFunc(concurrency::deref));
    env.set("reset!".to_string(), Value::NativeFunc(concurrency::reset));
    env.set("atom?".to_string(), Value::NativeFunc(concurrency::atom_p));
}

mod sets;
