pub mod builtins;
pub mod context;
pub mod forms;
mod locations;

use crate::ast::Value;
use context::{Builtins, FunctionTranslationContext};
use cranelift::prelude::*;
use cranelift_module::{DataDescription, DataId, Linkage, Module};
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;

pub static LAMBDA_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Builtin function names lowered directly by codegen (see
/// `forms::builtins::compile_builtin`).
///
/// This is the single source of truth for what codegen supports. Any builtin
/// outside this list is interpreter-only: JIT gating rejects functions that
/// call it (they keep running on the interpreter), and AOT compilation
/// reports an explicit error instead of emitting an unresolvable import.
pub const COMPILED_BUILTINS: &[&str] = &[
    // arithmetic / comparison
    "+",
    "-",
    "*",
    "/",
    "%",
    "mod",
    "abs",
    "pow",
    "min",
    "max",
    ">",
    "<",
    "=",
    ">=",
    "<=",
    "/=",
    // values / collections
    "hash-set",
    "set",
    "set?",
    "disj",
    "set-items",
    "ref",
    "ref?",
    "pmap",
    "task",
    "task-timeout",
    "await",
    "join",
    "cancel",
    "task-status",
    "task?",
    "utf8-encode",
    "utf8-decode",
    "unix-ms",
    "monotonic-ms",
    "deadline-ms",
    "remaining-ms",
    "gc-root-count",
    "tcp-connect",
    "db-open",
    "db-close",
    "db-execute",
    "db-query",
    "db-transaction",
    "http-fetch",
    "try-send",
    "send-timeout",
    "recv-timeout",
    "select",
    "chan-count",
    "http-format-headers",
    "txn-snapshot",
    "txn-commit!",
    "sort",
    "format",
    "gensym",
    "print-str",
    "println",
    "eprintln",
    "print",
    "not",
    "list",
    "cons",
    "car",
    "first",
    "cdr",
    "rest",
    "vector",
    "nth",
    "count",
    "conj",
    "hash-map",
    "assoc",
    "keys",
    "vals",
    "contains?",
    "dissoc",
    "merge",
    "select-keys",
    "get",
    // strings / types
    "str",
    "string-length",
    "substring",
    "string-append",
    "nil?",
    "list?",
    "number?",
    "string?",
    "symbol?",
    "keyword?",
    "vector?",
    "map?",
    "type-of",
    "error?",
    "error-value",
    // higher-order
    "map",
    "map-indexed",
    "apply",
    "txn-apply",
    "sort-by",
    "map-keys",
    "map-vals",
    "update",
    "filter",
    "reduce",
    "reduce-json-lines",
    "map-json-lines",
    "filter-json-lines",
    "generate-json-lines",
    "reduce-csv",
    "map-csv",
    "filter-csv",
    "generate-csv",
    "reduce-tsv",
    "map-tsv",
    "filter-tsv",
    "generate-tsv",
    "some",
    "every",
    "find",
    "for-each",
    // list helpers
    "append",
    "zip",
    "reverse",
    "last",
    "butlast",
    "flatten",
    "take",
    "drop",
    "empty?",
    // string helpers
    "string-lines",
    "string-split-whitespace",
    "string-split-once",
    "string-strip-prefix",
    "string-strip-suffix",
    "path-join",
    "path-parent",
    "path-name",
    "path-stem",
    "path-extension",
    "path-absolute?",
    "string-split",
    "string-replace",
    "string-upper",
    "string-lower",
    "string-trim",
    "string-trim-left",
    "string-trim-right",
    "string-starts-with?",
    "string-ends-with?",
    "string-contains?",
    "string-index-of",
    "string->number",
    "number->string",
    "char-at",
    // io / sys / os
    "read-file",
    "read-line",
    "read-stdin",
    "tcp-listen",
    "tcp-local-addr",
    "tcp-accept",
    "tcp-read-line",
    "http-negotiate",
    "http2-next",
    "http3-listen",
    "http-settings",
    "http-pool",
    "http-cancel",
    "http-timeouts",
    "http-draining",
    "http-shutdown",
    "http-alt-svc",
    "https-listen",
    "http-stream-open",
    "websocket-write-part",
    "websocket-read-part",
    "http-stream-write",
    "websocket-write",
    "websocket-read",
    "websocket-open",
    "http-body-next",
    "http-body-open",
    "http2-reply",
    "tls-listen",
    "http-read-line",
    "http-read-chunks",
    "http-write-chunk",
    "tcp-read-bytes",
    "tcp-write-bytes",
    "tcp-write",
    "tcp-write-line",
    "tcp-close",
    "string-byte-length",
    "write-file",
    "convert-records",
    "json-parse",
    "json-stringify",
    "file-exists?",
    "is-dir?",
    "is-file?",
    "list-dir",
    "delete-file",
    "getenv",
    "setenv",
    "cwd",
    "set-cwd",
    "args",
    "script-args",
    "exit",
    "sh",
    "exec",
    "sleep",
    // concurrency
    "chan",
    "send",
    "recv",
    "try-recv",
    "close",
    "channel?",
    "local-cell",
    "atom",
    "deref",
    "reset!",
    "atom?",
];

/// Keep user definitions distinct from runtime imports. Dots cannot occur
/// in a source identifier. Keep the original name for Lisp-level lookups.
pub(crate) fn function_symbol(name: &str) -> std::borrow::Cow<'_, str> {
    if name == "main" || name.starts_with("dlisp_") {
        format!("dlisp.user.{name}").into()
    } else {
        name.into()
    }
}

