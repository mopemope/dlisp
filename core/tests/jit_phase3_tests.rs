use cranelift::prelude::*;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module};
use dlisp_core::ast::Value;
use dlisp_core::codegen::builtins::declare_builtins;
use dlisp_core::codegen::context::{Builtins, FunctionTranslationContext};
use std::collections::HashMap;

// Dummy runtime stubs for linking - these won't be called, just resolve symbols
extern "C" fn dummy_ptr(_: *mut u64) -> *mut u64 {
    std::ptr::null_mut::<u64>()
}
extern "C" fn dummy_ptr2(_: *mut u64, _: *mut u64) -> *mut u64 {
    std::ptr::null_mut::<u64>()
}
extern "C" fn dummy_nullary() -> *mut u64 {
    std::ptr::null_mut::<u64>()
}

fn create_jit_module() -> JITModule {
    let mut flag_builder = settings::builder();
    flag_builder.set("use_colocated_libcalls", "false").unwrap();
    flag_builder.set("is_pic", "false").unwrap();
    let isa_builder = cranelift_native::builder().unwrap_or_else(|msg| {
        panic!("host machine is not supported: {}", msg);
    });
    let isa = isa_builder
        .finish(settings::Flags::new(flag_builder))
        .unwrap();
    let mut builder = JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
    builder.symbol(
        "dlisp_check_stack",
        dlisp_runtime::dlisp_check_stack as *const u8,
    );
    builder.symbol(
        "dlisp_loop_checkpoint",
        dlisp_runtime::dlisp_loop_checkpoint as *const u8,
    );

    // Register all required symbols as dummies
    let unary_symbols = [
        "dlisp_keys",
        "dlisp_apply",
        "dlisp_sort_by",
        "dlisp_zip",
        "dlisp_builtin_function",
        "dlisp_make_string",
        "dlisp_make_symbol",
        "dlisp_make_nil",
        "dlisp_file_exists",
        "dlisp_is_dir",
        "dlisp_is_file",
        "dlisp_list_dir",
        "dlisp_delete_file",
        "dlisp_getenv",
        "dlisp_set_cwd",
        "dlisp_exit",
        "dlisp_sh",
        "dlisp_str",
        "dlisp_car",
        "dlisp_cdr",
        "dlisp_print",
        "dlisp_read_file",
        "dlisp_require_number",
        "dlisp_require_dotimes_count",
        "dlisp_nil_p",
        "dlisp_list_p",
        "dlisp_number_p",
        "dlisp_string_p",
        "dlisp_symbol_p",
        "dlisp_vector_p",
        "dlisp_type_of",
        "dlisp_string_length",
        "dlisp_make_vector",
        "dlisp_vector_count",
        "dlisp_vector_copy",
        "dlisp_gc_malloc",
        "dlisp_reverse",
        "dlisp_last",
        "dlisp_butlast",
        "dlisp_flatten",
        "dlisp_is_empty",
        "dlisp_string_upper",
        "dlisp_string_lower",
        "dlisp_string_trim",
        "dlisp_string_trim_left",
        "dlisp_string_trim_right",
        "dlisp_string_to_number",
        "dlisp_number_to_string",
    ];
    for name in unary_symbols {
        builder.symbol(name, dummy_ptr as *const u8);
    }

    let binary_symbols = [
        "dlisp_setenv",
        "dlisp_make_cons",
        "dlisp_cons",
        "dlisp_add",
        "dlisp_sub",
        "dlisp_mul",
        "dlisp_gt",
        "dlisp_lt",
        "dlisp_eq",
        "dlisp_div",
        "dlisp_mod",
        "dlisp_gte",
        "dlisp_lte",
        "dlisp_neq",
        "dlisp_string_append",
        "dlisp_vector_get",
        "dlisp_vector_push",
        "dlisp_append",
        "dlisp_take",
        "dlisp_drop",
        "dlisp_string_split",
        "dlisp_string_starts_with",
        "dlisp_string_ends_with",
        "dlisp_string_contains",
        "dlisp_string_index_of",
        "dlisp_char_at",
        "dlisp_vector_to_list",
        "dlisp_map_indexed",
        "dlisp_map_keys",
        "dlisp_map_vals",
        "dlisp_update_get",
        "dlisp_some",
        "dlisp_every",
        "dlisp_find",
        "dlisp_for_each",
        "dlisp_make_closure",
    ];
    for name in binary_symbols {
        builder.symbol(name, dummy_ptr2 as *const u8);
    }

    let nullary_symbols = ["dlisp_cwd", "dlisp_args", "dlisp_chan_new"];
    for name in nullary_symbols {
        builder.symbol(name, dummy_nullary as *const u8);
    }

    // Concurrency: unary channel/atom ops share the dummy unary signature.
    for name in [
        "dlisp_chan_recv",
        "dlisp_chan_try_recv",
        "dlisp_chan_close",
        "dlisp_channel_p",
        "dlisp_atom_new",
        "dlisp_atom_deref",
        "dlisp_atom_p",
        "dlisp_make_error",
        "dlisp_error_p",
        "dlisp_error_value",
        "dlisp_throw",
    ] {
        builder.symbol(name, dummy_ptr as *const u8);
    }
    for name in ["dlisp_chan_send", "dlisp_atom_reset"] {
        builder.symbol(name, dummy_ptr2 as *const u8);
    }

    // dlisp_make_int takes i64 -> ptr, dlisp_make_bool takes i8 -> ptr, dlisp_make_float takes f64 -> ptr
    // dlisp_is_truthy takes ptr -> i32, dlisp_spawn takes ptr (void return conceptually)
    // dlisp_sleep takes ptr -> ptr, dlisp_substring takes (ptr, ptr, ptr) -> ptr
    // printf takes (ptr, ptr) -> i32
    builder.symbol("dlisp_make_int", dummy_ptr as *const u8);
    builder.symbol("dlisp_make_float", dummy_ptr as *const u8);
    builder.symbol("dlisp_make_bool", dummy_ptr as *const u8);
    builder.symbol("dlisp_is_truthy", dummy_ptr as *const u8);
    builder.symbol("dlisp_spawn", dummy_ptr as *const u8);
    builder.symbol("dlisp_sleep", dummy_ptr as *const u8);
    builder.symbol("dlisp_substring", dummy_ptr as *const u8);
    builder.symbol("dlisp_string_replace", dummy_ptr as *const u8);
    builder.symbol("printf", dummy_ptr as *const u8);
    // Errors (try/throw): nullary helpers
    for name in ["dlisp_throw_sentinel", "dlisp_take_thrown"] {
        builder.symbol(name, dummy_nullary as *const u8);
    }

    builder.symbol(
        "dlisp_make_compiled_closure",
        dlisp_runtime::dlisp_make_compiled_closure as *const u8,
    );
    builder.symbol(
        "dlisp_map_assoc",
        dlisp_runtime::dlisp_map_assoc as *const u8,
    );
    builder.symbol(
        "dlisp_call_closure",
        dlisp_runtime::dlisp_call_closure as *const u8,
    );
    JITModule::new(builder)
}

