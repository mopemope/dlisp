use crate::ast::Value;
use crate::codegen::context::FunctionTranslationContext;
use cranelift::prelude::{Value as IrValue, *};
use cranelift_module::Module;

use super::control::ensure_open_block;
use cranelift_module::FuncId;

pub fn compile_builtin<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    op: &str,
    list: &[Value],
) -> Result<IrValue, String> {
    match op {
        // Use the same native adapters as function values. This preserves
        // runtime arity errors, left-to-right evaluation and throw sites.
        "string-lines" => ctx.compile_indirect_call(op, list),
        "string-split-whitespace" => ctx.compile_indirect_call(op, list),
        "string-split-once" => ctx.compile_indirect_call(op, list),
        "string-strip-prefix" => ctx.compile_indirect_call(op, list),
        "string-strip-suffix" => ctx.compile_indirect_call(op, list),
        "path-join" => ctx.compile_indirect_call(op, list),
        "path-parent" => ctx.compile_indirect_call(op, list),
        "path-name" => ctx.compile_indirect_call(op, list),
        "path-stem" => ctx.compile_indirect_call(op, list),
        "path-extension" => ctx.compile_indirect_call(op, list),
        "path-absolute?" => ctx.compile_indirect_call(op, list),
        "abs" => ctx.compile_indirect_call(op, list),
        "pow" => ctx.compile_indirect_call(op, list),
        "min" => ctx.compile_indirect_call(op, list),
        "max" => ctx.compile_indirect_call(op, list),
        "hash-set" => ctx.compile_indirect_call(op, list),
        "set" => ctx.compile_indirect_call(op, list),
        "set?" => ctx.compile_indirect_call(op, list),
        "disj" => ctx.compile_indirect_call(op, list),
        "set-items" => ctx.compile_indirect_call(op, list),
        "ref" => ctx.compile_indirect_call(op, list),
        "ref?" => ctx.compile_indirect_call(op, list),
        "task" => ctx.compile_indirect_call(op, list),
        "task-timeout" => ctx.compile_indirect_call(op, list),
        "await" => ctx.compile_indirect_call(op, list),
        "pmap" => ctx.compile_indirect_call(op, list),
        "join" => ctx.compile_indirect_call(op, list),
        "cancel" => ctx.compile_indirect_call(op, list),
        "task-status" => ctx.compile_indirect_call(op, list),
        "task?" => ctx.compile_indirect_call(op, list),
        "utf8-encode" => ctx.compile_indirect_call(op, list),
        "utf8-decode" => ctx.compile_indirect_call(op, list),
        "unix-ms" => ctx.compile_indirect_call(op, list),
        "monotonic-ms" => ctx.compile_indirect_call(op, list),
        "deadline-ms" => ctx.compile_indirect_call(op, list),
        "remaining-ms" => ctx.compile_indirect_call(op, list),
        "gc-root-count" => ctx.compile_indirect_call(op, list),
        "tcp-connect" => ctx.compile_indirect_call(op, list),
        "db-open" => ctx.compile_indirect_call(op, list),
        "db-close" => ctx.compile_indirect_call(op, list),
        "db-execute" => ctx.compile_indirect_call(op, list),
        "db-query" => ctx.compile_indirect_call(op, list),
        "db-transaction" => ctx.compile_indirect_call(op, list),
        "http-fetch" => ctx.compile_indirect_call(op, list),
        "try-send" => ctx.compile_indirect_call(op, list),
        "send-timeout" => ctx.compile_indirect_call(op, list),
        "recv-timeout" => ctx.compile_indirect_call(op, list),
        "select" => ctx.compile_indirect_call(op, list),
        "chan-count" => ctx.compile_indirect_call(op, list),
        "http-format-headers" => ctx.compile_indirect_call(op, list),
        "txn-snapshot" => ctx.compile_indirect_call(op, list),
        "txn-commit!" => ctx.compile_indirect_call(op, list),
        "sort" => ctx.compile_indirect_call(op, list),
        "format" => ctx.compile_indirect_call(op, list),
        "gensym" => ctx.compile_indirect_call(op, list),
        "print-str" => ctx.compile_indirect_call(op, list),
        "println" => ctx.compile_indirect_call(op, list),
        "eprintln" => ctx.compile_indirect_call(op, list),
        "exec" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_sh),
        "sleep" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_sleep),
        "print" => {
            let value = if list.len() == 2 {
                let arg = ctx.compile_expr(&list[1])?;
                ensure_open_block(ctx);
                arg
            } else {
                compile_string_concat(ctx, op, &list[1..])?
            };
            let print = ctx
                .module
                .declare_func_in_func(ctx.builtins.funcs.dlisp_print, ctx.builder.func);
            ctx.builder.ins().call(print, &[value]);
            ctx.make_nil()
        }
        "read-file" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_read_file),
        "read-line" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_read_line),
        "read-stdin" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_read_stdin),
        "tcp-listen" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_tcp_listen),
        "tcp-local-addr" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_tcp_local_addr)
        }
        "tcp-accept" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_tcp_accept),
        "tcp-read-line" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_tcp_read_line)
        }
        "http-negotiate" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_negotiate)
        }
        "http2-next" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http2_next),
        "http3-listen" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http3_listen)
        }
        "http-settings" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_settings)
        }
        "http-pool" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_pool),
        "http-cancel" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_cancel)
        }
        "http-timeouts" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_timeouts)
        }
        "http-draining" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_draining)
        }
        "http-shutdown" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_shutdown)
        }
        "http-alt-svc" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_alt_svc)
        }
        "https-listen" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_https_listen)
        }
        "http-stream-open" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_stream_open)
        }
        "websocket-write-part" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_websocket_write_part)
        }
        "websocket-read-part" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_websocket_read_part)
        }
        "http-stream-write" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_stream_write)
        }
        "websocket-write" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_websocket_write)
        }
        "websocket-read" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_websocket_read)
        }
        "websocket-open" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_websocket_open)
        }
        "http-body-next" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_body_next)
        }
        "http-body-open" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_body_open)
        }
        "http2-reply" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http2_reply)
        }
        "tls-listen" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_tls_listen),
        "http-read-line" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_read_line)
        }
        "http-read-chunks" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_read_chunks)
        }
        "http-write-chunk" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_http_write_chunk)
        }
        "tcp-read-bytes" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_tcp_read_bytes)
        }
        "tcp-write-bytes" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_tcp_write_bytes)
        }
        "tcp-write" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_tcp_write),
        "tcp-write-line" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_tcp_write_line)
        }
        "tcp-close" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_tcp_close),
        "string-byte-length" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_string_byte_length)
        }
        "write-file" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_write_file),
        "convert-records" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_convert_records)
        }
        "json-parse" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_json_parse),
        "json-stringify" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_json_stringify)
        }
        "car" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_car),
        "first" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_car),
        "cdr" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_cdr),
        "rest" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_cdr),
        "cons" => compile_binary_builtin(ctx, op, list, ctx.builtins.funcs.dlisp_cons),
        "list" => compile_list_builtin(ctx, list),
        "not" => compile_not(ctx, list),
        "+" => compile_numeric_arithmetic(ctx, op, list, ctx.builtins.funcs.dlisp_add),
        "-" => compile_numeric_arithmetic(ctx, op, list, ctx.builtins.funcs.dlisp_sub),
        "*" => compile_numeric_arithmetic(ctx, op, list, ctx.builtins.funcs.dlisp_mul),
        ">" => compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_gt),
        "<" => compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_lt),
        "=" => compile_binary_builtin(ctx, op, list, ctx.builtins.funcs.dlisp_eq),
        // HOF Phase — callbacks can throw, so results escape through the
        // throw-sentinel wrapper like user function calls.
        "map-indexed" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_map_indexed,
        ),
        "map-keys" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_map_keys,
        ),
        "map-vals" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_map_vals,
        ),
        "update" => compile_update(ctx, list),
        "apply" => {
            // The evaluator checks the form before evaluating even the callee.
            let list = if list.len() < 3 { &list[..1] } else { list };
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_apply)
        }
        "txn-apply" => {
            // The evaluator checks the form before evaluating even the callee.
            let list = if list.len() < 3 { &list[..1] } else { list };
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_txn_apply)
        }
        "sort-by" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_sort_by,
        ),
        "zip" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_zip),
        "map" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_map)
        }
        "filter" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_filter)
        }
        "reduce" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_reduce,
        ),
        "reduce-json-lines" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_reduce_json_lines,
        ),
        "map-json-lines" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_map_json_lines,
        ),
        "filter-json-lines" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_filter_json_lines,
        ),
        "generate-json-lines" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_generate_json_lines,
        ),
        "reduce-csv" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_reduce_csv,
        ),
        "map-csv" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_map_csv,
        ),
        "filter-csv" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_filter_csv,
        ),
        "generate-csv" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_generate_csv,
        ),
        "reduce-tsv" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_reduce_tsv,
        ),
        "map-tsv" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_map_tsv,
        ),
        "filter-tsv" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_filter_tsv,
        ),
        "generate-tsv" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_generate_tsv,
        ),
        "some" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_some)
        }
        "every" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_every)
        }
        "find" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_find)
        }
        "for-each" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_for_each,
        ),
        // Vector operations
        "vector" => compile_vector_literal(ctx, list),
        "count" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_vector_count),
        "nth" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_vector_get,
        ),
        // Evaluate every argument before checking the collection. Keep the
        // common two-argument form allocation-free at the call boundary.
        "conj" if list.len() == 3 => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_conj)
        }
        "conj" => ctx.compile_indirect_call(op, list),
        "hash-map" => compile_hash_map(ctx, list),
        "assoc" => compile_assoc(ctx, list),
        "get" => compile_get(ctx, list),
        "keys" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_keys),
        "vals" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_vals),
        "contains?" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_contains),
        "dissoc" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_dissoc),
        "merge" => compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_merge),
        "select-keys" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_select_keys)
        }
        // Phase 2
        "/" => compile_numeric_arithmetic(ctx, op, list, ctx.builtins.funcs.dlisp_div),
        "%" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_mod)
        }
        "mod" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_mod)
        }
        ">=" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_gte)
        }
        "<=" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_lte)
        }
        "/=" => compile_binary_builtin(ctx, op, list, ctx.builtins.funcs.dlisp_neq),
        "string-length" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_string_length),
        "substring" => compile_substring(ctx, list), // Special case for 3 args
        "str" => compile_string_concat(ctx, op, &list[1..]),
        "string-append" => compile_string_concat(ctx, op, &list[1..]),
        // predicates
        "nil?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_nil_p),
        "list?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_list_p),
        "number?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_number_p),
        "string?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_string_p),
        "symbol?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_symbol_p),
        "keyword?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_keyword_p),
        "map?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_map_p),
        "vector?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_vector_p),
        "type-of" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_type_of),
        "error?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_error_p),
        "error-value" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_error_value),
        // Phase 3 additions
        "file-exists?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_file_exists),
        "is-dir?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_is_dir),
        "is-file?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_is_file),
        "list-dir" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_list_dir),
        "delete-file" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_delete_file),
        // Nonstandard arities (including zero-argument exit) go through
        // the same runtime checks as apply, after evaluating the arguments.
        "getenv" | "set-cwd" | "exit" if list.len() != 2 => ctx.compile_indirect_call(op, list),
        "setenv" if list.len() != 3 => ctx.compile_indirect_call(op, list),
        "cwd" | "args" if list.len() != 1 => ctx.compile_indirect_call(op, list),
        "getenv" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_getenv),
        "setenv" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_setenv)
        }
        "cwd" => compile_nullary(ctx, op, list, ctx.builtins.funcs.dlisp_cwd),
        "set-cwd" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_set_cwd),
        "args" => compile_nullary(ctx, op, list, ctx.builtins.funcs.dlisp_args),
        "script-args" => {
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_script_args)
        }
        "exit" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_exit),
        "sh" => {
            if list.len() < 2 {
                return Err("sh requires at least 1 argument".to_string());
            }
            compile_variadic_list_call(ctx, list, ctx.builtins.funcs.dlisp_sh)
        }
        // Compiled list helpers
        "reverse" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_reverse),
        "last" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_last),
        "butlast" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_butlast),
        "flatten" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_flatten),
        "empty?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_is_empty),
        "take" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_take)
        }
        "drop" => {
            compile_binary_builtin_with_throw_escape(ctx, op, list, ctx.builtins.funcs.dlisp_drop)
        }
        "append" => compile_append_variadic(ctx, list),
        // Compiled string helpers
        "string-split" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_string_split,
        ),
        "string-replace" => compile_ternary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_string_replace,
        ),
        "string-upper" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_string_upper),
        "string-lower" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_string_lower),
        "string-trim" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_string_trim),
        "string-trim-left" => {
            compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_string_trim_left)
        }
        "string-trim-right" => {
            compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_string_trim_right)
        }
        "string-starts-with?" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_string_starts_with,
        ),
        "string-ends-with?" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_string_ends_with,
        ),
        "string-contains?" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_string_contains,
        ),
        "string-index-of" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_string_index_of,
        ),
        "string->number" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_string_to_number),
        "number->string" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_number_to_string),
        "char-at" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_char_at,
        ),
        // Concurrency
        "chan" => {
            if list.len() == 1 {
                compile_nullary(ctx, op, list, ctx.builtins.funcs.dlisp_chan_new)
            } else {
                ctx.compile_indirect_call(op, list)
            }
        }
        "send" => {
            let result = compile_binary_builtin(ctx, op, list, ctx.builtins.funcs.dlisp_chan_send)?;
            ctx.escape_on_thrown(result)
        }
        "recv" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_chan_recv),
        "try-recv" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_chan_try_recv),
        "close" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_chan_close),
        "channel?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_channel_p),
        "atom" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_atom_new),
        "deref" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_atom_deref),
        "reset!" => compile_binary_builtin_with_throw_escape(
            ctx,
            op,
            list,
            ctx.builtins.funcs.dlisp_atom_reset,
        ),
        "atom?" => compile_unary(ctx, op, list, ctx.builtins.funcs.dlisp_atom_p),
        _ => unreachable!("Unknown builtin: {}", op),
    }
}