#[derive(Clone)]
pub struct FunctionMetadata {
    pub fixed_args: Vec<String>,
    pub rest_param: Option<String>,
    pub signature: Signature,
}

pub struct CodeGen {
    pub(crate) locations: locations::Locations,
    /// The function builder context, which is reused across multiple
    /// function compilations.
    pub builder_context: FunctionBuilderContext,

    /// The main Cranelift context, which contains the state for compiling
    /// a single function.
    pub ctx: codegen::Context,

    /// The data context, which contains the state for defining data
    /// objects.
    pub data_ctx: DataDescription,

    pub builtins_initialized: bool,
    pub(crate) jit: bool,
    pub(crate) aot_callbacks: std::collections::HashSet<String>,
    pub global_functions: HashMap<String, FunctionMetadata>,
    pub global_variables: HashMap<String, DataId>,
    pub conditional_globals: std::collections::HashSet<String>,
}

impl Default for CodeGen {
    fn default() -> Self {
        Self {
            locations: Default::default(),
            builder_context: FunctionBuilderContext::new(),
            ctx: codegen::Context::new(),
            data_ctx: DataDescription::new(),
            builtins_initialized: false,
            jit: false,
            aot_callbacks: Default::default(),
            global_functions: HashMap::new(),
            global_variables: HashMap::new(),
            conditional_globals: Default::default(),
        }
    }
}

impl CodeGen {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn compile<M: Module>(
        &mut self,
        module: &mut M,
        name: &str,
        args: &[String],
        body: &[Value],
    ) -> Result<cranelift_module::FuncId, String> {
        self.module_compile_func(module, None, name, args, None, body)
            .map(|(id, _)| id)
    }

    pub fn compile_with_rest<M: Module>(
        &mut self,
        module: &mut M,
        name: &str,
        args: &[String],
        rest_param: Option<String>,
        body: &[Value],
    ) -> Result<cranelift_module::FuncId, String> {
        self.module_compile_func(module, None, name, args, rest_param, body)
            .map(|(id, _)| id)
    }