fn compile_expr_in_function(module: &mut JITModule, ast: &Value, func_name: &str) {
    let builtins_defs = declare_builtins(module).unwrap();
    let mut ctx = module.make_context();
    let mut builder_context = cranelift::frontend::FunctionBuilderContext::new();

    let int = module.target_config().pointer_type();
    ctx.func.signature.returns.push(AbiParam::new(int));

    let mut builder =
        cranelift::frontend::FunctionBuilder::new(&mut ctx.func, &mut builder_context);
    let entry_block = builder.create_block();
    builder.append_block_params_for_function_params(entry_block);
    builder.switch_to_block(entry_block);
    builder.seal_block(entry_block);

    let fmt_val = builder.ins().iconst(int, 0);
    let builtins = Builtins {
        funcs: builtins_defs,
        printf_fmt: fmt_val,
    };

    let mut trans_ctx = FunctionTranslationContext {
        jit: true,
        callback_eval: false,
        builder: &mut builder,
        module,
        builtins: &builtins,
        scopes: Vec::new(),
        closure_forms: Vec::new(),
        closure_scope_ids: Vec::new(),
        loop_frames: Vec::new(),
        try_frames: Vec::new(),
        locations: &Default::default(),
        location: None,
        captured_vars: HashMap::new(),
        env_param: None,
        ptr_type: int,
        global_functions: &HashMap::new(),
        global_variables: &HashMap::new(),
        conditional_globals: &std::collections::HashSet::new(),
    };
    trans_ctx.push_scope(HashMap::new());

    let result = trans_ctx.compile_expr(ast).unwrap();
    builder.ins().return_(&[result]);
    builder.finalize(module.target_config());

    let id = module
        .declare_function(func_name, Linkage::Export, &ctx.func.signature)
        .unwrap();
    module.define_function(id, &mut ctx).unwrap();
    module.clear_context(&mut ctx);
    module.finalize_definitions().unwrap();
}

