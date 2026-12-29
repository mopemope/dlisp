use cranelift::prelude::*;
use cranelift_module::{FuncId, Linkage, Module};

#[derive(Clone, Copy)]
pub struct BuiltinDefinitions {
    pub printf: FuncId,
    pub dlisp_spawn: FuncId,
    pub dlisp_sleep: FuncId,
    pub gc_malloc: FuncId,
    pub dlisp_make_int: FuncId,
    pub dlisp_reserve_symbol_ids: FuncId,
    pub dlisp_builtin_function: FuncId,
    pub dlisp_make_string: FuncId,
    pub dlisp_make_symbol: FuncId,
    pub dlisp_make_keyword: FuncId,
    pub dlisp_make_closure: FuncId,
    pub dlisp_make_compiled_closure: FuncId,
    pub dlisp_call_closure: FuncId,
    pub dlisp_call_user_main: FuncId,
    pub dlisp_make_map: FuncId,
    pub dlisp_map_assoc: FuncId,
    pub dlisp_map_get: FuncId,
    pub dlisp_keys: FuncId,
    pub dlisp_vals: FuncId,
    pub dlisp_contains: FuncId,
    pub dlisp_dissoc: FuncId,
    pub dlisp_merge: FuncId,
    pub dlisp_select_keys: FuncId,
    pub dlisp_get: FuncId,
    pub dlisp_callback_eval: FuncId,
    pub dlisp_make_cons: FuncId,
    pub dlisp_cons: FuncId,
    pub dlisp_make_float: FuncId,
    pub dlisp_make_bool: FuncId,
    pub dlisp_make_nil: FuncId,
    pub dlisp_make_empty_list: FuncId,
    pub dlisp_car: FuncId,
    pub dlisp_cdr: FuncId,
    pub dlisp_vector_to_list: FuncId,
    pub dlisp_some: FuncId,
    pub dlisp_every: FuncId,
    pub dlisp_find: FuncId,
    pub dlisp_for_each: FuncId,
    pub dlisp_print: FuncId,
    pub dlisp_add: FuncId,
    pub dlisp_require_number: FuncId,
    pub dlisp_require_dotimes_count: FuncId,
    pub dlisp_require_binding_list: FuncId,
    pub dlisp_sub: FuncId,
    pub dlisp_mul: FuncId,
    pub dlisp_gt: FuncId,
    pub dlisp_is_truthy: FuncId,
    pub dlisp_lt: FuncId,
    pub dlisp_eq: FuncId,
    pub dlisp_read_file: FuncId,
    pub dlisp_read_line: FuncId,
    pub dlisp_read_stdin: FuncId,
    pub dlisp_tcp_listen: FuncId,
    pub dlisp_tcp_local_addr: FuncId,
    pub dlisp_tcp_accept: FuncId,
    pub dlisp_tcp_read_line: FuncId,
    pub dlisp_http_negotiate: FuncId,
    pub dlisp_http2_next: FuncId,
    pub dlisp_http3_listen: FuncId,
    pub dlisp_http_settings: FuncId,
    pub dlisp_http_pool: FuncId,
    pub dlisp_http_cancel: FuncId,
    pub dlisp_http_timeouts: FuncId,
    pub dlisp_http_draining: FuncId,
    pub dlisp_http_shutdown: FuncId,
    pub dlisp_http_alt_svc: FuncId,
    pub dlisp_https_listen: FuncId,
    pub dlisp_http_stream_open: FuncId,
    pub dlisp_websocket_write_part: FuncId,
    pub dlisp_websocket_read_part: FuncId,
    pub dlisp_http_stream_write: FuncId,
    pub dlisp_websocket_write: FuncId,
    pub dlisp_websocket_read: FuncId,
    pub dlisp_websocket_open: FuncId,
    pub dlisp_http_body_next: FuncId,
    pub dlisp_http_body_open: FuncId,
    pub dlisp_http2_reply: FuncId,
    pub dlisp_tls_listen: FuncId,
    pub dlisp_http_read_line: FuncId,
    pub dlisp_http_read_chunks: FuncId,
    pub dlisp_http_write_chunk: FuncId,
    pub dlisp_tcp_read_bytes: FuncId,
    pub dlisp_tcp_write_bytes: FuncId,
    pub dlisp_tcp_write: FuncId,
    pub dlisp_tcp_write_line: FuncId,
    pub dlisp_tcp_close: FuncId,
    pub dlisp_string_byte_length: FuncId,
    pub dlisp_write_file: FuncId,
    pub dlisp_convert_records: FuncId,
    pub dlisp_json_parse: FuncId,
    pub dlisp_json_parse_function: FuncId,
    pub dlisp_json_stringify: FuncId,
    pub dlisp_json_stringify_function: FuncId,
    pub dlisp_make_vector: FuncId,
    pub dlisp_vector_push: FuncId,
    pub dlisp_vector_get: FuncId,
    pub dlisp_vector_count: FuncId,
    pub dlisp_vector_copy: FuncId,
    pub dlisp_conj: FuncId,
    pub dlisp_map: FuncId,
    pub dlisp_map_indexed: FuncId,
    pub dlisp_map_keys: FuncId,
    pub dlisp_map_vals: FuncId,
    pub dlisp_update_get: FuncId,
    pub dlisp_apply: FuncId,
    pub dlisp_txn_apply: FuncId,
    pub dlisp_sort_by: FuncId,
    pub dlisp_zip: FuncId,
    pub dlisp_filter: FuncId,
    pub dlisp_reduce: FuncId,
    pub dlisp_reduce_json_lines: FuncId,
    pub dlisp_map_json_lines: FuncId,
    pub dlisp_filter_json_lines: FuncId,
    pub dlisp_generate_json_lines: FuncId,
    pub dlisp_reduce_csv: FuncId,
    pub dlisp_map_csv: FuncId,
    pub dlisp_filter_csv: FuncId,
    pub dlisp_generate_csv: FuncId,
    pub dlisp_reduce_tsv: FuncId,
    pub dlisp_map_tsv: FuncId,
    pub dlisp_filter_tsv: FuncId,
    pub dlisp_generate_tsv: FuncId,
    // Phase 2 additions
    pub dlisp_div: FuncId,
    pub dlisp_mod: FuncId,
    pub dlisp_gte: FuncId,
    pub dlisp_lte: FuncId,
    pub dlisp_neq: FuncId,
    pub dlisp_str: FuncId,
    pub dlisp_string_length: FuncId,
    pub dlisp_substring: FuncId,
    pub dlisp_string_append: FuncId,
    pub dlisp_nil_p: FuncId,
    pub dlisp_list_p: FuncId,
    pub dlisp_number_p: FuncId,
    pub dlisp_string_p: FuncId,
    pub dlisp_symbol_p: FuncId,
    pub dlisp_keyword_p: FuncId,
    pub dlisp_map_p: FuncId,
    pub dlisp_vector_p: FuncId,
    pub dlisp_type_of: FuncId,
    // Phase 3 additions (IO/SYS/OS)
    pub dlisp_file_exists: FuncId,
    pub dlisp_is_dir: FuncId,
    pub dlisp_is_file: FuncId,
    pub dlisp_list_dir: FuncId,
    pub dlisp_delete_file: FuncId,
    pub dlisp_getenv: FuncId,
    pub dlisp_setenv: FuncId,
    pub dlisp_cwd: FuncId,
    pub dlisp_set_cwd: FuncId,
    pub dlisp_args: FuncId,
    pub dlisp_script_args: FuncId,
    pub dlisp_exit: FuncId,
    pub dlisp_sh: FuncId,
    // Compiled list helpers
    pub dlisp_append: FuncId,
    pub dlisp_reverse: FuncId,
    pub dlisp_last: FuncId,
    pub dlisp_butlast: FuncId,
    pub dlisp_flatten: FuncId,
    pub dlisp_take: FuncId,
    pub dlisp_drop: FuncId,
    pub dlisp_is_empty: FuncId,
    // Compiled string helpers
    pub dlisp_string_split: FuncId,
    pub dlisp_string_replace: FuncId,
    pub dlisp_string_upper: FuncId,
    pub dlisp_string_lower: FuncId,
    pub dlisp_string_trim: FuncId,
    pub dlisp_string_trim_left: FuncId,
    pub dlisp_string_trim_right: FuncId,
    pub dlisp_string_starts_with: FuncId,
    pub dlisp_string_ends_with: FuncId,
    pub dlisp_string_contains: FuncId,
    pub dlisp_string_index_of: FuncId,
    pub dlisp_string_to_number: FuncId,
    pub dlisp_number_to_string: FuncId,
    pub dlisp_char_at: FuncId,
    // Concurrency
    pub dlisp_chan_new: FuncId,
    pub dlisp_chan_send: FuncId,
    pub dlisp_chan_recv: FuncId,
    pub dlisp_chan_try_recv: FuncId,
    pub dlisp_chan_close: FuncId,
    pub dlisp_channel_p: FuncId,
    pub dlisp_atom_new: FuncId,
    pub dlisp_atom_deref: FuncId,
    pub dlisp_atom_reset: FuncId,
    pub dlisp_atom_p: FuncId,
    // Errors (try/throw)
    pub dlisp_check_stack: FuncId,
    pub dlisp_loop_checkpoint: FuncId,
    pub dlisp_throw_sentinel: FuncId,
    pub dlisp_thrown_pending: FuncId,
    pub dlisp_take_thrown: FuncId,
    pub dlisp_throw: FuncId,
    pub dlisp_record_location: FuncId,
    pub dlisp_make_error: FuncId,
    pub dlisp_error_p: FuncId,
    pub dlisp_error_value: FuncId,
}