    pub fn declare_global_variable<M: Module>(
        &mut self,
        module: &mut M,
        name: &str,
    ) -> Result<(), String> {
        if self.global_variables.contains_key(name) {
            return Ok(());
        }

        let data_id = module
            .declare_anonymous_data(true, false)
            .map_err(|e| e.to_string())?;

        let ptr_size = module.target_config().pointer_bytes() as usize;
        let mut data_ctx = DataDescription::new();
        data_ctx.set_align(ptr_size as u64);
        data_ctx.define(vec![0; ptr_size].into_boxed_slice());
        module
            .define_data(data_id, &data_ctx)
            .map_err(|e| e.to_string())?;

        self.global_variables.insert(name.to_string(), data_id);
        Ok(())
    }

    pub fn register_function_metadata<M: Module>(
        &mut self,
        module: &mut M,
        name: &str,
        args: &[String],
        rest_param: Option<String>,
    ) {
        let int = module.target_config().pointer_type();
        let mut signature = module.make_signature();
        signature.params.push(AbiParam::new(int));
        for _ in args {
            signature.params.push(AbiParam::new(int));
        }
        if rest_param.is_some() {
            signature.params.push(AbiParam::new(int));
        }
        signature.returns.push(AbiParam::new(int));

        self.global_functions.insert(
            name.to_string(),
            FunctionMetadata {
                fixed_args: args.to_vec(),
                rest_param,
                signature,
            },
        );
    }

    pub(crate) fn module_compile_func<M: Module>(
        &mut self,
        module: &mut M,
        cache: Option<&mut Option<builtins::BuiltinDefinitions>>,
        name: &str,
        args: &[String],
        rest_param: Option<String>,
        body: &[Value],
    ) -> Result<(cranelift_module::FuncId, Vec<context::ClosureForm>), String> {
        self.module_clear_context(module);

        let int = module.target_config().pointer_type();

        self.data_ctx.define(b"%ld\n\0".to_vec().into_boxed_slice());
        let fmt_id = module
            .declare_data("printf_fmt", Linkage::Local, true, false)
            .map_err(|e| e.to_string())?;

        if !self.builtins_initialized {
            module
                .define_data(fmt_id, &self.data_ctx)
                .map_err(|e| e.to_string())?;
            self.builtins_initialized = true;
        }
        self.data_ctx.clear();

        // FuncIds are module-local. Only the owning JIT may retain them.
        let builtin_defs = match cache {
            Some(Some(defs)) => *defs,
            Some(slot) => *slot.insert(builtins::declare_builtins(module)?),
            None => builtins::declare_builtins(module)?,
        };

        // Function Signature: (env, args...)
        self.ctx.func.signature.params.push(AbiParam::new(int)); // env
        for _ in args {
            self.ctx.func.signature.params.push(AbiParam::new(int));
        }
        if rest_param.is_some() {
            self.ctx.func.signature.params.push(AbiParam::new(int));
        }
        self.ctx.func.signature.returns.push(AbiParam::new(int));

        // Store global signature early to avoid borrow check issues
        let signature = self.ctx.func.signature.clone();
        self.global_functions.insert(
            name.to_string(),
            FunctionMetadata {
                fixed_args: args.to_vec(),
                rest_param: rest_param.clone(),
                signature,
            },
        );

        let mut builder = FunctionBuilder::new(&mut self.ctx.func, &mut self.builder_context);
        let entry_block = builder.create_block();
        builder.append_block_params_for_function_params(entry_block);
        builder.switch_to_block(entry_block);
        builder.seal_block(entry_block);

        let printf_fmt_val = module.declare_data_in_func(fmt_id, builder.func);
        let builtins = Builtins {
            funcs: builtin_defs,
            printf_fmt: builder.ins().symbol_value(int, printf_fmt_val),
        };

        // Param 0 is env, Param 1..N are args
        let env_param = builder.block_params(entry_block)[0];

        let mut result_val = builder.ins().iconst(int, 0);

        // Imported bodies can only call statically linked module functions
        // and builtins. Caller globals must not shadow the latter.
        let prefix = crate::forms::modules::INTERNAL_PREFIX;
        let isolated = name.starts_with(prefix).then(|| {
            self.global_functions
                .iter()
                .filter(|(n, _)| n.starts_with(prefix))
                .map(|(n, m)| (n.clone(), m.clone()))
                .collect::<HashMap<_, _>>()
        });
        // Runtime dispatch tables belong to one file, even when another
        // imported file declares a protocol or multimethod of the same name.
        let private = name
            .strip_prefix(prefix)
            .and_then(|rest| rest.split_once('.'))
            .map(|(id, _)| {
                let owner = format!("{prefix}{id}.");
                self.global_variables
                    .iter()
                    .filter(|(key, _)| key.starts_with(&owner))
                    .map(|(key, data)| (key.clone(), *data))
                    .collect::<HashMap<_, _>>()
            });
        let compile_result = (|| {
            let mut trans_ctx = FunctionTranslationContext {
                jit: self.jit,
                callback_eval: self.aot_callbacks.contains(name),
                builder: &mut builder,
                module,
                builtins: &builtins,
                scopes: Vec::new(),
                closure_forms: Vec::new(),
                closure_scope_ids: Vec::new(),
                loop_frames: Vec::new(),
                try_frames: Vec::new(),
                locations: &self.locations,
                location: None,
                captured_vars: HashMap::new(),
                env_param: Some(env_param),
                ptr_type: int,
                global_functions: isolated.as_ref().unwrap_or(&self.global_functions),
                global_variables: private.as_ref().unwrap_or(&self.global_variables),
                conditional_globals: &self.conditional_globals,
            };

            trans_ctx.bind_parameters(entry_block, args, rest_param.as_ref(), body);
            for expr in body {
                result_val = trans_ctx.compile_expr(expr)?;
            }
            Ok::<_, String>(trans_ctx.closure_forms)
        })();

        if let Err(err) = compile_result {
            self.builder_context = FunctionBuilderContext::new();
            return Err(err);
        }

        builder.ins().return_(&[result_val]);
        builder.seal_all_blocks();
        builder.finalize(module.target_config());

        tracing::debug!(
            "Declaring function: {} with {} params",
            name,
            self.ctx.func.signature.params.len()
        );

        let id = module
            .declare_function(
                &function_symbol(name),
                Linkage::Export,
                &self.ctx.func.signature,
            )
            .map_err(|e| e.to_string())?;

        module
            .define_function(id, &mut self.ctx)
            .map_err(|e| e.to_string())?;

        Ok((id, compile_result?))
    }