// === IO Functions ===

#[test]
fn test_codegen_file_exists() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("file-exists?".to_string()),
        Value::String("Cargo.toml".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_file_exists");
}

#[test]
fn test_codegen_is_dir() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("is-dir?".to_string()),
        Value::String("src".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_is_dir");
}

#[test]
fn test_codegen_is_file() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("is-file?".to_string()),
        Value::String("Cargo.toml".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_is_file");
}

#[test]
fn test_codegen_list_dir() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("list-dir".to_string()),
        Value::String(".".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_list_dir");
}

#[test]
fn test_codegen_delete_file() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("delete-file".to_string()),
        Value::String("nonexistent".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_delete_file");
}

// === SYS Functions ===

#[test]
fn test_codegen_getenv() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("getenv".to_string()),
        Value::String("HOME".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_getenv");
}

#[test]
fn test_codegen_setenv() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("setenv".to_string()),
        Value::String("TEST_KEY".to_string()),
        Value::String("TEST_VAL".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_setenv");
}

#[test]
fn test_codegen_cwd() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![Value::Symbol("cwd".to_string())]);
    compile_expr_in_function(&mut module, &ast, "test_cwd");
}

#[test]
fn test_codegen_set_cwd() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("set-cwd".to_string()),
        Value::String("/tmp".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_set_cwd");
}

#[test]
fn test_codegen_args() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![Value::Symbol("args".to_string())]);
    compile_expr_in_function(&mut module, &ast, "test_args");
}

#[test]
fn test_codegen_exit() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![Value::Symbol("exit".to_string()), Value::Integer(0)]);
    compile_expr_in_function(&mut module, &ast, "test_exit");
}

// === OS Functions ===

#[test]
fn test_codegen_sh_single_arg() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("sh".to_string()),
        Value::String("echo hello".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_sh_single");
}

#[test]
fn test_codegen_sh_multi_arg() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("sh".to_string()),
        Value::String("echo".to_string()),
        Value::String("hello".to_string()),
        Value::String("world".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_sh_multi");
}

// === Compiled List Helpers ===

#[test]
fn test_codegen_append_variadic() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("append".to_string()),
        Value::list(vec![
            Value::Symbol("list".to_string()),
            Value::Integer(1),
            Value::Integer(2),
        ]),
        Value::list(vec![Value::Symbol("list".to_string()), Value::Integer(3)]),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_append");
}

#[test]
fn test_codegen_reverse() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("reverse".to_string()),
        Value::list(vec![
            Value::Symbol("list".to_string()),
            Value::Integer(1),
            Value::Integer(2),
        ]),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_reverse");
}

#[test]
fn test_codegen_last() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("last".to_string()),
        Value::list(vec![Value::Symbol("list".to_string()), Value::Integer(1)]),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_last");
}

#[test]
fn test_codegen_butlast() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("butlast".to_string()),
        Value::list(vec![
            Value::Symbol("list".to_string()),
            Value::Integer(1),
            Value::Integer(2),
        ]),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_butlast");
}