fn compile_list_builtin<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    if list.len() == 1 {
        return Ok(ctx.make_empty_list());
    }
    let mut current = ctx.make_nil()?;
    let cons_func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_make_cons, ctx.builder.func);

    let mut items = Vec::with_capacity(list.len() - 1);
    for arg in &list[1..] {
        items.push(ctx.compile_expr(arg)?);
        ensure_open_block(ctx);
    }
    for arg_val in items.into_iter().rev() {
        let call = ctx.builder.ins().call(cons_func, &[arg_val, current]);
        current = ctx.builder.inst_results(call)[0];
    }

    Ok(current)
}

fn compile_not<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    if list.len() != 2 {
        return Err("not requires exactly 1 argument".to_string());
    }

    let arg_val = ctx.compile_expr(&list[1])?;
    let truthy_func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_is_truthy, ctx.builder.func);
    let truthy_call = ctx.builder.ins().call(truthy_func, &[arg_val]);
    let truthy = ctx.builder.inst_results(truthy_call)[0];
    let is_falsy = ctx.builder.ins().icmp_imm_u(IntCC::Equal, truthy, 0);
    let one = ctx.builder.ins().iconst(types::I8, 1);
    let zero = ctx.builder.ins().iconst(types::I8, 0);
    let bool_int = ctx.builder.ins().select(is_falsy, one, zero);

    let make_bool = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_make_bool, ctx.builder.func);
    let call = ctx.builder.ins().call(make_bool, &[bool_int]);
    Ok(ctx.builder.inst_results(call)[0])
}