    pub fn compile_top_level_init<M: Module>(
        &mut self,
        module: &mut M,
        name: &str,
        body: &[Value],
    ) -> Result<cranelift_module::FuncId, String> {
        self.module_clear_context(module);

        let int = module.target_config().pointer_type();

        if !self.builtins_initialized {
            self.data_ctx.define(b"%ld\n\0".to_vec().into_boxed_slice());
            let fmt_id = module
                .declare_data("printf_fmt", Linkage::Local, true, false)
                .map_err(|e| e.to_string())?;
            module
                .define_data(fmt_id, &self.data_ctx)
                .map_err(|e| e.to_string())?;
            self.builtins_initialized = true;
            self.data_ctx.clear();
        }

        let builtin_defs = builtins::declare_builtins(module)?;

        self.ctx.func.signature.params.push(AbiParam::new(int));
        self.ctx.func.signature.returns.push(AbiParam::new(int));

        let mut builder = FunctionBuilder::new(&mut self.ctx.func, &mut self.builder_context);
        let entry_block = builder.create_block();
        builder.append_block_params_for_function_params(entry_block);
        builder.switch_to_block(entry_block);
        builder.seal_block(entry_block);

        let fmt_id = module
            .declare_data("printf_fmt", Linkage::Local, true, false)
            .map_err(|e| e.to_string())?;
        let printf_fmt_val = module.declare_data_in_func(fmt_id, builder.func);
        let builtins = Builtins {
            funcs: builtin_defs,
            printf_fmt: builder.ins().symbol_value(int, printf_fmt_val),
        };

        let env_param = builder.block_params(entry_block)[0];
        let mut trans_ctx = FunctionTranslationContext {
            jit: self.jit,
            callback_eval: false,
            builder: &mut builder,
            module,
            builtins: &builtins,
            scopes: Vec::new(),
            closure_forms: Vec::new(),
            closure_scope_ids: Vec::new(),
            loop_frames: Vec::new(),
            try_frames: Vec::new(),
            locations: &self.locations,
            location: None,
            captured_vars: HashMap::new(),
            env_param: Some(env_param),
            ptr_type: int,
            global_functions: &self.global_functions,
            global_variables: &self.global_variables,
            conditional_globals: &self.conditional_globals,
        };

        trans_ctx.push_scope(HashMap::new());
        trans_ctx.initialize_builtin_globals()?;
        let mut result_val = trans_ctx.make_nil()?;
        for expr in body {
            result_val = trans_ctx.compile_top_level_expr(expr)?;
        }

        builder.ins().return_(&[result_val]);
        builder.seal_all_blocks();
        builder.finalize(module.target_config());

        let id = module
            .declare_function(name, Linkage::Local, &self.ctx.func.signature)
            .map_err(|e| e.to_string())?;
        module
            .define_function(id, &mut self.ctx)
            .map_err(|e| e.to_string())?;

        Ok(id)
    }

