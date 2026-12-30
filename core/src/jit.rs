use crate::ast::Value;
use crate::codegen::CodeGen;
use crate::environment::Environment;
use crate::forms::defun::ClosureReturnRegistry;
use cranelift_jit::{JITBuilder, JITModule};

mod live;
pub(crate) use live::{Candidates, Factory, Guard, LinkMode, LiveBindings};
mod script_io;
mod values;
use script_io::{CallContext, ScriptIoBindings};
pub(crate) use script_io::{ScriptIoRegistry, retains_callback};
pub(crate) use values::Global;

#[allow(dead_code)]
pub struct JIT {
    codegen: CodeGen,
    module: JITModule,
    builtins: Option<crate::codegen::builtins::BuiltinDefinitions>,
    #[cfg(test)]
    pub(crate) finalizations: usize,
    globals: values::Slots,
    adapters: std::collections::HashMap<usize, dlisp_runtime::gc::Root>,
    next_adapter: usize,
    pub(crate) closure_returns: ClosureReturnRegistry,
    script_io_bindings: ScriptIoBindings,
}

impl Default for JIT {
    fn default() -> Self {
        Self::with_registries(
            ScriptIoRegistry::default(),
            ClosureReturnRegistry::default(),
        )
    }
}

impl JIT {
    pub(crate) fn with_registries(
        script_io: ScriptIoRegistry,
        closure_returns: ClosureReturnRegistry,
    ) -> Self {
        #[allow(unused_mut)]
        let mut builder = JITBuilder::new(cranelift_module::default_libcall_names()).unwrap();

        // Register runtime symbols directly so tests and the CLI see the same ABI.
        builder.symbol(
            "dlisp_reserve_symbol_ids",
            dlisp_runtime::dlisp_reserve_symbol_ids as *const u8,
        );
        builder.symbol(
            "dlisp_record_location",
            dlisp_runtime::dlisp_record_location as *const u8,
        );
        builder.symbol(
            "dlisp_builtin_function",
            dlisp_runtime::dlisp_builtin_function as *const u8,
        );
        builder.symbol("dlisp_make_int", dlisp_runtime::dlisp_make_int as *const u8);
        builder.symbol(
            "dlisp_make_float",
            dlisp_runtime::dlisp_make_float as *const u8,
        );
        builder.symbol(
            "dlisp_make_bool",
            dlisp_runtime::dlisp_make_bool as *const u8,
        );
        builder.symbol("dlisp_make_nil", dlisp_runtime::dlisp_make_nil as *const u8);
        builder.symbol(
            "dlisp_make_string",
            dlisp_runtime::dlisp_make_string as *const u8,
        );
        builder.symbol(
            "dlisp_make_symbol",
            dlisp_runtime::dlisp_make_symbol as *const u8,
        );
        builder.symbol(
            "dlisp_make_keyword",
            dlisp_runtime::dlisp_make_keyword as *const u8,
        );
        builder.symbol(
            "dlisp_make_cons",
            dlisp_runtime::dlisp_make_cons as *const u8,
        );
        builder.symbol("dlisp_cons", dlisp_runtime::dlisp_cons as *const u8);
        builder.symbol(
            "dlisp_make_compiled_closure",
            dlisp_runtime::dlisp_make_compiled_closure as *const u8,
        );
        builder.symbol(
            "dlisp_call_user_main",
            dlisp_runtime::dlisp_call_user_main as *const u8,
        );
        builder.symbol(
            "dlisp_call_closure",
            dlisp_runtime::dlisp_call_closure as *const u8,
        );
        builder.symbol(
            "dlisp_make_closure",
            dlisp_runtime::dlisp_make_closure as *const u8,
        );
        builder.symbol("dlisp_make_map", dlisp_runtime::dlisp_make_map as *const u8);
        builder.symbol(
            "dlisp_map_assoc",
            dlisp_runtime::dlisp_map_assoc as *const u8,
        );
        builder.symbol("dlisp_map_get", dlisp_runtime::dlisp_map_get as *const u8);
        builder.symbol("dlisp_vals", dlisp_runtime::dlisp_vals as *const u8);
        builder.symbol("dlisp_contains", dlisp_runtime::dlisp_contains as *const u8);
        builder.symbol("dlisp_dissoc", dlisp_runtime::dlisp_dissoc as *const u8);
        builder.symbol("dlisp_merge", dlisp_runtime::dlisp_merge as *const u8);
        builder.symbol(
            "dlisp_select_keys",
            dlisp_runtime::dlisp_select_keys as *const u8,
        );
        builder.symbol(
            "dlisp_make_empty_list",
            dlisp_runtime::dlisp_make_empty_list as *const u8,
        );
        builder.symbol("dlisp_keys", dlisp_runtime::dlisp_keys as *const u8);
        builder.symbol("dlisp_get", dlisp_runtime::dlisp_get as *const u8);
        builder.symbol(
            "dlisp_require_binding_list",
            dlisp_runtime::dlisp_require_binding_list as *const u8,
        );
        builder.symbol("dlisp_car", dlisp_runtime::dlisp_car as *const u8);
        builder.symbol("dlisp_cdr", dlisp_runtime::dlisp_cdr as *const u8);
        builder.symbol(
            "dlisp_vector_to_list",
            dlisp_runtime::lists::dlisp_vector_to_list as *const u8,
        );
        builder.symbol("dlisp_print", dlisp_runtime::dlisp_print as *const u8);
        builder.symbol("dlisp_add", dlisp_runtime::dlisp_add as *const u8);
        builder.symbol(
            "dlisp_require_number",
            dlisp_runtime::dlisp_require_number as *const u8,
        );
        builder.symbol(
            "dlisp_require_dotimes_count",
            dlisp_runtime::dlisp_require_dotimes_count as *const u8,
        );
        builder.symbol("dlisp_sub", dlisp_runtime::dlisp_sub as *const u8);
        builder.symbol("dlisp_mul", dlisp_runtime::dlisp_mul as *const u8);
        builder.symbol("dlisp_gt", dlisp_runtime::dlisp_gt as *const u8);
        builder.symbol("dlisp_lt", dlisp_runtime::dlisp_lt as *const u8);
        builder.symbol("dlisp_eq", dlisp_runtime::dlisp_eq as *const u8);
        builder.symbol(
            "dlisp_is_truthy",
            dlisp_runtime::dlisp_is_truthy as *const u8,
        );
        builder.symbol("dlisp_spawn", dlisp_runtime::dlisp_spawn as *const u8);
        builder.symbol("dlisp_sleep", dlisp_runtime::dlisp_sleep as *const u8);
        builder.symbol(
            "dlisp_gc_malloc",
            dlisp_runtime::dlisp_gc_malloc as *const u8,
        );
        builder.symbol("dlisp_div", dlisp_runtime::dlisp_div as *const u8);
        builder.symbol("dlisp_mod", dlisp_runtime::dlisp_mod as *const u8);
        builder.symbol("dlisp_gte", dlisp_runtime::dlisp_gte as *const u8);
        builder.symbol("dlisp_lte", dlisp_runtime::dlisp_lte as *const u8);
        builder.symbol("dlisp_neq", dlisp_runtime::dlisp_neq as *const u8);
        builder.symbol("dlisp_str", dlisp_runtime::dlisp_str as *const u8);
        builder.symbol(
            "dlisp_string_length",
            dlisp_runtime::dlisp_string_length as *const u8,
        );
        builder.symbol(
            "dlisp_substring",
            dlisp_runtime::dlisp_substring as *const u8,
        );
        builder.symbol(
            "dlisp_string_append",
            dlisp_runtime::dlisp_string_append as *const u8,
        );
        builder.symbol("dlisp_nil_p", dlisp_runtime::dlisp_nil_p as *const u8);
        builder.symbol("dlisp_list_p", dlisp_runtime::dlisp_list_p as *const u8);
        builder.symbol("dlisp_number_p", dlisp_runtime::dlisp_number_p as *const u8);
        builder.symbol("dlisp_string_p", dlisp_runtime::dlisp_string_p as *const u8);
        builder.symbol("dlisp_symbol_p", dlisp_runtime::dlisp_symbol_p as *const u8);
        builder.symbol(
            "dlisp_keyword_p",
            dlisp_runtime::dlisp_keyword_p as *const u8,
        );
        builder.symbol("dlisp_map_p", dlisp_runtime::dlisp_map_p as *const u8);
        builder.symbol("dlisp_vector_p", dlisp_runtime::dlisp_vector_p as *const u8);
        builder.symbol(
            "dlisp_append",
            dlisp_runtime::lists::dlisp_append as *const u8,
        );
        builder.symbol(
            "dlisp_reverse",
            dlisp_runtime::lists::dlisp_reverse as *const u8,
        );
        builder.symbol("dlisp_last", dlisp_runtime::lists::dlisp_last as *const u8);
        builder.symbol(
            "dlisp_butlast",
            dlisp_runtime::lists::dlisp_butlast as *const u8,
        );
        builder.symbol(
            "dlisp_flatten",
            dlisp_runtime::lists::dlisp_flatten as *const u8,
        );
        builder.symbol("dlisp_take", dlisp_runtime::lists::dlisp_take as *const u8);
        builder.symbol("dlisp_drop", dlisp_runtime::lists::dlisp_drop as *const u8);
        builder.symbol(
            "dlisp_is_empty",
            dlisp_runtime::predicates::dlisp_is_empty as *const u8,
        );
        builder.symbol(
            "dlisp_string_split",
            dlisp_runtime::strings::dlisp_string_split as *const u8,
        );
        builder.symbol(
            "dlisp_string_replace",
            dlisp_runtime::strings::dlisp_string_replace as *const u8,
        );
        builder.symbol(
            "dlisp_string_upper",
            dlisp_runtime::strings::dlisp_string_upper as *const u8,
        );
        builder.symbol(
            "dlisp_string_lower",
            dlisp_runtime::strings::dlisp_string_lower as *const u8,
        );
        builder.symbol(
            "dlisp_string_trim",
            dlisp_runtime::strings::dlisp_string_trim as *const u8,
        );
        builder.symbol(
            "dlisp_string_trim_left",
            dlisp_runtime::strings::dlisp_string_trim_left as *const u8,
        );
        builder.symbol(
            "dlisp_string_trim_right",
            dlisp_runtime::strings::dlisp_string_trim_right as *const u8,
        );
        builder.symbol(
            "dlisp_string_starts_with",
            dlisp_runtime::strings::dlisp_string_starts_with as *const u8,
        );
        builder.symbol(
            "dlisp_string_ends_with",
            dlisp_runtime::strings::dlisp_string_ends_with as *const u8,
        );
        builder.symbol(
            "dlisp_string_contains",
            dlisp_runtime::strings::dlisp_string_contains as *const u8,
        );
        builder.symbol(
            "dlisp_string_index_of",
            dlisp_runtime::strings::dlisp_string_index_of as *const u8,
        );
        builder.symbol(
            "dlisp_string_to_number",
            dlisp_runtime::strings::dlisp_string_to_number as *const u8,
        );
        builder.symbol(
            "dlisp_number_to_string",
            dlisp_runtime::strings::dlisp_number_to_string as *const u8,
        );
        builder.symbol(
            "dlisp_char_at",
            dlisp_runtime::strings::dlisp_char_at as *const u8,
        );
        builder.symbol("dlisp_type_of", dlisp_runtime::dlisp_type_of as *const u8);
        builder.symbol(
            "dlisp_make_vector",
            dlisp_runtime::vectors::dlisp_make_vector as *const u8,
        );
        builder.symbol(
            "dlisp_vector_push",
            dlisp_runtime::vectors::dlisp_vector_push as *const u8,
        );
        builder.symbol(
            "dlisp_vector_get",
            dlisp_runtime::vectors::dlisp_vector_get as *const u8,
        );
        builder.symbol(
            "dlisp_vector_count",
            dlisp_runtime::vectors::dlisp_vector_count as *const u8,
        );
        builder.symbol(
            "dlisp_vector_copy",
            dlisp_runtime::vectors::dlisp_vector_copy as *const u8,
        );
        builder.symbol("dlisp_conj", dlisp_runtime::dlisp_conj as *const u8);
        builder.symbol(
            "dlisp_map_indexed",
            dlisp_runtime::dlisp_map_indexed as *const u8,
        );
        builder.symbol("dlisp_map_keys", dlisp_runtime::dlisp_map_keys as *const u8);
        builder.symbol("dlisp_map_vals", dlisp_runtime::dlisp_map_vals as *const u8);
        builder.symbol(
            "dlisp_update_get",
            dlisp_runtime::dlisp_update_get as *const u8,
        );
        builder.symbol(
            "dlisp_callback_eval",
            dlisp_runtime::dlisp_callback_eval as *const u8,
        );
        builder.symbol("dlisp_apply", dlisp_runtime::dlisp_apply as *const u8);
        builder.symbol(
            "dlisp_txn_apply",
            dlisp_runtime::dlisp_txn_apply as *const u8,
        );
        builder.symbol("dlisp_sort_by", dlisp_runtime::dlisp_sort_by as *const u8);
        builder.symbol("dlisp_zip", dlisp_runtime::dlisp_zip as *const u8);
        builder.symbol(
            "dlisp_map",
            dlisp_runtime::higher_order::dlisp_map as *const u8,
        );
        builder.symbol(
            "dlisp_filter",
            dlisp_runtime::higher_order::dlisp_filter as *const u8,
        );
        builder.symbol(
            "dlisp_reduce",
            dlisp_runtime::higher_order::dlisp_reduce as *const u8,
        );
        builder.symbol(
            "dlisp_reduce_json_lines",
            dlisp_runtime::dlisp_reduce_json_lines as *const u8,
        );
        builder.symbol(
            "dlisp_map_json_lines",
            dlisp_runtime::dlisp_map_json_lines as *const u8,
        );
        builder.symbol(
            "dlisp_filter_json_lines",
            dlisp_runtime::dlisp_filter_json_lines as *const u8,
        );
        builder.symbol(
            "dlisp_generate_json_lines",
            dlisp_runtime::dlisp_generate_json_lines as *const u8,
        );
        builder.symbol(
            "dlisp_reduce_csv",
            dlisp_runtime::dlisp_reduce_csv as *const u8,
        );
        builder.symbol("dlisp_map_csv", dlisp_runtime::dlisp_map_csv as *const u8);
        builder.symbol(
            "dlisp_filter_csv",
            dlisp_runtime::dlisp_filter_csv as *const u8,
        );
        builder.symbol(
            "dlisp_generate_csv",
            dlisp_runtime::dlisp_generate_csv as *const u8,
        );
        builder.symbol(
            "dlisp_reduce_tsv",
            dlisp_runtime::dlisp_reduce_tsv as *const u8,
        );
        builder.symbol("dlisp_map_tsv", dlisp_runtime::dlisp_map_tsv as *const u8);
        builder.symbol(
            "dlisp_filter_tsv",
            dlisp_runtime::dlisp_filter_tsv as *const u8,
        );
        builder.symbol(
            "dlisp_generate_tsv",
            dlisp_runtime::dlisp_generate_tsv as *const u8,
        );
        builder.symbol(
            "dlisp_some",
            dlisp_runtime::higher_order::dlisp_some as *const u8,
        );
        builder.symbol(
            "dlisp_every",
            dlisp_runtime::higher_order::dlisp_every as *const u8,
        );
        builder.symbol(
            "dlisp_find",
            dlisp_runtime::higher_order::dlisp_find as *const u8,
        );
        builder.symbol(
            "dlisp_for_each",
            dlisp_runtime::higher_order::dlisp_for_each as *const u8,
        );
        builder.symbol(
            "dlisp_file_exists",
            dlisp_runtime::io::dlisp_file_exists as *const u8,
        );
        builder.symbol("dlisp_is_dir", dlisp_runtime::io::dlisp_is_dir as *const u8);
        builder.symbol(
            "dlisp_is_file",
            dlisp_runtime::io::dlisp_is_file as *const u8,
        );
        builder.symbol(
            "dlisp_delete_file",
            dlisp_runtime::io::dlisp_delete_file as *const u8,
        );
        builder.symbol(
            "dlisp_list_dir",
            dlisp_runtime::io::dlisp_list_dir as *const u8,
        );
        builder.symbol(
            "dlisp_getenv",
            dlisp_runtime::sys::dlisp_getenv as *const u8,
        );
        builder.symbol(
            "dlisp_setenv",
            dlisp_runtime::sys::dlisp_setenv as *const u8,
        );
        builder.symbol("dlisp_cwd", dlisp_runtime::sys::dlisp_cwd as *const u8);
        builder.symbol(
            "dlisp_set_cwd",
            dlisp_runtime::sys::dlisp_set_cwd as *const u8,
        );
        builder.symbol("dlisp_args", dlisp_runtime::sys::dlisp_args as *const u8);
        builder.symbol(
            "dlisp_script_args",
            dlisp_runtime::dlisp_script_args as *const u8,
        );
        builder.symbol("dlisp_exit", dlisp_runtime::sys::dlisp_exit as *const u8);
        builder.symbol("dlisp_sh", dlisp_runtime::os::dlisp_sh as *const u8);
        builder.symbol(
            "dlisp_read_file",
            dlisp_runtime::dlisp_read_file as *const u8,
        );
        builder.symbol(
            "dlisp_read_line",
            dlisp_runtime::dlisp_read_line as *const u8,
        );
        builder.symbol(
            "dlisp_read_stdin",
            dlisp_runtime::dlisp_read_stdin as *const u8,
        );
        builder.symbol(
            "dlisp_tcp_listen",
            dlisp_runtime::dlisp_tcp_listen as *const u8,
        );
        builder.symbol(
            "dlisp_tcp_local_addr",
            dlisp_runtime::dlisp_tcp_local_addr as *const u8,
        );
        builder.symbol(
            "dlisp_tcp_accept",
            dlisp_runtime::dlisp_tcp_accept as *const u8,
        );
        builder.symbol(
            "dlisp_tcp_read_line",
            dlisp_runtime::dlisp_tcp_read_line as *const u8,
        );
        builder.symbol(
            "dlisp_http_negotiate",
            dlisp_runtime::dlisp_http_negotiate as *const u8,
        );
        builder.symbol(
            "dlisp_http_body_open",
            dlisp_runtime::dlisp_http_body_open as *const u8,
        );
        builder.symbol(
            "dlisp_http_body_next",
            dlisp_runtime::dlisp_http_body_next as *const u8,
        );
        builder.symbol(
            "dlisp_websocket_open",
            dlisp_runtime::dlisp_websocket_open as *const u8,
        );
        builder.symbol(
            "dlisp_websocket_read",
            dlisp_runtime::dlisp_websocket_read as *const u8,
        );
        builder.symbol(
            "dlisp_websocket_write",
            dlisp_runtime::dlisp_websocket_write as *const u8,
        );
        builder.symbol(
            "dlisp_http_stream_write",
            dlisp_runtime::dlisp_http_stream_write as *const u8,
        );
        builder.symbol(
            "dlisp_websocket_read_part",
            dlisp_runtime::dlisp_websocket_read_part as *const u8,
        );
        builder.symbol(
            "dlisp_websocket_write_part",
            dlisp_runtime::dlisp_websocket_write_part as *const u8,
        );
        builder.symbol(
            "dlisp_http_stream_open",
            dlisp_runtime::dlisp_http_stream_open as *const u8,
        );
        builder.symbol(
            "dlisp_http3_listen",
            dlisp_runtime::dlisp_http3_listen as *const u8,
        );
        builder.symbol(
            "dlisp_http_settings",
            dlisp_runtime::dlisp_http_settings as *const u8,
        );
        builder.symbol(
            "dlisp_http_pool",
            dlisp_runtime::dlisp_http_pool as *const u8,
        );
        builder.symbol(
            "dlisp_http_cancel",
            dlisp_runtime::dlisp_http_cancel as *const u8,
        );
        builder.symbol(
            "dlisp_http_timeouts",
            dlisp_runtime::dlisp_http_timeouts as *const u8,
        );
        builder.symbol(
            "dlisp_http_draining",
            dlisp_runtime::dlisp_http_draining as *const u8,
        );
        builder.symbol(
            "dlisp_http_shutdown",
            dlisp_runtime::dlisp_http_shutdown as *const u8,
        );
        builder.symbol(
            "dlisp_http_alt_svc",
            dlisp_runtime::dlisp_http_alt_svc as *const u8,
        );
        builder.symbol(
            "dlisp_https_listen",
            dlisp_runtime::dlisp_https_listen as *const u8,
        );
        builder.symbol(
            "dlisp_http2_next",
            dlisp_runtime::dlisp_http2_next as *const u8,
        );
        builder.symbol(
            "dlisp_http2_reply",
            dlisp_runtime::dlisp_http2_reply as *const u8,
        );
        builder.symbol(
            "dlisp_tls_listen",
            dlisp_runtime::dlisp_tls_listen as *const u8,
        );
        builder.symbol(
            "dlisp_http_read_line",
            dlisp_runtime::dlisp_http_read_line as *const u8,
        );
        builder.symbol(
            "dlisp_http_read_chunks",
            dlisp_runtime::dlisp_http_read_chunks as *const u8,
        );
        builder.symbol(
            "dlisp_http_write_chunk",
            dlisp_runtime::dlisp_http_write_chunk as *const u8,
        );
        builder.symbol(
            "dlisp_tcp_read_bytes",
            dlisp_runtime::dlisp_tcp_read_bytes as *const u8,
        );
        builder.symbol(
            "dlisp_tcp_write_bytes",
            dlisp_runtime::dlisp_tcp_write_bytes as *const u8,
        );
        builder.symbol(
            "dlisp_tcp_write",
            dlisp_runtime::dlisp_tcp_write as *const u8,
        );
        builder.symbol(
            "dlisp_tcp_write_line",
            dlisp_runtime::dlisp_tcp_write_line as *const u8,
        );
        builder.symbol(
            "dlisp_tcp_close",
            dlisp_runtime::dlisp_tcp_close as *const u8,
        );
        builder.symbol(
            "dlisp_string_byte_length",
            dlisp_runtime::dlisp_string_byte_length as *const u8,
        );
        builder.symbol(
            "dlisp_write_file",
            dlisp_runtime::dlisp_write_file as *const u8,
        );
        builder.symbol(
            "dlisp_convert_records",
            dlisp_runtime::dlisp_convert_records as *const u8,
        );
        builder.symbol(
            "dlisp_json_parse",
            dlisp_runtime::dlisp_json_parse as *const u8,
        );
        builder.symbol(
            "dlisp_json_parse_function",
            dlisp_runtime::dlisp_json_parse_function as *const u8,
        );
        builder.symbol(
            "dlisp_json_stringify",
            dlisp_runtime::dlisp_json_stringify as *const u8,
        );
        builder.symbol(
            "dlisp_json_stringify_function",
            dlisp_runtime::dlisp_json_stringify_function as *const u8,
        );
        builder.symbol(
            "dlisp_chan_new",
            dlisp_runtime::concurrency::dlisp_chan_new as *const u8,
        );
        builder.symbol(
            "dlisp_chan_send",
            dlisp_runtime::concurrency::dlisp_chan_send as *const u8,
        );
        builder.symbol(
            "dlisp_chan_recv",
            dlisp_runtime::concurrency::dlisp_chan_recv as *const u8,
        );
        builder.symbol(
            "dlisp_chan_try_recv",
            dlisp_runtime::concurrency::dlisp_chan_try_recv as *const u8,
        );
        builder.symbol(
            "dlisp_chan_close",
            dlisp_runtime::concurrency::dlisp_chan_close as *const u8,
        );
        builder.symbol(
            "dlisp_channel_p",
            dlisp_runtime::concurrency::dlisp_channel_p as *const u8,
        );
        builder.symbol(
            "dlisp_atom_new",
            dlisp_runtime::concurrency::dlisp_atom_new as *const u8,
        );
        builder.symbol(
            "dlisp_atom_deref",
            dlisp_runtime::concurrency::dlisp_atom_deref as *const u8,
        );
        builder.symbol(
            "dlisp_atom_reset",
            dlisp_runtime::concurrency::dlisp_atom_reset as *const u8,
        );
        builder.symbol(
            "dlisp_atom_p",
            dlisp_runtime::concurrency::dlisp_atom_p as *const u8,
        );
        builder.symbol(
            "dlisp_check_stack",
            dlisp_runtime::dlisp_check_stack as *const u8,
        );
        builder.symbol(
            "dlisp_loop_checkpoint",
            dlisp_runtime::dlisp_loop_checkpoint as *const u8,
        );
        builder.symbol(
            "dlisp_throw_sentinel",
            dlisp_runtime::errors::dlisp_throw_sentinel as *const u8,
        );
        builder.symbol(
            "dlisp_thrown_pending",
            dlisp_runtime::errors::dlisp_thrown_pending as *const u8,
        );
        builder.symbol(
            "dlisp_take_thrown",
            dlisp_runtime::errors::dlisp_take_thrown as *const u8,
        );
        builder.symbol(
            "dlisp_throw",
            dlisp_runtime::errors::dlisp_throw as *const u8,
        );
        builder.symbol(
            "dlisp_make_error",
            dlisp_runtime::errors::dlisp_make_error as *const u8,
        );
        builder.symbol(
            "dlisp_error_p",
            dlisp_runtime::errors::dlisp_error_p as *const u8,
        );
        builder.symbol(
            "dlisp_error_value",
            dlisp_runtime::errors::dlisp_error_value as *const u8,
        );

        let globals = values::install_slots(&mut builder);
        let module = JITModule::new(builder);

        Self {
            codegen: CodeGen {
                jit: true,
                ..CodeGen::new()
            },
            module,
            builtins: None,
            #[cfg(test)]
            finalizations: 0,
            globals,
            adapters: Default::default(),
            next_adapter: 0,
            closure_returns,
            script_io_bindings: ScriptIoBindings::new(script_io),
        }
    }
}