fn compile_variadic_list_call<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
    func_id: FuncId,
) -> Result<IrValue, String> {
    let args = compile_list_builtin(ctx, list)?;
    let local_func = ctx.module.declare_func_in_func(func_id, ctx.builder.func);
    let call = ctx.builder.ins().call(local_func, &[args]);
    let result = ctx.builder.inst_results(call)[0];
    ctx.escape_on_thrown(result)
}

fn compile_nullary<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    op: &str,
    list: &[Value],
    func_id: FuncId,
) -> Result<IrValue, String> {
    if list.len() != 1 {
        return Err(format!("{} requires exactly 0 arguments", op));
    }
    let local_func = ctx.module.declare_func_in_func(func_id, ctx.builder.func);
    let call = ctx.builder.ins().call(local_func, &[]);
    ctx.escape_on_thrown(ctx.builder.inst_results(call)[0])
}

fn compile_unary<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    op: &str,
    list: &[Value],
    func_id: FuncId,
) -> Result<IrValue, String> {
    if list.len() != 2 {
        return Err(format!("{} requires exactly 1 argument", op));
    }
    let arg_val = ctx.compile_expr(&list[1])?;
    ensure_open_block(ctx);
    let local_func = ctx.module.declare_func_in_func(func_id, ctx.builder.func);
    let call = ctx.builder.ins().call(local_func, &[arg_val]);

    let result = ctx.builder.inst_results(call)[0];
    if matches!(
        op,
        "sleep"
            | "recv"
            | "try-recv"
            | "close"
            | "empty?"
            | "reverse"
            | "last"
            | "butlast"
            | "flatten"
            | "keys"
            | "count"
            | "string-length"
            | "string-upper"
            | "string-lower"
            | "string-trim"
            | "string-trim-left"
            | "string-trim-right"
            | "string->number"
            | "number->string"
            | "read-file"
            | "file-exists?"
            | "is-dir?"
            | "is-file?"
            | "list-dir"
            | "delete-file"
            | "getenv"
            | "set-cwd"
            | "exit"
    ) {
        ctx.escape_on_thrown(result)
    } else {
        Ok(result)
    }
}