    pub fn compile_entry_point<M: Module>(
        &mut self,
        module: &mut M,
        _user_main_name: Option<&str>,
        _init_name: Option<&str>,
    ) -> Result<(), String> {
        self.module_clear_context(module);

        let int = module.target_config().pointer_type();

        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(int));
        let dlisp_main_id = module
            .declare_function("dlisp_main", Linkage::Import, &sig)
            .map_err(|e| e.to_string())?;

        let mut entry_sig = module.make_signature();
        entry_sig.params.push(AbiParam::new(int));
        entry_sig.returns.push(AbiParam::new(int));
        let entry_id = module
            .declare_function("dlisp_user_entry", Linkage::Local, &entry_sig)
            .map_err(|e| e.to_string())?;

        self.ctx
            .func
            .signature
            .returns
            .push(AbiParam::new(types::I32));

        let mut builder = FunctionBuilder::new(&mut self.ctx.func, &mut self.builder_context);
        let entry = builder.create_block();
        builder.switch_to_block(entry);

        // Macro expansion runs in the compiler process. The executable
        // starts with a fresh counter, including before top-level forms.
        let symbols = dlisp_runtime::builtin_values::symbol_count();
        if symbols != 0 {
            let reserve = builtins::declare_builtins(module)?.dlisp_reserve_symbol_ids;
            let local = module.declare_func_in_func(reserve, builder.func);
            let count = builder.ins().iconst(types::I64, symbols as i64);
            builder.ins().call(local, &[count]);
        }

        let local_entry = module.declare_func_in_func(entry_id, builder.func);
        let entry_addr = builder.ins().func_addr(int, local_entry);

        let local_dlisp_main = module.declare_func_in_func(dlisp_main_id, builder.func);
        builder.ins().call(local_dlisp_main, &[entry_addr]);

        let ret_val = builder.ins().iconst(types::I32, 0);
        builder.ins().return_(&[ret_val]);

        builder.seal_all_blocks();
        builder.finalize(module.target_config());

        let main_id = module
            .declare_function("main", Linkage::Export, &self.ctx.func.signature)
            .map_err(|e| e.to_string())?;

        module
            .define_function(main_id, &mut self.ctx)
            .map_err(|e| e.to_string())?;

