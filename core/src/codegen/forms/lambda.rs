use crate::ast::Value;
use crate::codegen::LAMBDA_COUNTER;
use crate::codegen::context::{Builtins, CapturedVariable, FunctionTranslationContext};
use cranelift::prelude::{Value as IrValue, *};

use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{Linkage, Module};
use std::collections::HashMap;
use std::sync::atomic::Ordering;

pub fn compile_lambda<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    if list.len() < 3 {
        return Err("lambda requires args and body".to_string());
    }

    let args_val = &list[1];
    let body = &list[2..];

    let params = match args_val {
        Value::List(l) => l,
        _ => return Err("lambda args must be a list".to_string()),
    };

    let mut arg_names = Vec::new();
    let mut rest_param = None;
    let mut i = 0;
    while i < params.len() {
        match &params[i] {
            Value::Symbol(s) if s == "&rest" => {
                if i + 1 >= params.len() {
                    return Err("&rest requires a parameter name".to_string());
                }
                match &params[i + 1] {
                    Value::Symbol(rest_name) => rest_param = Some(rest_name.clone()),
                    _ => return Err("&rest parameter must be a symbol".to_string()),
                }
                if i + 2 < params.len() {
                    return Err("&rest parameter must be last in the parameter list".to_string());
                }
                break;
            }
            Value::Symbol(s) => arg_names.push(s.clone()),
            _ => return Err("lambda param must be a symbol".to_string()),
        }
        i += 1;
    }

    // 1. Analyze Free Variables
    let mut bound = arg_names.clone();
    bound.extend(rest_param.iter().cloned());
    let mut free_vars = super::binding_uses::free_variables(body, &bound);
    free_vars.retain(|name| {
        // A global already has a stable slot available to the lambda. Keep
        // it distinct from a captured local for conditional defvar checks.
        !ctx.resolves_to_global(name)
            && (ctx.is_variable_bound(name)
                || (!crate::codegen::COMPILED_BUILTINS.contains(&name.as_str())
                    && dlisp_runtime::builtin_values::id(name).is_none()))
    });

    // 2. Allocate Environment
    let ptr_size = ctx.ptr_type.bytes() as usize;
    let env_size = (free_vars.len() * ptr_size) as i64;

    // Malloc env if size > 0
    let env_ptr_val = if env_size > 0 {
        ctx.gc_alloc(env_size)
    } else {
        ctx.builder.ins().iconst(ctx.ptr_type, 0) // NULL
    };

    // 3. Populate Environment
    let mut captures = HashMap::new();
    let mut lexical = true;
    let mut layout = Vec::with_capacity(free_vars.len());
    for (i, var_name) in free_vars.iter().enumerate() {
        let (value, shared) = ctx.capture_variable(var_name)?;
        // A linked function is a late lookup, not an immutable local.
        lexical &= ctx.is_variable_bound(var_name);
        layout.push((var_name.clone(), shared));
        let offset = (i * ptr_size) as i32;
        ctx.builder
            .ins()
            .store(MemFlagsData::new(), value, env_ptr_val, offset);
        captures.insert(var_name.clone(), CapturedVariable { offset, shared });
    }

    // 4. Compile Lambda Function
    let lambda_name = format!("lambda_{}", LAMBDA_COUNTER.fetch_add(1, Ordering::Relaxed));
    let mut inner_ctx = cranelift::codegen::Context::new();
    let mut builder_context = FunctionBuilderContext::new();
    let int = ctx.ptr_type;
    let nested;

    // Signature: (env, args...)
    inner_ctx.func.signature.params.push(AbiParam::new(int));
    for _ in &arg_names {
        inner_ctx.func.signature.params.push(AbiParam::new(int));
    }
    if rest_param.is_some() {
        inner_ctx.func.signature.params.push(AbiParam::new(int));
    }
    inner_ctx.func.signature.returns.push(AbiParam::new(int));

    {
        let mut builder = FunctionBuilder::new(&mut inner_ctx.func, &mut builder_context);
        let entry_block = builder.create_block();
        builder.append_block_params_for_function_params(entry_block);
        builder.switch_to_block(entry_block);

        // Import builtins
        let fmt_id = ctx
            .module
            .declare_data("printf_fmt", Linkage::Local, true, false)
            .map_err(|e| e.to_string())?;
        let printf_fmt_val = ctx.module.declare_data_in_func(fmt_id, builder.func);
        let inner_builtins = Builtins {
            funcs: ctx.builtins.funcs,
            printf_fmt: builder.ins().symbol_value(int, printf_fmt_val),
        };

        let env_param = builder.block_params(entry_block)[0];

        let mut result_val = builder.ins().iconst(int, 0);

        {
            let mut trans_ctx = FunctionTranslationContext {
                builder: &mut builder,
                module: ctx.module,
                builtins: &inner_builtins,
                scopes: Vec::new(),
                closure_forms: Vec::new(),
                closure_scope_ids: Vec::new(),
                loop_frames: Vec::new(),
                try_frames: Vec::new(),
                locations: ctx.locations,
                location: ctx.location,
                captured_vars: captures,
                env_param: Some(env_param),
                ptr_type: int,
                global_functions: ctx.global_functions,
                global_variables: ctx.global_variables,
                conditional_globals: ctx.conditional_globals,
            };

            trans_ctx.bind_parameters(entry_block, &arg_names, rest_param.as_ref(), body);
            for expr in body {
                result_val = trans_ctx.compile_expr(expr)?;
            }
            nested = trans_ctx.closure_forms;
        }

        builder.ins().return_(&[result_val]);
        builder.seal_all_blocks();
        builder.finalize(ctx.module.target_config());
    }

    let id = ctx
        .module
        .declare_function(&lambda_name, Linkage::Export, &inner_ctx.func.signature)
        .map_err(|e| e.to_string())?;
    ctx.module
        .define_function(id, &mut inner_ctx)
        .map_err(|e| e.to_string())?;

    let key_form = ctx
        .closure_forms
        .iter()
        .find_map(|f| (f.form == list).then_some(f.key))
        .unwrap_or_else(|| LAMBDA_COUNTER.fetch_add(1, Ordering::Relaxed) + 1);
    ctx.closure_forms
        .push(crate::codegen::context::ClosureForm {
            form: list.to_vec(),
            key: key_form,
            entry: id,
            captures: lexical.then_some(layout),
            nested,
        });
    let key_form = ctx.builder.ins().iconst(types::I64, key_form as i64);
    let key_scope = ctx.closure_scope_id();
    ctx.make_compiled_closure(
        id,
        arg_names.len(),
        rest_param.is_some(),
        env_ptr_val,
        key_form,
        key_scope,
    )
}