fn compile_numeric_arithmetic<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    op: &str,
    list: &[Value],
    func_id: FuncId,
) -> Result<IrValue, String> {
    let count = list.len() - 1;
    if (op == "-" && count == 0) || (op == "/" && count < 2) {
        return Err(format!("{op} has too few arguments"));
    }
    // Like the evaluator, finish argument evaluation before any arithmetic.
    let mut values = Vec::new();
    for expression in &list[1..] {
        values.push(ctx.compile_expr(expression)?);
        ensure_open_block(ctx);
    }
    if values.is_empty() {
        return ctx.compile_expr(&Value::Integer(if op == "*" { 1 } else { 0 }));
    }
    // The interpreter sums from +0, including unary addition. Starting with
    // the first operand instead would preserve -0.0 and change observable output.
    if op == "+" {
        let zero = ctx.compile_expr(&Value::Integer(0))?;
        values.insert(0, zero);
    }
    if values.len() == 1 {
        let require = ctx
            .module
            .declare_func_in_func(ctx.builtins.funcs.dlisp_require_number, ctx.builder.func);
        let call = ctx.builder.ins().call(require, &[values[0]]);
        let result = ctx.builder.inst_results(call)[0];
        let result = ctx.escape_on_thrown(result)?;
        if op != "-" {
            return Ok(result);
        }
        // Multiplying by -1 also preserves IEEE signed-zero negation.
        let minus_one = ctx.compile_expr(&Value::Integer(-1))?;
        let negate = ctx
            .module
            .declare_func_in_func(ctx.builtins.funcs.dlisp_mul, ctx.builder.func);
        let call = ctx.builder.ins().call(negate, &[minus_one, result]);
        let result = ctx.builder.inst_results(call)[0];
        return ctx.escape_on_thrown(result);
    }
    let mut acc = values[0];
    let local_func = ctx.module.declare_func_in_func(func_id, ctx.builder.func);
    for value in &values[1..] {
        let call = ctx.builder.ins().call(local_func, &[acc, *value]);
        let result = ctx.builder.inst_results(call)[0];
        acc = ctx.escape_on_thrown(result)?;
    }
    Ok(acc)
}