        Ok(())
    }

    pub fn compile_program_entry<M: Module>(
        &mut self,
        module: &mut M,
        name: &str,
        init_name: Option<&str>,
        user_main_name: Option<&str>,
    ) -> Result<cranelift_module::FuncId, String> {
        self.module_clear_context(module);

        let int = module.target_config().pointer_type();
        self.ctx.func.signature.params.push(AbiParam::new(int));
        self.ctx.func.signature.returns.push(AbiParam::new(int));
        let local_sig = self.ctx.func.signature.clone();

        let mut builder = FunctionBuilder::new(&mut self.ctx.func, &mut self.builder_context);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        builder.seal_block(entry);

        let env_param = builder.block_params(entry)[0];
        let mut last_val = builder.ins().iconst(int, 0);

        if let Some(init_name) = init_name {
            let func_id = module
                .declare_function(init_name, Linkage::Local, &local_sig)
                .map_err(|e| e.to_string())?;
            let local_func = module.declare_func_in_func(func_id, builder.func);
            let call = builder.ins().call(local_func, &[env_param]);
            last_val = builder.inst_results(call)[0];

            if user_main_name.is_some() || self.global_variables.contains_key("main") {
                let sentinel_id = builtins::declare_builtins(module)?.dlisp_throw_sentinel;
                let sentinel_func = module.declare_func_in_func(sentinel_id, builder.func);
                let sentinel_call = builder.ins().call(sentinel_func, &[]);
                let sentinel = builder.inst_results(sentinel_call)[0];
                let init_threw = builder.ins().icmp(IntCC::Equal, last_val, sentinel);
                let return_error = builder.create_block();
                let run_main = builder.create_block();
                builder
                    .ins()
                    .brif(init_threw, return_error, &[], run_main, &[]);

                builder.switch_to_block(return_error);
                builder.ins().return_(&[last_val]);
                builder.switch_to_block(run_main);
            }
        }

        let entry = user_main_name
            .map(|name| {
                self.global_functions
                    .get(name)
                    .map(|meta| (name, meta))
                    .ok_or_else(|| format!("Undefined entry function: {name}"))
            })
            .transpose()?;
        if entry.is_some_and(|(_, meta)| !meta.fixed_args.is_empty()) {
            return Err(
                "main must accept zero arguments. Use (script-args) for command-line arguments"
                    .into(),
            );
        }
        if let Some(data_id) = self.global_variables.get("main") {
            // The top-level initializer may have replaced the entry point.
            let global = module.declare_data_in_func(*data_id, builder.func);
            let addr = builder.ins().symbol_value(int, global);
            let main = builder.ins().atomic_load(int, MemFlagsData::new(), addr);
            let invoke = builtins::declare_builtins(module)?.dlisp_call_user_main;
            let local = module.declare_func_in_func(invoke, builder.func);
            let call = builder.ins().call(local, &[main]);
            last_val = builder.inst_results(call)[0];
        } else if let Some((user_main_name, meta)) = entry {
            let func_id = module
                .declare_function(
                    &function_symbol(user_main_name),
                    Linkage::Export,
                    &meta.signature,
                )
                .map_err(|e| e.to_string())?;
            let local_func = module.declare_func_in_func(func_id, builder.func);
            let mut args = vec![env_param];
            if meta.rest_param.is_some() {
                let nil_id = builtins::declare_builtins(module)?.dlisp_make_nil;
                let nil_func = module.declare_func_in_func(nil_id, builder.func);
                let nil = builder.ins().call(nil_func, &[]);
                args.push(builder.inst_results(nil)[0]);
            }
            let call = builder.ins().call(local_func, &args);
            last_val = builder.inst_results(call)[0];
        }

        builder.ins().return_(&[last_val]);
        builder.seal_all_blocks();
        builder.finalize(module.target_config());

        let id = module
            .declare_function(name, Linkage::Local, &self.ctx.func.signature)
            .map_err(|e| e.to_string())?;
        module
            .define_function(id, &mut self.ctx)
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    fn module_clear_context<M: Module>(&mut self, module: &mut M) {
        module.clear_context(&mut self.ctx);
    }
}