#[test]
fn test_codegen_flatten() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("flatten".to_string()),
        Value::list(vec![
            Value::Symbol("list".to_string()),
            Value::Integer(1),
            Value::list(vec![Value::Symbol("list".to_string()), Value::Integer(2)]),
        ]),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_flatten");
}

#[test]
fn test_codegen_take_drop() {
    let mut module = create_jit_module();
    let take_ast = Value::list(vec![
        Value::Symbol("take".to_string()),
        Value::Integer(2),
        Value::list(vec![
            Value::Symbol("list".to_string()),
            Value::Integer(1),
            Value::Integer(2),
            Value::Integer(3),
        ]),
    ]);
    compile_expr_in_function(&mut module, &take_ast, "test_take");

    let drop_ast = Value::list(vec![
        Value::Symbol("drop".to_string()),
        Value::Integer(1),
        Value::list(vec![
            Value::Symbol("list".to_string()),
            Value::Integer(1),
            Value::Integer(2),
        ]),
    ]);
    compile_expr_in_function(&mut module, &drop_ast, "test_drop");
}

#[test]
fn test_codegen_empty_p() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![Value::Symbol("empty?".to_string()), Value::Nil]);
    compile_expr_in_function(&mut module, &ast, "test_empty_p");
}

// === Compiled String Helpers ===

#[test]
fn test_codegen_string_split() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("string-split".to_string()),
        Value::String("a,b".to_string()),
        Value::String(",".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_string_split");
}

#[test]
fn test_codegen_string_replace() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("string-replace".to_string()),
        Value::String("foo".to_string()),
        Value::String("o".to_string()),
        Value::String("0".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_string_replace");
}

#[test]
fn test_codegen_string_case_and_trim() {
    let ops = [
        ("string-upper", "string-upper"),
        ("string-lower", "string-lower"),
        ("string-trim", "string-trim"),
        ("string-trim-left", "string-trim-left"),
        ("string-trim-right", "string-trim-right"),
        ("string->number", "string-to-number"),
        ("number->string", "number-to-string"),
    ];
    for (op, name) in ops {
        let mut module = create_jit_module();
        let ast = Value::list(vec![
            Value::Symbol(op.to_string()),
            Value::String("x".to_string()),
        ]);
        compile_expr_in_function(
            &mut module,
            &ast,
            &format!("test_{}", name.replace('-', "_")),
        );
    }
}

#[test]
fn test_codegen_string_preds() {
    let ops = [
        "string-starts-with?",
        "string-ends-with?",
        "string-contains?",
        "string-index-of",
    ];
    for op in ops {
        let mut module = create_jit_module();
        let ast = Value::list(vec![
            Value::Symbol(op.to_string()),
            Value::String("abc".to_string()),
            Value::String("b".to_string()),
        ]);
        compile_expr_in_function(
            &mut module,
            &ast,
            &format!("test_{}", op.replace(['-', '?'], "_")),
        );
    }
}

#[test]
fn test_codegen_char_at() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("char-at".to_string()),
        Value::String("abc".to_string()),
        Value::String("b".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_char_at");
}

// === Compiled loops and higher-order predicates ===

#[test]
fn test_codegen_while() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("while".to_string()),
        Value::list(vec![
            Value::Symbol("<".to_string()),
            Value::Integer(0),
            Value::Integer(1),
        ]),
        Value::Integer(42),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_while");
}

#[test]
fn test_codegen_dotimes() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("dotimes".to_string()),
        Value::list(vec![Value::Symbol("k".to_string()), Value::Integer(3)]),
        Value::Symbol("k".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_dotimes");
}

#[test]
fn test_codegen_dolist() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("dolist".to_string()),
        Value::list(vec![
            Value::Symbol("x".to_string()),
            Value::list(vec![
                Value::Symbol("list".to_string()),
                Value::Integer(1),
                Value::Integer(2),
            ]),
        ]),
        Value::Symbol("x".to_string()),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_dolist");
}