fn compile_string_concat<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    op: &str,
    args: &[Value],
) -> Result<IrValue, String> {
    // Evaluate every argument before checking types, as in the interpreter.
    let mut values = Vec::with_capacity(args.len());
    for expr in args {
        values.push(ctx.compile_expr(expr)?);
        ensure_open_block(ctx);
    }
    if matches!(op, "str" | "print") {
        let convert = ctx
            .module
            .declare_func_in_func(ctx.builtins.funcs.dlisp_str, ctx.builder.func);
        for value in &mut values {
            let call = ctx.builder.ins().call(convert, &[*value]);
            *value = ctx.builder.inst_results(call)[0];
        }
    }
    let mut values = values.into_iter();
    let mut result = if args.is_empty() || (args.len() == 1 && op == "string-append") {
        // The unary case still needs to validate its operand.
        ctx.compile_expr(&Value::String(String::new()))?
    } else {
        values.next().unwrap()
    };
    let append = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_string_append, ctx.builder.func);
    let separator = if op == "print" && args.len() > 1 {
        Some(ctx.compile_expr(&Value::String(" ".to_owned()))?)
    } else {
        None
    };
    for value in values {
        if let Some(space) = separator {
            let call = ctx.builder.ins().call(append, &[result, space]);
            result = ctx.escape_on_thrown(ctx.builder.inst_results(call)[0])?;
        }
        let call = ctx.builder.ins().call(append, &[result, value]);
        result = ctx.escape_on_thrown(ctx.builder.inst_results(call)[0])?;
    }
    Ok(result)
}