impl JIT {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn compile(
        &mut self,
        name: &str,
        args: &[String],
        body: &[Value],
    ) -> Result<*const u8, String> {
        self.compile_with_rest(name, args, None, body)
    }

    pub fn compile_with_rest(
        &mut self,
        name: &str,
        args: &[String],
        rest_param: Option<String>,
        body: &[Value],
    ) -> Result<*const u8, String> {
        self.compile_definition(name, args, rest_param, body)
            .map(|(code, _)| code)
    }

    pub(crate) fn can_batch_leaf(&self, form: &Value, env: &Environment) -> bool {
        let Value::List(xs) = form else { return false };
        let [
            Value::Symbol(op),
            Value::Symbol(name),
            Value::List(params),
            body,
        ] = xs.as_slice()
        else {
            return false;
        };
        // Keep symbol conflicts on the individual compilation path. The
        // printf declarations appear only when compiling the first body.
        // Dotted names can also alias mangled function symbols.
        if op != "defun"
            || matches!(name.as_str(), "printf" | "printf_fmt")
            || name.contains('.')
            || cranelift_module::Module::get_name(
                &self.module,
                &crate::codegen::function_symbol(name),
            )
            .is_some()
            || env.parent.is_some()
            || env.has_loaded_module("clojure")
            || env.compilation_sources.is_some()
            || env.imports.registry_writers
            || env.values.contains_key(name)
            || env.pending_jit.waiting_for(name)
            || self.declared_slot(name)
            || self.codegen.global_functions.contains_key(name)
            || params.len() > 8
            || !params
                .iter()
                .all(|p| matches!(p, Value::Symbol(s) if s != "&rest"))
        {
            return false;
        }
        // No calls to other definitions, expansion-time code or captures.
        let simple = |v: &Value| {
            matches!(
                v,
                Value::Integer(_) | Value::Float(_) | Value::Bool(_) | Value::Nil
            ) || matches!(v, Value::Symbol(_) if params.iter().any(|p| p == v))
        };
        if let Value::List(call) = body {
            matches!(call.as_slice(), [Value::Symbol(op), a, b] if matches!(op.as_str(), "+" | "-" | "*")
                && env.macro_binding(op).is_none()
                && matches!(env.values.get(op), Some(Value::NativeFunc(_))) && simple(a) && simple(b))
        } else {
            simple(body)
        }
    }