#[test]
fn test_codegen_higher_order_predicates() {
    let lambda = |name: &str| {
        Value::list(vec![
            Value::Symbol("lambda".to_string()),
            Value::list(vec![Value::Symbol("x".to_string())]),
            Value::Symbol(name.to_string()),
        ])
    };

    for (op, func_name) in [
        ("some", "test_some"),
        ("every", "test_every"),
        ("find", "test_find"),
        ("for-each", "test_for_each"),
    ] {
        let mut module = create_jit_module();
        let ast = Value::list(vec![
            Value::Symbol(op.to_string()),
            lambda("x"),
            Value::list(vec![
                Value::Symbol("list".to_string()),
                Value::Integer(1),
                Value::Integer(2),
            ]),
        ]);
        compile_expr_in_function(&mut module, &ast, func_name);
    }
}

// === Concurrency ===

#[test]
fn test_codegen_channel_ops() {
    let ops: [(&str, Value, &str); 5] = [
        ("chan", Value::Nil, "test_chan_new"),
        (
            "send",
            Value::list(vec![
                Value::Symbol("send".to_string()),
                Value::Integer(0),
                Value::Integer(1),
            ]),
            "test_chan_send",
        ),
        (
            "recv",
            Value::list(vec![Value::Symbol("recv".to_string()), Value::Integer(0)]),
            "test_chan_recv",
        ),
        (
            "try-recv",
            Value::list(vec![
                Value::Symbol("try-recv".to_string()),
                Value::Integer(0),
            ]),
            "test_chan_try_recv",
        ),
        (
            "close",
            Value::list(vec![Value::Symbol("close".to_string()), Value::Integer(0)]),
            "test_chan_close",
        ),
    ];
    for (name, ast, func_name) in ops {
        let _ = name;
        let mut module = create_jit_module();
        compile_expr_in_function(&mut module, &ast, func_name);
    }
}

#[test]
fn test_codegen_atom_ops() {
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("deref".to_string()),
        Value::list(vec![Value::Symbol("atom".to_string()), Value::Integer(7)]),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_atom_deref");

    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("reset!".to_string()),
        Value::Integer(0),
        Value::Integer(1),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_atom_reset");
}

// === Errors (try/throw) ===

#[test]
fn test_codegen_try_throw() {
    // (throw 42)
    let mut module = create_jit_module();
    let ast = Value::list(vec![Value::Symbol("throw".to_string()), Value::Integer(42)]);
    compile_expr_in_function(&mut module, &ast, "test_throw");

    // (try (throw 42) (catch e (error-value e)))
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("try".to_string()),
        Value::list(vec![Value::Symbol("throw".to_string()), Value::Integer(42)]),
        Value::list(vec![
            Value::Symbol("catch".to_string()),
            Value::Symbol("e".to_string()),
            Value::list(vec![
                Value::Symbol("error-value".to_string()),
                Value::Symbol("e".to_string()),
            ]),
        ]),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_try_catch");

    // (try 7 (catch e :never)) — no-throw path
    let mut module = create_jit_module();
    let ast = Value::list(vec![
        Value::Symbol("try".to_string()),
        Value::Integer(7),
        Value::list(vec![
            Value::Symbol("catch".to_string()),
            Value::Symbol("e".to_string()),
            Value::Keyword("never".to_string()),
        ]),
    ]);
    compile_expr_in_function(&mut module, &ast, "test_try_no_throw");

    // (error? x)
    let mut module = create_jit_module();
    let ast = Value::list(vec![Value::Symbol("error?".to_string()), Value::Nil]);
    compile_expr_in_function(&mut module, &ast, "test_error_p");
}

#[test]
fn test_codegen_collection_transforms() {
    let mut module = create_jit_module();
    for (index, expr) in [
        "(apply + 1 nil)",
        "(sort-by count nil)",
        "(map-indexed + nil)",
        "(map-keys nil nil)",
        "(map-vals nil nil)",
        "(update nil 1 nil 2)",
        "(zip nil nil)",
    ]
    .iter()
    .enumerate()
    {
        let ast = dlisp_core::parser::parse(expr).unwrap().remove(0);
        compile_expr_in_function(&mut module, &ast, &format!("transform_{index}"));
    }
}