pub fn declare_builtins<M: Module>(module: &mut M) -> Result<BuiltinDefinitions, String> {
    let int = module.target_config().pointer_type();

    let mut sig = module.make_signature();
    sig.params.push(AbiParam::new(int));
    sig.params.push(AbiParam::new(int));
    sig.returns.push(AbiParam::new(types::I32));
    let printf_id = module
        .declare_function("printf", Linkage::Import, &sig)
        .map_err(|e| e.to_string())?;

    // dlisp_spawn(DlispValue*)
    let mut spawn_sig = module.make_signature();
    spawn_sig.params.push(AbiParam::new(int));
    let spawn_id = module
        .declare_function("dlisp_spawn", Linkage::Import, &spawn_sig)
        .map_err(|e| e.to_string())?;

    let mut sleep_sig = module.make_signature();
    sleep_sig.params.push(AbiParam::new(int));
    sleep_sig.returns.push(AbiParam::new(int));
    let sleep_id = module
        .declare_function("dlisp_sleep", Linkage::Import, &sleep_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_gc_malloc(size_t) -> void*
    let mut malloc_sig = module.make_signature();
    malloc_sig.params.push(AbiParam::new(int));
    malloc_sig.returns.push(AbiParam::new(int));
    let malloc_id = module
        .declare_function("dlisp_gc_malloc", Linkage::Import, &malloc_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_make_int(i64) -> DlispValue*
    let mut make_int_sig = module.make_signature();
    make_int_sig.params.push(AbiParam::new(types::I64));
    make_int_sig.returns.push(AbiParam::new(int));
    let mut reserve_sig = module.make_signature();
    reserve_sig.params.push(AbiParam::new(types::I64));
    let reserve_id = module
        .declare_function("dlisp_reserve_symbol_ids", Linkage::Import, &reserve_sig)
        .map_err(|e| e.to_string())?;
    let builtin_function_id = module
        .declare_function("dlisp_builtin_function", Linkage::Import, &make_int_sig)
        .map_err(|e| e.to_string())?;
    let make_int_id = module
        .declare_function("dlisp_make_int", Linkage::Import, &make_int_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_make_string(char*) -> DlispValue*
    let mut make_string_sig = module.make_signature();
    make_string_sig.params.push(AbiParam::new(int));
    make_string_sig.returns.push(AbiParam::new(int));
    let make_string_id = module
        .declare_function("dlisp_make_string", Linkage::Import, &make_string_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_make_symbol(char*) -> DlispValue*
    let mut make_symbol_sig = module.make_signature();
    make_symbol_sig.params.push(AbiParam::new(int));
    make_symbol_sig.returns.push(AbiParam::new(int));
    let make_symbol_id = module
        .declare_function("dlisp_make_symbol", Linkage::Import, &make_symbol_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_make_keyword(char*) -> DlispValue*
    let make_keyword_id = module
        .declare_function("dlisp_make_keyword", Linkage::Import, &make_symbol_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_make_closure(DlispValue*, void*) -> DlispValue*
    let mut make_closure_sig = module.make_signature();
    make_closure_sig.params.push(AbiParam::new(int));
    make_closure_sig.params.push(AbiParam::new(int));
    make_closure_sig.returns.push(AbiParam::new(int));
    let make_closure_id = module
        .declare_function("dlisp_make_closure", Linkage::Import, &make_closure_sig)
        .map_err(|e| e.to_string())?;

    let mut closig = module.make_signature();
    closig.params.push(AbiParam::new(int));
    closig.params.push(AbiParam::new(int));
    closig.params.push(AbiParam::new(types::I64));
    closig.params.push(AbiParam::new(int));
    closig.params.push(AbiParam::new(int));
    closig.params.push(AbiParam::new(types::I64));
    // Rust's C ABI expects boolean arguments to be zero-extended.
    closig.params.push(AbiParam::new(types::I8).uext());
    closig.returns.push(AbiParam::new(int));
    let closure_id = module
        .declare_function("dlisp_make_compiled_closure", Linkage::Import, &closig)
        .map_err(|e| e.to_string())?;

    let mut call_sig = module.make_signature();
    call_sig.params.push(AbiParam::new(int));
    call_sig.params.push(AbiParam::new(int));
    call_sig.params.push(AbiParam::new(types::I64));
    call_sig.returns.push(AbiParam::new(int));
    let call_closure_id = module
        .declare_function("dlisp_call_closure", Linkage::Import, &call_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_make_cons(DlispValue*, DlispValue*) -> DlispValue*
    let mut make_cons_sig = module.make_signature();
    make_cons_sig.params.push(AbiParam::new(int));
    make_cons_sig.params.push(AbiParam::new(int));
    make_cons_sig.returns.push(AbiParam::new(int));
    let callback_eval_id = module
        .declare_function("dlisp_callback_eval", Linkage::Import, &call_sig)
        .map_err(|e| e.to_string())?;
    let make_cons_id = module
        .declare_function("dlisp_make_cons", Linkage::Import, &make_cons_sig)
        .map_err(|e| e.to_string())?;
    let cons_id = module
        .declare_function("dlisp_cons", Linkage::Import, &make_cons_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_make_float(f64) -> DlispValue*
    let mut make_float_sig = module.make_signature();
    make_float_sig.params.push(AbiParam::new(types::F64));
    make_float_sig.returns.push(AbiParam::new(int));
    let make_float_id = module
        .declare_function("dlisp_make_float", Linkage::Import, &make_float_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_make_bool(bool) -> DlispValue*
    let mut make_bool_sig = module.make_signature();
    make_bool_sig.params.push(AbiParam::new(types::I8).uext());
    make_bool_sig.returns.push(AbiParam::new(int));
    let make_bool_id = module
        .declare_function("dlisp_make_bool", Linkage::Import, &make_bool_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_make_nil() -> DlispValue*
    let mut nil_sig = module.make_signature();
    nil_sig.returns.push(AbiParam::new(int));
    let make_nil_id = module
        .declare_function("dlisp_make_nil", Linkage::Import, &nil_sig)
        .map_err(|e| e.to_string())?;

    let empty_list_id = module
        .declare_function("dlisp_make_empty_list", Linkage::Import, &nil_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_make_vector(capacity: usize) -> DlispValue*
    let mut make_vector_sig = module.make_signature();
    make_vector_sig.params.push(AbiParam::new(int)); // capacity
    make_vector_sig.returns.push(AbiParam::new(int));
    let make_vector_id = module
        .declare_function("dlisp_make_vector", Linkage::Import, &make_vector_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_make_map() -> DlispValue*
    let mut make_map_sig = module.make_signature();
    make_map_sig.returns.push(AbiParam::new(int));
    let make_map_id = module
        .declare_function("dlisp_make_map", Linkage::Import, &make_map_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_vector_push(vec: DlispValue*, val: DlispValue*)
    let mut vector_push_sig = module.make_signature();
    vector_push_sig.params.push(AbiParam::new(int));
    vector_push_sig.params.push(AbiParam::new(int));
    let vector_push_id = module
        .declare_function("dlisp_vector_push", Linkage::Import, &vector_push_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_vector_get(collection: DlispValue*, index: DlispValue*) -> DlispValue*
    let mut vector_get_sig = module.make_signature();
    vector_get_sig.params.push(AbiParam::new(int));
    vector_get_sig.params.push(AbiParam::new(int));
    vector_get_sig.returns.push(AbiParam::new(int));
    let vector_get_id = module
        .declare_function("dlisp_vector_get", Linkage::Import, &vector_get_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_vector_count(vec: DlispValue*) -> DlispValue*
    let mut vector_count_sig = module.make_signature();
    vector_count_sig.params.push(AbiParam::new(int));
    vector_count_sig.returns.push(AbiParam::new(int));
    let vector_count_id = module
        .declare_function("dlisp_vector_count", Linkage::Import, &vector_count_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_vector_copy(vec: DlispValue*) -> DlispValue*
    let mut vector_copy_sig = module.make_signature();
    vector_copy_sig.params.push(AbiParam::new(int));
    vector_copy_sig.returns.push(AbiParam::new(int));
    let vector_copy_id = module
        .declare_function("dlisp_vector_copy", Linkage::Import, &vector_copy_sig)
        .map_err(|e| e.to_string())?;

    let mut conj_sig = module.make_signature();
    conj_sig.params.push(AbiParam::new(int));
    conj_sig.params.push(AbiParam::new(int));
    conj_sig.returns.push(AbiParam::new(int));
    let conj_id = module
        .declare_function("dlisp_conj", Linkage::Import, &conj_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_print(DlispValue*)
    let mut print_sig = module.make_signature();
    print_sig.params.push(AbiParam::new(int));
    let print_id = module
        .declare_function("dlisp_print", Linkage::Import, &print_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_car(DlispValue*) -> DlispValue*
    let mut car_sig = module.make_signature();
    car_sig.params.push(AbiParam::new(int));
    car_sig.returns.push(AbiParam::new(int));
    let call_user_main_id = module
        .declare_function("dlisp_call_user_main", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let car_id = module
        .declare_function("dlisp_car", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let require_number_id = module
        .declare_function("dlisp_require_number", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let require_binding_list_id = module
        .declare_function("dlisp_require_binding_list", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let require_dotimes_count_id = module
        .declare_function("dlisp_require_dotimes_count", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_cdr(DlispValue*) -> DlispValue*
    let mut cdr_sig = module.make_signature();
    cdr_sig.params.push(AbiParam::new(int));
    cdr_sig.returns.push(AbiParam::new(int));
    let cdr_id = module
        .declare_function("dlisp_cdr", Linkage::Import, &cdr_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_vector_to_list(DlispValue*) -> DlispValue*
    let mut vector_to_list_sig = module.make_signature();
    vector_to_list_sig.params.push(AbiParam::new(int));
    vector_to_list_sig.returns.push(AbiParam::new(int));
    let vector_to_list_id = module
        .declare_function("dlisp_vector_to_list", Linkage::Import, &vector_to_list_sig)
        .map_err(|e| e.to_string())?;

    // Higher-order predicates: (DlispValue*, DlispValue*) -> DlispValue*
    let mut some_sig = module.make_signature();
    some_sig.params.push(AbiParam::new(int));
    some_sig.params.push(AbiParam::new(int));
    some_sig.returns.push(AbiParam::new(int));
    let some_id = module
        .declare_function("dlisp_some", Linkage::Import, &some_sig)
        .map_err(|e| e.to_string())?;

    let every_id = module
        .declare_function("dlisp_every", Linkage::Import, &some_sig)
        .map_err(|e| e.to_string())?;

    let find_id = module
        .declare_function("dlisp_find", Linkage::Import, &some_sig)
        .map_err(|e| e.to_string())?;

    let for_each_id = module
        .declare_function("dlisp_for_each", Linkage::Import, &some_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_map_assoc(DlispValue*, DlispValue*, DlispValue*) -> DlispValue*
    let mut map_assoc_sig = module.make_signature();
    map_assoc_sig.params.push(AbiParam::new(int));
    map_assoc_sig.params.push(AbiParam::new(int));
    map_assoc_sig.params.push(AbiParam::new(int));
    map_assoc_sig.returns.push(AbiParam::new(int));
    let map_assoc_id = module
        .declare_function("dlisp_map_assoc", Linkage::Import, &map_assoc_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_map_get(DlispValue*, DlispValue*) -> DlispValue*
    let mut map_get_sig = module.make_signature();
    map_get_sig.params.push(AbiParam::new(int));
    map_get_sig.params.push(AbiParam::new(int));
    map_get_sig.returns.push(AbiParam::new(int));
    let map_get_id = module
        .declare_function("dlisp_map_get", Linkage::Import, &map_get_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_keys(DlispValue*) -> DlispValue*
    let mut keys_sig = module.make_signature();
    keys_sig.params.push(AbiParam::new(int));
    keys_sig.returns.push(AbiParam::new(int));
    let keys_id = module
        .declare_function("dlisp_keys", Linkage::Import, &keys_sig)
        .map_err(|e| e.to_string())?;

    let vals_id = module
        .declare_function("dlisp_vals", Linkage::Import, &keys_sig)
        .map_err(|e| e.to_string())?;
    let contains_id = module
        .declare_function("dlisp_contains", Linkage::Import, &keys_sig)
        .map_err(|e| e.to_string())?;
    let dissoc_id = module
        .declare_function("dlisp_dissoc", Linkage::Import, &keys_sig)
        .map_err(|e| e.to_string())?;
    let merge_id = module
        .declare_function("dlisp_merge", Linkage::Import, &keys_sig)
        .map_err(|e| e.to_string())?;
    let select_keys_id = module
        .declare_function("dlisp_select_keys", Linkage::Import, &keys_sig)
        .map_err(|e| e.to_string())?;

    let mut get_sig = module.make_signature();
    get_sig.params.push(AbiParam::new(int));
    get_sig.params.push(AbiParam::new(int));
    get_sig.params.push(AbiParam::new(int));
    get_sig.returns.push(AbiParam::new(int));
    let get_id = module
        .declare_function("dlisp_get", Linkage::Import, &get_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_map(DlispValue*, DlispValue*) -> DlispValue*
    let mut hof_binary_sig = module.make_signature();
    hof_binary_sig.params.push(AbiParam::new(int));
    hof_binary_sig.params.push(AbiParam::new(int));
    hof_binary_sig.returns.push(AbiParam::new(int));

    let map_id = module
        .declare_function("dlisp_map", Linkage::Import, &hof_binary_sig)
        .map_err(|e| e.to_string())?;

    let map_indexed_id = module
        .declare_function("dlisp_map_indexed", Linkage::Import, &hof_binary_sig)
        .map_err(|e| e.to_string())?;
    let map_keys_id = module
        .declare_function("dlisp_map_keys", Linkage::Import, &hof_binary_sig)
        .map_err(|e| e.to_string())?;
    let map_vals_id = module
        .declare_function("dlisp_map_vals", Linkage::Import, &hof_binary_sig)
        .map_err(|e| e.to_string())?;
    let update_get_id = module
        .declare_function("dlisp_update_get", Linkage::Import, &hof_binary_sig)
        .map_err(|e| e.to_string())?;
    let apply_id = module
        .declare_function("dlisp_apply", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let txn_apply_id = module
        .declare_function("dlisp_txn_apply", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let sort_by_id = module
        .declare_function("dlisp_sort_by", Linkage::Import, &hof_binary_sig)
        .map_err(|e| e.to_string())?;
    let zip_id = module
        .declare_function("dlisp_zip", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    let filter_id = module
        .declare_function("dlisp_filter", Linkage::Import, &hof_binary_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_reduce(DlispValue*, DlispValue*, DlispValue*) -> DlispValue*
    let mut hof_ternary_sig = module.make_signature();
    hof_ternary_sig.params.push(AbiParam::new(int));
    hof_ternary_sig.params.push(AbiParam::new(int));
    hof_ternary_sig.params.push(AbiParam::new(int));
    hof_ternary_sig.returns.push(AbiParam::new(int));

    let reduce_id = module
        .declare_function("dlisp_reduce", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_reduce_json_lines = module
        .declare_function("dlisp_reduce_json_lines", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_map_json_lines = module
        .declare_function("dlisp_map_json_lines", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_filter_json_lines = module
        .declare_function("dlisp_filter_json_lines", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_generate_json_lines = module
        .declare_function(
            "dlisp_generate_json_lines",
            Linkage::Import,
            &hof_ternary_sig,
        )
        .map_err(|e| e.to_string())?;
    let dlisp_reduce_csv = module
        .declare_function("dlisp_reduce_csv", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_map_csv = module
        .declare_function("dlisp_map_csv", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_filter_csv = module
        .declare_function("dlisp_filter_csv", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_generate_csv = module
        .declare_function("dlisp_generate_csv", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_reduce_tsv = module
        .declare_function("dlisp_reduce_tsv", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_map_tsv = module
        .declare_function("dlisp_map_tsv", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_filter_tsv = module
        .declare_function("dlisp_filter_tsv", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_generate_tsv = module
        .declare_function("dlisp_generate_tsv", Linkage::Import, &hof_ternary_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_add(DlispValue*, DlispValue*) -> DlispValue*
    let mut add_sig = module.make_signature();
    add_sig.params.push(AbiParam::new(int));
    add_sig.params.push(AbiParam::new(int));
    add_sig.returns.push(AbiParam::new(int));
    let add_id = module
        .declare_function("dlisp_add", Linkage::Import, &add_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_sub(DlispValue*, DlispValue*) -> DlispValue*
    let mut sub_sig = module.make_signature();
    sub_sig.params.push(AbiParam::new(int));
    sub_sig.params.push(AbiParam::new(int));
    sub_sig.returns.push(AbiParam::new(int));
    let sub_id = module
        .declare_function("dlisp_sub", Linkage::Import, &sub_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_mul(DlispValue*, DlispValue*) -> DlispValue*
    let mut mul_sig = module.make_signature();
    mul_sig.params.push(AbiParam::new(int));
    mul_sig.params.push(AbiParam::new(int));
    mul_sig.returns.push(AbiParam::new(int));
    let mul_id = module
        .declare_function("dlisp_mul", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_gt(DlispValue*, DlispValue*) -> DlispValue*
    let mut gt_sig = module.make_signature();
    gt_sig.params.push(AbiParam::new(int));
    gt_sig.params.push(AbiParam::new(int));
    gt_sig.returns.push(AbiParam::new(int));
    let gt_id = module
        .declare_function("dlisp_gt", Linkage::Import, &gt_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_lt(DlispValue*, DlispValue*) -> DlispValue*
    let mut lt_sig = module.make_signature();
    lt_sig.params.push(AbiParam::new(int));
    lt_sig.params.push(AbiParam::new(int));
    lt_sig.returns.push(AbiParam::new(int));
    let lt_id = module
        .declare_function("dlisp_lt", Linkage::Import, &lt_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_eq(DlispValue*, DlispValue*) -> DlispValue*
    let mut eq_sig = module.make_signature();
    eq_sig.params.push(AbiParam::new(int));
    eq_sig.params.push(AbiParam::new(int));
    eq_sig.returns.push(AbiParam::new(int));
    let eq_id = module
        .declare_function("dlisp_eq", Linkage::Import, &eq_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_is_truthy(DlispValue*) -> i32 (c_int)
    let mut truthy_sig = module.make_signature();
    truthy_sig.params.push(AbiParam::new(int));
    truthy_sig.returns.push(AbiParam::new(types::I32));
    let truthy_id = module
        .declare_function("dlisp_is_truthy", Linkage::Import, &truthy_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_read_file(DlispValue*) -> DlispValue*
    let mut read_file_sig = module.make_signature();
    read_file_sig.params.push(AbiParam::new(int));
    read_file_sig.returns.push(AbiParam::new(int));
    let read_file_id = module
        .declare_function("dlisp_read_file", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let read_line_id = module
        .declare_function("dlisp_read_line", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let read_stdin_id = module
        .declare_function("dlisp_read_stdin", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let tcp_listen_id = module
        .declare_function("dlisp_tcp_listen", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let tcp_local_addr_id = module
        .declare_function("dlisp_tcp_local_addr", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let tcp_accept_id = module
        .declare_function("dlisp_tcp_accept", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let tcp_read_line_id = module
        .declare_function("dlisp_tcp_read_line", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_negotiate_id = module
        .declare_function("dlisp_http_negotiate", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_body_open_id = module
        .declare_function("dlisp_http_body_open", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_body_next_id = module
        .declare_function("dlisp_http_body_next", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let websocket_open_id = module
        .declare_function("dlisp_websocket_open", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let websocket_read_id = module
        .declare_function("dlisp_websocket_read", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let websocket_write_id = module
        .declare_function("dlisp_websocket_write", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_stream_write_id = module
        .declare_function("dlisp_http_stream_write", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let websocket_read_part_id = module
        .declare_function("dlisp_websocket_read_part", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let websocket_write_part_id = module
        .declare_function(
            "dlisp_websocket_write_part",
            Linkage::Import,
            &read_file_sig,
        )
        .map_err(|e| e.to_string())?;
    let http_stream_open_id = module
        .declare_function("dlisp_http_stream_open", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http3_listen_id = module
        .declare_function("dlisp_http3_listen", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_settings_id = module
        .declare_function("dlisp_http_settings", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_pool_id = module
        .declare_function("dlisp_http_pool", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_cancel_id = module
        .declare_function("dlisp_http_cancel", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_timeouts_id = module
        .declare_function("dlisp_http_timeouts", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_draining_id = module
        .declare_function("dlisp_http_draining", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_shutdown_id = module
        .declare_function("dlisp_http_shutdown", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_alt_svc_id = module
        .declare_function("dlisp_http_alt_svc", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let https_listen_id = module
        .declare_function("dlisp_https_listen", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http2_next_id = module
        .declare_function("dlisp_http2_next", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http2_reply_id = module
        .declare_function("dlisp_http2_reply", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let tls_listen_id = module
        .declare_function("dlisp_tls_listen", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_read_line_id = module
        .declare_function("dlisp_http_read_line", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_read_chunks_id = module
        .declare_function("dlisp_http_read_chunks", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let http_write_chunk_id = module
        .declare_function("dlisp_http_write_chunk", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let tcp_read_bytes_id = module
        .declare_function("dlisp_tcp_read_bytes", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let tcp_write_bytes_id = module
        .declare_function("dlisp_tcp_write_bytes", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let tcp_write_id = module
        .declare_function("dlisp_tcp_write", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let tcp_write_line_id = module
        .declare_function("dlisp_tcp_write_line", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let tcp_close_id = module
        .declare_function("dlisp_tcp_close", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let string_byte_length_id = module
        .declare_function("dlisp_string_byte_length", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let write_file_id = module
        .declare_function("dlisp_write_file", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let dlisp_convert_records = module
        .declare_function("dlisp_convert_records", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let json_parse_id = module
        .declare_function("dlisp_json_parse", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let json_parse_function_id = module
        .declare_function("dlisp_json_parse_function", Linkage::Import, &nil_sig)
        .map_err(|e| e.to_string())?;
    let json_stringify_id = module
        .declare_function("dlisp_json_stringify", Linkage::Import, &read_file_sig)
        .map_err(|e| e.to_string())?;
    let json_stringify_function_id = module
        .declare_function("dlisp_json_stringify_function", Linkage::Import, &nil_sig)
        .map_err(|e| e.to_string())?;

    // --- Phase 2 Additions ---

    // dlisp_div(DlispValue*, DlispValue*) -> DlispValue*
    let div_id = module
        .declare_function("dlisp_div", Linkage::Import, &mul_sig) // Reuse binary sig
        .map_err(|e| e.to_string())?;

    // dlisp_mod(DlispValue*, DlispValue*) -> DlispValue*
    let mod_id = module
        .declare_function("dlisp_mod", Linkage::Import, &mul_sig) // Reuse binary sig
        .map_err(|e| e.to_string())?;

    // dlisp_gte(DlispValue*, DlispValue*) -> DlispValue*
    let gte_id = module
        .declare_function("dlisp_gte", Linkage::Import, &mul_sig) // Reuse binary sig
        .map_err(|e| e.to_string())?;

    // dlisp_lte(DlispValue*, DlispValue*) -> DlispValue*
    let lte_id = module
        .declare_function("dlisp_lte", Linkage::Import, &mul_sig) // Reuse binary sig
        .map_err(|e| e.to_string())?;

    // dlisp_neq(DlispValue*, DlispValue*) -> DlispValue*
    let neq_id = module
        .declare_function("dlisp_neq", Linkage::Import, &mul_sig) // Reuse binary sig
        .map_err(|e| e.to_string())?;

    // dlisp_str(DlispValue*) -> DlispValue*
    let str_id = module
        .declare_function("dlisp_str", Linkage::Import, &car_sig) // Reuse unary sig
        .map_err(|e| e.to_string())?;

    // dlisp_string_length(DlispValue*) -> DlispValue*
    let string_length_id = module
        .declare_function("dlisp_string_length", Linkage::Import, &car_sig) // Reuse unary sig
        .map_err(|e| e.to_string())?;

    // dlisp_substring(DlispValue*, DlispValue*, DlispValue*) -> DlispValue*
    let mut substring_sig = module.make_signature();
    substring_sig.params.push(AbiParam::new(int));
    substring_sig.params.push(AbiParam::new(int));
    substring_sig.params.push(AbiParam::new(int));
    substring_sig.returns.push(AbiParam::new(int));
    let substring_id = module
        .declare_function("dlisp_substring", Linkage::Import, &substring_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_string_append(DlispValue*, DlispValue*) -> DlispValue*
    let string_append_id = module
        .declare_function("dlisp_string_append", Linkage::Import, &mul_sig) // Reuse binary sig
        .map_err(|e| e.to_string())?;

    // Compiled list helpers
    let append_id = module
        .declare_function("dlisp_append", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;

    let reverse_id = module
        .declare_function("dlisp_reverse", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    let last_id = module
        .declare_function("dlisp_last", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    let butlast_id = module
        .declare_function("dlisp_butlast", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    let flatten_id = module
        .declare_function("dlisp_flatten", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    let take_id = module
        .declare_function("dlisp_take", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;

    let drop_id = module
        .declare_function("dlisp_drop", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;

    let is_empty_id = module
        .declare_function("dlisp_is_empty", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // Compiled string helpers
    let string_split_id = module
        .declare_function("dlisp_string_split", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;
    let string_replace_id = module
        .declare_function("dlisp_string_replace", Linkage::Import, &substring_sig)
        .map_err(|e| e.to_string())?;
    let string_upper_id = module
        .declare_function("dlisp_string_upper", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let string_lower_id = module
        .declare_function("dlisp_string_lower", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let string_trim_id = module
        .declare_function("dlisp_string_trim", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let string_trim_left_id = module
        .declare_function("dlisp_string_trim_left", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let string_trim_right_id = module
        .declare_function("dlisp_string_trim_right", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let string_starts_with_id = module
        .declare_function("dlisp_string_starts_with", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;
    let string_ends_with_id = module
        .declare_function("dlisp_string_ends_with", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;
    let string_contains_id = module
        .declare_function("dlisp_string_contains", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;
    let string_index_of_id = module
        .declare_function("dlisp_string_index_of", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;
    let string_to_number_id = module
        .declare_function("dlisp_string_to_number", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let number_to_string_id = module
        .declare_function("dlisp_number_to_string", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let char_at_id = module
        .declare_function("dlisp_char_at", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;

    // --- Concurrency ---
    // dlisp_chan_new() -> DlispValue*
    let mut nullary_ret_sig = module.make_signature();
    nullary_ret_sig.returns.push(AbiParam::new(int));
    let chan_new_id = module
        .declare_function("dlisp_chan_new", Linkage::Import, &nullary_ret_sig)
        .map_err(|e| e.to_string())?;
    // dlisp_chan_send(DlispValue*, DlispValue*) -> DlispValue* (bool)
    let chan_send_id = module
        .declare_function("dlisp_chan_send", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;
    // dlisp_chan_recv(DlispValue*) -> DlispValue*
    let chan_recv_id = module
        .declare_function("dlisp_chan_recv", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let chan_try_recv_id = module
        .declare_function("dlisp_chan_try_recv", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let chan_close_id = module
        .declare_function("dlisp_chan_close", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let channel_p_id = module
        .declare_function("dlisp_channel_p", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    // dlisp_atom_new(DlispValue*) -> DlispValue*
    let atom_new_id = module
        .declare_function("dlisp_atom_new", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let atom_deref_id = module
        .declare_function("dlisp_atom_deref", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let atom_reset_id = module
        .declare_function("dlisp_atom_reset", Linkage::Import, &mul_sig)
        .map_err(|e| e.to_string())?;
    let atom_p_id = module
        .declare_function("dlisp_atom_p", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // Predicates (unary)
    let nil_p_id = module
        .declare_function("dlisp_nil_p", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let list_p_id = module
        .declare_function("dlisp_list_p", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let number_p_id = module
        .declare_function("dlisp_number_p", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let string_p_id = module
        .declare_function("dlisp_string_p", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let symbol_p_id = module
        .declare_function("dlisp_symbol_p", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let keyword_p_id = module
        .declare_function("dlisp_keyword_p", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let map_p_id = module
        .declare_function("dlisp_map_p", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let vector_p_id = module
        .declare_function("dlisp_vector_p", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    let type_of_id = module
        .declare_function("dlisp_type_of", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // --- Phase 3 Additions ---

    // dlisp_file_exists(DlispValue*) -> DlispValue*
    let file_exists_id = module
        .declare_function("dlisp_file_exists", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_is_dir(DlispValue*) -> DlispValue*
    let is_dir_id = module
        .declare_function("dlisp_is_dir", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_is_file(DlispValue*) -> DlispValue*
    let is_file_id = module
        .declare_function("dlisp_is_file", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_list_dir(DlispValue*) -> DlispValue*
    let list_dir_id = module
        .declare_function("dlisp_list_dir", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_delete_file(DlispValue*) -> DlispValue*
    let delete_file_id = module
        .declare_function("dlisp_delete_file", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_getenv(DlispValue*) -> DlispValue*
    let getenv_id = module
        .declare_function("dlisp_getenv", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_setenv(DlispValue*, DlispValue*) -> DlispValue*
    let setenv_id = module
        .declare_function("dlisp_setenv", Linkage::Import, &mul_sig) // Reuse binary sig
        .map_err(|e| e.to_string())?;

    // dlisp_cwd() -> DlispValue*
    let mut cwd_sig = module.make_signature();
    cwd_sig.returns.push(AbiParam::new(int));
    let cwd_id = module
        .declare_function("dlisp_cwd", Linkage::Import, &cwd_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_set_cwd(DlispValue*) -> DlispValue*
    let set_cwd_id = module
        .declare_function("dlisp_set_cwd", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_args() -> DlispValue*
    let mut args_sig = module.make_signature();
    args_sig.returns.push(AbiParam::new(int));
    let args_id = module
        .declare_function("dlisp_args", Linkage::Import, &args_sig)
        .map_err(|e| e.to_string())?;
    let script_args_id = module
        .declare_function("dlisp_script_args", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_exit(DlispValue*) -> DlispValue*
    let exit_id = module
        .declare_function("dlisp_exit", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // dlisp_sh(DlispValue*) -> DlispValue*
    let sh_id = module
        .declare_function("dlisp_sh", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    // Errors (try/throw)
    let check_stack_id = module
        .declare_function("dlisp_check_stack", Linkage::Import, &args_sig)
        .map_err(|e| e.to_string())?;
    let loop_checkpoint_id = module
        .declare_function("dlisp_loop_checkpoint", Linkage::Import, &args_sig)
        .map_err(|e| e.to_string())?;
    let throw_sentinel_id = module
        .declare_function("dlisp_throw_sentinel", Linkage::Import, &args_sig)
        .map_err(|e| e.to_string())?;
    // dlisp_thrown_pending() -> i64
    let mut thrown_pending_sig = module.make_signature();
    thrown_pending_sig.returns.push(AbiParam::new(types::I64));
    let thrown_pending_id = module
        .declare_function("dlisp_thrown_pending", Linkage::Import, &thrown_pending_sig)
        .map_err(|e| e.to_string())?;
    // dlisp_take_thrown() -> DlispValue*
    let take_thrown_id = module
        .declare_function("dlisp_take_thrown", Linkage::Import, &args_sig)
        .map_err(|e| e.to_string())?;
    let mut location_sig = module.make_signature();
    location_sig.params.push(AbiParam::new(int));
    location_sig.params.push(AbiParam::new(types::I64));
    location_sig.params.push(AbiParam::new(types::I64));
    location_sig.params.push(AbiParam::new(types::I64));
    location_sig.params.push(AbiParam::new(types::I64));
    let location_id = module
        .declare_function("dlisp_record_location", Linkage::Import, &location_sig)
        .map_err(|e| e.to_string())?;
    // dlisp_throw(DlispValue*) -> DlispValue* (returns the sentinel)
    let throw_id = module
        .declare_function("dlisp_throw", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    // dlisp_make_error(DlispValue*) -> DlispValue*
    let make_error_id = module
        .declare_function("dlisp_make_error", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    // dlisp_error_p(DlispValue*) -> DlispValue* (Bool)
    let error_p_id = module
        .declare_function("dlisp_error_p", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;
    // dlisp_error_value(DlispValue*) -> DlispValue*
    let error_value_id = module
        .declare_function("dlisp_error_value", Linkage::Import, &car_sig)
        .map_err(|e| e.to_string())?;

    Ok(BuiltinDefinitions {
        printf: printf_id,
        dlisp_spawn: spawn_id,
        dlisp_sleep: sleep_id,
        gc_malloc: malloc_id,
        dlisp_make_int: make_int_id,
        dlisp_reserve_symbol_ids: reserve_id,
        dlisp_builtin_function: builtin_function_id,
        dlisp_make_string: make_string_id,
        dlisp_make_symbol: make_symbol_id,
        dlisp_make_keyword: make_keyword_id,
        dlisp_make_closure: make_closure_id,
        dlisp_make_compiled_closure: closure_id,
        dlisp_call_closure: call_closure_id,
        dlisp_call_user_main: call_user_main_id,
        dlisp_make_map: make_map_id,
        dlisp_map_assoc: map_assoc_id,
        dlisp_map_get: map_get_id,
        dlisp_keys: keys_id,
        dlisp_vals: vals_id,
        dlisp_contains: contains_id,
        dlisp_dissoc: dissoc_id,
        dlisp_merge: merge_id,
        dlisp_select_keys: select_keys_id,
        dlisp_get: get_id,
        dlisp_callback_eval: callback_eval_id,
        dlisp_make_cons: make_cons_id,
        dlisp_cons: cons_id,
        dlisp_make_float: make_float_id,
        dlisp_make_bool: make_bool_id,
        dlisp_make_nil: make_nil_id,
        dlisp_make_empty_list: empty_list_id,
        dlisp_car: car_id,
        dlisp_cdr: cdr_id,
        dlisp_vector_to_list: vector_to_list_id,
        dlisp_some: some_id,
        dlisp_every: every_id,
        dlisp_find: find_id,
        dlisp_for_each: for_each_id,
        dlisp_print: print_id,
        dlisp_add: add_id,
        dlisp_require_number: require_number_id,
        dlisp_require_dotimes_count: require_dotimes_count_id,
        dlisp_require_binding_list: require_binding_list_id,
        dlisp_sub: sub_id,
        dlisp_mul: mul_id,
        dlisp_gt: gt_id,
        dlisp_is_truthy: truthy_id,
        dlisp_lt: lt_id,
        dlisp_eq: eq_id,
        dlisp_read_file: read_file_id,
        dlisp_read_line: read_line_id,
        dlisp_read_stdin: read_stdin_id,
        dlisp_tcp_listen: tcp_listen_id,
        dlisp_tcp_local_addr: tcp_local_addr_id,
        dlisp_tcp_accept: tcp_accept_id,
        dlisp_tcp_read_line: tcp_read_line_id,
        dlisp_http_negotiate: http_negotiate_id,
        dlisp_http2_next: http2_next_id,
        dlisp_http3_listen: http3_listen_id,
        dlisp_http_settings: http_settings_id,
        dlisp_http_pool: http_pool_id,
        dlisp_http_cancel: http_cancel_id,
        dlisp_http_timeouts: http_timeouts_id,
        dlisp_http_draining: http_draining_id,
        dlisp_http_shutdown: http_shutdown_id,
        dlisp_http_alt_svc: http_alt_svc_id,
        dlisp_https_listen: https_listen_id,
        dlisp_http_stream_open: http_stream_open_id,
        dlisp_websocket_write_part: websocket_write_part_id,
        dlisp_websocket_read_part: websocket_read_part_id,
        dlisp_http_stream_write: http_stream_write_id,
        dlisp_websocket_write: websocket_write_id,
        dlisp_websocket_read: websocket_read_id,
        dlisp_websocket_open: websocket_open_id,
        dlisp_http_body_next: http_body_next_id,
        dlisp_http_body_open: http_body_open_id,
        dlisp_http2_reply: http2_reply_id,
        dlisp_tls_listen: tls_listen_id,
        dlisp_http_read_line: http_read_line_id,
        dlisp_http_read_chunks: http_read_chunks_id,
        dlisp_http_write_chunk: http_write_chunk_id,
        dlisp_tcp_read_bytes: tcp_read_bytes_id,
        dlisp_tcp_write_bytes: tcp_write_bytes_id,
        dlisp_tcp_write: tcp_write_id,
        dlisp_tcp_write_line: tcp_write_line_id,
        dlisp_tcp_close: tcp_close_id,
        dlisp_string_byte_length: string_byte_length_id,
        dlisp_write_file: write_file_id,
        dlisp_convert_records,
        dlisp_json_parse: json_parse_id,
        dlisp_json_parse_function: json_parse_function_id,
        dlisp_json_stringify: json_stringify_id,
        dlisp_json_stringify_function: json_stringify_function_id,
        dlisp_make_vector: make_vector_id,
        dlisp_vector_push: vector_push_id,
        dlisp_vector_get: vector_get_id,
        dlisp_vector_count: vector_count_id,
        dlisp_vector_copy: vector_copy_id,
        dlisp_conj: conj_id,
        dlisp_div: div_id,
        dlisp_mod: mod_id,
        dlisp_gte: gte_id,
        dlisp_lte: lte_id,
        dlisp_neq: neq_id,
        dlisp_str: str_id,
        dlisp_string_length: string_length_id,
        dlisp_substring: substring_id,
        dlisp_string_append: string_append_id,
        dlisp_nil_p: nil_p_id,
        dlisp_list_p: list_p_id,
        dlisp_number_p: number_p_id,
        dlisp_string_p: string_p_id,
        dlisp_symbol_p: symbol_p_id,
        dlisp_keyword_p: keyword_p_id,
        dlisp_map_p: map_p_id,
        dlisp_vector_p: vector_p_id,
        dlisp_type_of: type_of_id,
        dlisp_file_exists: file_exists_id,
        dlisp_is_dir: is_dir_id,
        dlisp_is_file: is_file_id,
        dlisp_list_dir: list_dir_id,
        dlisp_delete_file: delete_file_id,
        dlisp_getenv: getenv_id,
        dlisp_setenv: setenv_id,
        dlisp_cwd: cwd_id,
        dlisp_set_cwd: set_cwd_id,
        dlisp_args: args_id,
        dlisp_script_args: script_args_id,
        dlisp_exit: exit_id,
        dlisp_sh: sh_id,
        dlisp_map: map_id,
        dlisp_map_indexed: map_indexed_id,
        dlisp_map_keys: map_keys_id,
        dlisp_map_vals: map_vals_id,
        dlisp_update_get: update_get_id,
        dlisp_apply: apply_id,
        dlisp_txn_apply: txn_apply_id,
        dlisp_sort_by: sort_by_id,
        dlisp_zip: zip_id,
        dlisp_filter: filter_id,
        dlisp_reduce: reduce_id,
        dlisp_reduce_json_lines,
        dlisp_map_json_lines,
        dlisp_filter_json_lines,
        dlisp_generate_json_lines,
        dlisp_reduce_csv,
        dlisp_map_csv,
        dlisp_filter_csv,
        dlisp_generate_csv,
        dlisp_reduce_tsv,
        dlisp_map_tsv,
        dlisp_filter_tsv,
        dlisp_generate_tsv,
        // Compiled list helpers (unary reuse car_sig, binary reuse mul_sig)
        dlisp_append: append_id,
        dlisp_reverse: reverse_id,
        dlisp_last: last_id,
        dlisp_butlast: butlast_id,
        dlisp_flatten: flatten_id,
        dlisp_take: take_id,
        dlisp_drop: drop_id,
        dlisp_is_empty: is_empty_id,
        // Compiled string helpers (unary reuse car_sig, binary reuse mul_sig,
        // ternary reuses substring_sig)
        dlisp_string_split: string_split_id,
        dlisp_string_replace: string_replace_id,
        dlisp_string_upper: string_upper_id,
        dlisp_string_lower: string_lower_id,
        dlisp_string_trim: string_trim_id,
        dlisp_string_trim_left: string_trim_left_id,
        dlisp_string_trim_right: string_trim_right_id,
        dlisp_string_starts_with: string_starts_with_id,
        dlisp_string_ends_with: string_ends_with_id,
        dlisp_string_contains: string_contains_id,
        dlisp_string_index_of: string_index_of_id,
        dlisp_string_to_number: string_to_number_id,
        dlisp_number_to_string: number_to_string_id,
        dlisp_char_at: char_at_id,
        // Concurrency
        dlisp_chan_new: chan_new_id,
        dlisp_chan_send: chan_send_id,
        dlisp_chan_recv: chan_recv_id,
        dlisp_chan_try_recv: chan_try_recv_id,
        dlisp_chan_close: chan_close_id,
        dlisp_channel_p: channel_p_id,
        dlisp_atom_new: atom_new_id,
        dlisp_atom_deref: atom_deref_id,
        dlisp_atom_reset: atom_reset_id,
        dlisp_atom_p: atom_p_id,
        // Errors (try/throw)
        dlisp_check_stack: check_stack_id,
        dlisp_loop_checkpoint: loop_checkpoint_id,
        dlisp_throw_sentinel: throw_sentinel_id,
        dlisp_thrown_pending: thrown_pending_id,
        dlisp_take_thrown: take_thrown_id,
        dlisp_record_location: location_id,
        dlisp_throw: throw_id,
        dlisp_make_error: make_error_id,
        dlisp_error_p: error_p_id,
        dlisp_error_value: error_value_id,
    })
}