/// `(append arg...)` concatenates every argument (list/vector/nil) into one
/// list by folding the binary `dlisp_append` runtime helper.
fn compile_append_variadic<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    if list.len() == 1 {
        return Ok(ctx.make_empty_list());
    }
    let mut args = Vec::with_capacity(list.len().max(3) - 1);
    for arg in &list[1..] {
        args.push(ctx.compile_expr(arg)?);
        ensure_open_block(ctx);
    }
    if args.len() == 1 {
        args.push(ctx.make_nil()?);
    }
    let local_func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_append, ctx.builder.func);
    let mut acc = args[0];
    for next in &args[1..] {
        let call = ctx.builder.ins().call(local_func, &[acc, *next]);
        acc = ctx.escape_on_thrown(ctx.builder.inst_results(call)[0])?;
    }
    Ok(acc)
}

fn compile_binary_builtin<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    op: &str,
    list: &[Value],
    func_id: FuncId,
) -> Result<IrValue, String> {
    if list.len() != 3 {
        return Err(format!("{} requires exactly 2 arguments", op));
    }
    let lhs = ctx.compile_expr(&list[1])?;
    ensure_open_block(ctx);
    let rhs = ctx.compile_expr(&list[2])?;
    ensure_open_block(ctx);
    let local_func = ctx.module.declare_func_in_func(func_id, ctx.builder.func);
    let call = ctx.builder.ins().call(local_func, &[lhs, rhs]);
    Ok(ctx.builder.inst_results(call)[0])
}

/// Propagate errors raised by a builtin or its callbacks to the enclosing
/// `try` or function.
fn compile_binary_builtin_with_throw_escape<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    op: &str,
    list: &[Value],
    func_id: FuncId,
) -> Result<IrValue, String> {
    let result = compile_binary_builtin(ctx, op, list, func_id)?;
    ctx.escape_on_thrown(result)
}

fn compile_ternary_builtin<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    op: &str,
    list: &[Value],
    func_id: FuncId,
) -> Result<IrValue, String> {
    if list.len() != 4 {
        return Err(format!("{} requires exactly 3 arguments", op));
    }
    let arg1 = ctx.compile_expr(&list[1])?;
    ensure_open_block(ctx);
    let arg2 = ctx.compile_expr(&list[2])?;
    ensure_open_block(ctx);
    let arg3 = ctx.compile_expr(&list[3])?;
    ensure_open_block(ctx);
    let local_func = ctx.module.declare_func_in_func(func_id, ctx.builder.func);
    let call = ctx.builder.ins().call(local_func, &[arg1, arg2, arg3]);
    Ok(ctx.builder.inst_results(call)[0])
}

/// Ternary variant of [`compile_binary_builtin_with_throw_escape`].
fn compile_ternary_builtin_with_throw_escape<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    op: &str,
    list: &[Value],
    func_id: FuncId,
) -> Result<IrValue, String> {
    let result = compile_ternary_builtin(ctx, op, list, func_id)?;
    ctx.escape_on_thrown(result)
}

fn compile_vector_literal<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    // (vector args...) -> [args...]
    if list.is_empty() {
        return Err("vector form requires at least operator".to_string());
    }
    let args = list[1..].to_vec();
    let vec_val = Value::Vector(args.into());
    ctx.compile_expr(&vec_val)
}

