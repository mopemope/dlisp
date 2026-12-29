//! FFI runtime for AOT-compiled and JIT-compiled dlisp programs.
//!
//! The crate-root `dlisp_*` names are re-exports from the feature modules
//! below; the exported C symbols are unchanged regardless of module layout.

pub mod arith;
pub mod builtin_values;
pub mod callback_eval;
pub mod client;
pub mod cmp;
pub mod collections;
pub mod concurrency;
pub mod constructors;
pub mod db;
pub mod errors;
pub mod gc;
pub mod higher_order;
mod http;
mod http2;
mod http3;
pub mod http_cancel;
mod http_io;
mod http_server;
pub mod io;
pub mod jobs;
pub mod json;
pub mod lists;
pub mod maps;
pub mod native;
pub mod net;
pub mod os;
mod pages;
pub mod predicates;
pub mod print;
pub mod records;
pub mod services;
pub mod strings;
pub mod sys;
pub mod task;
pub mod telemetry;
pub mod text;
mod tls;
pub mod value;
pub mod vectors;
mod websocket;

mod verify_tests;

// Re-exports preserving the historical crate-root FFI API (`dlisp_runtime::dlisp_*`).
pub use arith::{
    dlisp_add, dlisp_div, dlisp_mod, dlisp_mul, dlisp_require_dotimes_count, dlisp_require_number,
    dlisp_sub,
};
pub use builtin_values::{dlisp_builtin_function, dlisp_reserve_symbol_ids};
pub use callback_eval::dlisp_callback_eval;
pub use cmp::{dlisp_eq, dlisp_gt, dlisp_gte, dlisp_is_truthy, dlisp_lt, dlisp_lte, dlisp_neq};
pub use collections::{dlisp_conj, dlisp_get};
pub use concurrency::{
    dlisp_atom_deref, dlisp_atom_new, dlisp_atom_p, dlisp_atom_reset, dlisp_chan_close,
    dlisp_chan_new, dlisp_chan_poll, dlisp_chan_recv, dlisp_chan_send, dlisp_chan_try_recv,
    dlisp_channel_p, dlisp_txn_apply,
};
pub use constructors::{
    dlisp_call_closure, dlisp_cons, dlisp_make_bool, dlisp_make_closure,
    dlisp_make_compiled_closure, dlisp_make_cons, dlisp_make_empty_list, dlisp_make_float,
    dlisp_make_int, dlisp_make_keyword, dlisp_make_nil, dlisp_make_string, dlisp_make_symbol,
};
pub use errors::{
    dlisp_check_stack, dlisp_error_p, dlisp_error_value, dlisp_make_error, dlisp_record_location,
    dlisp_take_thrown, dlisp_throw, dlisp_throw_sentinel, dlisp_thrown_pending,
};
pub use gc::{
    GC_allow_register_threads, GC_call_with_stack_base, GC_get_stack_base, GC_init, GC_malloc,
    GC_register_my_thread, GC_stack_base, GC_unregister_my_thread,
};
pub use gc::{dlisp_gc_init, dlisp_gc_malloc};
pub use higher_order::{
    dlisp_apply, dlisp_every, dlisp_filter, dlisp_find, dlisp_for_each, dlisp_map,
    dlisp_map_indexed, dlisp_reduce, dlisp_some, dlisp_sort_by,
};
pub use http_cancel::dlisp_loop_checkpoint;
pub use io::{dlisp_read_file, dlisp_read_line, dlisp_read_stdin, dlisp_write_file};
pub use json::{
    dlisp_filter_json_lines, dlisp_generate_json_lines, dlisp_json_parse,
    dlisp_json_parse_function, dlisp_json_stringify, dlisp_json_stringify_function,
    dlisp_map_json_lines, dlisp_reduce_json_lines,
};
pub use lists::{
    dlisp_append, dlisp_butlast, dlisp_car, dlisp_cdr, dlisp_drop, dlisp_flatten, dlisp_last,
    dlisp_require_binding_list, dlisp_reverse, dlisp_take, dlisp_vector_to_list, dlisp_zip,
};
pub use maps::{
    dlisp_contains, dlisp_dissoc, dlisp_keys, dlisp_make_map, dlisp_map_assoc, dlisp_map_get,
    dlisp_map_keys, dlisp_map_vals, dlisp_merge, dlisp_select_keys, dlisp_update_get, dlisp_vals,
};
pub use net::dlisp_http_alt_svc;
pub use net::dlisp_http_body_next;
pub use net::dlisp_http_body_open;
pub use net::dlisp_http_cancel;
pub use net::dlisp_http_draining;
pub use net::dlisp_http_format_headers;
pub use net::dlisp_http_negotiate;
pub use net::dlisp_http_pool;
pub use net::dlisp_http_read_chunks;
pub use net::dlisp_http_read_line;
pub use net::dlisp_http_settings;
pub use net::dlisp_http_shutdown;
pub use net::dlisp_http_stream_open;
pub use net::dlisp_http_stream_write;
pub use net::dlisp_http_timeouts;
pub use net::dlisp_http_write_chunk;
pub use net::dlisp_http2_next;
pub use net::dlisp_http2_reply;
pub use net::dlisp_http3_listen;
pub use net::dlisp_https_listen;
pub use net::dlisp_string_byte_length;
pub use net::dlisp_tcp_accept;
pub use net::dlisp_tcp_close;
pub use net::dlisp_tcp_connect;
pub use net::dlisp_tcp_listen;
pub use net::dlisp_tcp_local_addr;
pub use net::dlisp_tcp_read_bytes;
pub use net::dlisp_tcp_read_line;
pub use net::dlisp_tcp_write;
pub use net::dlisp_tcp_write_bytes;
pub use net::dlisp_tcp_write_line;
pub use net::dlisp_tls_listen;
pub use net::dlisp_websocket_open;
pub use net::dlisp_websocket_read;
pub use net::dlisp_websocket_read_part;
pub use net::dlisp_websocket_write;
pub use net::dlisp_websocket_write_part;
pub use predicates::{
    dlisp_is_empty, dlisp_keyword_p, dlisp_list_p, dlisp_map_p, dlisp_nil_p, dlisp_number_p,
    dlisp_string_p, dlisp_symbol_p, dlisp_type_of, dlisp_vector_p,
};
pub use print::dlisp_print;
pub use records::{
    dlisp_convert_records, dlisp_filter_csv, dlisp_filter_tsv, dlisp_generate_csv,
    dlisp_generate_tsv, dlisp_map_csv, dlisp_map_tsv, dlisp_reduce_csv, dlisp_reduce_tsv,
};
pub use strings::{
    dlisp_char_at, dlisp_number_to_string, dlisp_str, dlisp_string_append, dlisp_string_contains,
    dlisp_string_ends_with, dlisp_string_index_of, dlisp_string_length, dlisp_string_lower,
    dlisp_string_replace, dlisp_string_split, dlisp_string_starts_with, dlisp_string_to_number,
    dlisp_string_trim, dlisp_string_trim_left, dlisp_string_trim_right, dlisp_string_upper,
    dlisp_substring,
};
pub use sys::dlisp_script_args;
pub use task::{Closure, dlisp_call_user_main, dlisp_main, dlisp_sleep, dlisp_spawn};
pub use vectors::{
    dlisp_make_vector, dlisp_vector_copy, dlisp_vector_count, dlisp_vector_get, dlisp_vector_push,
};