    pub(crate) fn compile_definition(
        &mut self,
        name: &str,
        args: &[String],
        rest_param: Option<String>,
        body: &[Value],
    ) -> Result<(*const u8, Vec<crate::codegen::context::ClosureForm>), String> {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (id, forms) = self.codegen.module_compile_func(
                &mut self.module,
                Some(&mut self.builtins),
                name,
                args,
                rest_param.clone(),
                body,
            )?;

            #[cfg(test)]
            {
                self.finalizations += 1;
            }
            self.module
                .finalize_definitions()
                .map_err(|e| e.to_string())?;

            Ok::<_, String>((self.module.get_finalized_function(id), forms))
        }));

        let (code, forms) = result.map_err(|_| "JIT compilation failed".to_string())??;
        let names = script_io::dependencies(args, rest_param.as_ref(), body);
        self.script_io_bindings.record([(name, names, code)]);
        Ok((code, forms))
    }

    pub(crate) fn binding_fallback(
        &self,
        code: usize,
        env: &Environment,
    ) -> Option<crate::interpreter::explanation::Fallback> {
        self.check_bindings(code, env, false, &[])
    }

    pub(crate) fn check_bindings(
        &self,
        code: usize,
        env: &Environment,
        retained: bool,
        args: &[Value],
    ) -> Option<crate::interpreter::explanation::Fallback> {
        if !env.has_loaded_module("clojure") && self.closure_returns.stores_closure(code) {
            return Some(crate::interpreter::explanation::Fallback::ClosureStorage);
        }
        self.script_io_bindings
            .binding_fallback(code, env, retained, args)
    }

    pub(crate) fn is_loading_library(&self) -> bool {
        self.script_io_bindings.loading_library
    }

    pub(crate) fn loading_library(&mut self, enabled: bool) -> bool {
        std::mem::replace(&mut self.script_io_bindings.loading_library, enabled)
    }

    pub(crate) fn accepts_core_callbacks(&self, code: usize) -> bool {
        self.script_io_bindings.accepts_core_callbacks(code)
    }

    pub(crate) fn live(&self, code: usize) -> bool {
        self.script_io_bindings.live(code)
    }

    pub(crate) fn guarded_atom(&self, code: usize) -> bool {
        self.script_io_bindings.guarded_atom(code)
    }

    pub(crate) fn accepts_temporary_callbacks(&self, code: usize) -> bool {
        self.script_io_bindings.accepts_temporary_callbacks(code)
    }

    pub(crate) fn bridges_closures(&self, code: usize, args: &[Value]) -> bool {
        self.script_io_bindings.has_stable_links(code)
            && self
                .script_io_bindings
                .escape_fallback(code, args, CallContext::Direct)
                .is_none()
    }

    fn can_enter(&self, code: usize, context: CallContext) -> bool {
        self.script_io_bindings
            .escape_fallback(code, &[], context)
            .is_none()
    }

    pub(crate) fn returns_closure(&self, code: usize) -> bool {
        self.closure_returns.returns_closure(code)
    }

    pub(crate) fn local_task_fallback(
        &self,
        code: usize,
        args: &[Value],
    ) -> Option<crate::interpreter::explanation::Fallback> {
        self.script_io_bindings
            .escape_fallback(code, args, CallContext::LocalTasks)
    }

    pub(crate) fn has_compiled_binding(&self, name: &str, code: usize) -> bool {
        self.script_io_bindings.has_code(name, code)
    }

    pub fn register_signature(&mut self, name: &str, args: &[String], rest_param: Option<String>) {
        self.codegen
            .register_function_metadata(&mut self.module, name, args, rest_param);
    }

    pub fn compile_batch_with_rest(
        &mut self,
        defs: &[crate::ast::FuncDef],
    ) -> Result<Vec<(String, *const u8)>, String> {
        self.compile_pending(defs, &mut Vec::new())
    }

    pub(crate) fn compile_pending(
        &mut self,
        defs: &[crate::ast::FuncDef],
        layouts: &mut Vec<Vec<crate::codegen::context::ClosureForm>>,
    ) -> Result<Vec<(String, *const u8)>, String> {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut ids = Vec::with_capacity(defs.len());
            for (name, args, rest_param, body) in defs {
                let (id, forms) = self.codegen.module_compile_func(
                    &mut self.module,
                    Some(&mut self.builtins),
                    name,
                    args,
                    rest_param.clone(),
                    body,
                )?;
                layouts.push(forms);
                ids.push((name.clone(), id));
            }

            #[cfg(test)]
            {
                self.finalizations += 1;
            }
            self.module
                .finalize_definitions()
                .map_err(|e| e.to_string())?;

            Ok::<Vec<(String, *const u8)>, String>(
                ids.into_iter()
                    .map(|(name, id)| (name, self.module.get_finalized_function(id)))
                    .collect(),
            )
        }));

        let compiled = result.map_err(|_| "JIT batch compilation failed".to_string())??;
        self.script_io_bindings
            .record(
                defs.iter()
                    .zip(&compiled)
                    .map(|((name, args, rest, body), (_, code))| {
                        let names = script_io::dependencies(args, rest.as_ref(), body);
                        (name.as_str(), names, *code)
                    }),
            );
        Ok(compiled)
    }

    /// Compile the integer example and keep this module alive while it is callable.
    pub fn compile_hello(&mut self) -> Result<impl Fn() -> i64 + '_, String> {
        let code = self.compile("hello", &[], &[Value::Integer(42)])?;
        Ok(move || {
            // SAFETY: the function above has no parameters or rest argument.
            // The runner supplies the environment and decodes the boxed result.
            match unsafe { crate::jit_runner::run_jit_function(code, 0, false, &[]) } {
                Some(Value::Integer(value)) => value,
                _ => panic!("compiled integer example did not return an integer"),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_jit_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<JIT>();
    }

    #[test]
    fn test_jit_hello() {
        let mut jit = JIT::new();
        let hello = jit.compile_hello().unwrap();
        assert_eq!(hello(), 42);
        assert_eq!(hello(), 42);
    }
}