fn compile_substring<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    let mut args = Vec::new();
    for expr in &list[1..] {
        args.push(ctx.compile_expr(expr)?);
        ensure_open_block(ctx);
    }
    if args.len() != 3 {
        let message = ctx.compile_expr(&Value::String(
            "substring requires exactly 3 arguments (string start end)".into(),
        ))?;
        super::try_catch::throw_value(ctx, message);
        ensure_open_block(ctx);
        return ctx.make_nil();
    }

    let local_func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_substring, ctx.builder.func);
    let call = ctx.builder.ins().call(local_func, &args);
    ctx.escape_on_thrown(ctx.builder.inst_results(call)[0])
}

fn compile_hash_map<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    if !(list.len() - 1).is_multiple_of(2) {
        return Err("hash-map requires an even number of arguments".to_string());
    }

    let local_make_map = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_make_map, ctx.builder.func);
    let make_map_call = ctx.builder.ins().call(local_make_map, &[]);
    let mut map_ptr = ctx.builder.inst_results(make_map_call)[0];

    let mut i = 1;
    while i < list.len() {
        let key_val = ctx.compile_expr(&list[i])?;
        let val_val = ctx.compile_expr(&list[i + 1])?;

        let local_assoc = ctx
            .module
            .declare_func_in_func(ctx.builtins.funcs.dlisp_map_assoc, ctx.builder.func);
        let assoc_call = ctx
            .builder
            .ins()
            .call(local_assoc, &[map_ptr, key_val, val_val]);
        map_ptr = ctx.builder.inst_results(assoc_call)[0];
        i += 2;
    }

    Ok(map_ptr)
}

fn compile_assoc<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    if list.len() != 4 {
        return Err("assoc requires 3 arguments (map key value)".to_string());
    }
    let map_val = ctx.compile_expr(&list[1])?;
    ensure_open_block(ctx);
    let key_val = ctx.compile_expr(&list[2])?;
    ensure_open_block(ctx);
    let val_val = ctx.compile_expr(&list[3])?;
    ensure_open_block(ctx);

    let func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_map_assoc, ctx.builder.func);
    let call = ctx.builder.ins().call(func, &[map_val, key_val, val_val]);
    let result = ctx.builder.inst_results(call)[0];
    ctx.escape_on_thrown(result)
}

fn compile_update<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    let [_, map, key, _, extra @ ..] = list else {
        return Err("update requires at least 3 arguments: (update map key func arg1 ...)".into());
    };
    let map = ctx.compile_expr(map)?;
    ensure_open_block(ctx);
    let key = ctx.compile_expr(key)?;
    ensure_open_block(ctx);
    let callback = ctx.compile_expr(&list[3])?;
    ensure_open_block(ctx);

    // The interpreter validates the map after reading the callback, but before
    // evaluating any extra arguments. Keep the original map and key for assoc.
    let get = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_update_get, ctx.builder.func);
    let old = ctx.builder.ins().call(get, &[map, key]);
    let old = ctx.escape_on_thrown(ctx.builder.inst_results(old)[0])?;
    let args = ctx.compile_list_from_exprs(extra)?;
    let cons = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_make_cons, ctx.builder.func);
    let args = ctx.builder.ins().call(cons, &[old, args]);
    let new = ctx.call_closure(callback, ctx.builder.inst_results(args)[0], extra.len() + 1)?;
    let assoc = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_map_assoc, ctx.builder.func);
    let result = ctx.builder.ins().call(assoc, &[map, key, new]);
    ctx.escape_on_thrown(ctx.builder.inst_results(result)[0])
}

fn compile_get<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    if list.len() < 3 || list.len() > 4 {
        return Err("get requires 2 or 3 arguments".to_string());
    }
    let col_val = ctx.compile_expr(&list[1])?;
    ensure_open_block(ctx);
    let key_val = ctx.compile_expr(&list[2])?;
    ensure_open_block(ctx);
    let default_val = if list.len() == 4 {
        ctx.compile_expr(&list[3])?
    } else {
        ctx.make_nil()?
    };
    ensure_open_block(ctx);

    let func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_get, ctx.builder.func);
    let call = ctx
        .builder
        .ins()
        .call(func, &[col_val, key_val, default_val]);
    Ok(ctx.builder.inst_results(call)[0])
}
