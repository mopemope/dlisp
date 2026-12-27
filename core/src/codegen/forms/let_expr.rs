use crate::ast::Value;
use crate::codegen::context::FunctionTranslationContext;
use cranelift::prelude::{Value as IrValue, *};
use cranelift_module::Module;
use std::collections::{HashMap, HashSet};

pub fn compile_let<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
    sequential: bool,
) -> Result<IrValue, String> {
    let form = if sequential { "let*" } else { "let" };
    let Some(bindings_clause) = list.get(1) else {
        return super::try_catch::throw_message(
            ctx,
            &format!("{form} requires at least a list of bindings"),
        );
    };
    let bindings = match bindings_clause {
        Value::List(l) => l,
        Value::Nil => &Vec::new()[..],
        _ => {
            return super::try_catch::throw_message(
                ctx,
                &format!("{form} bindings must be a list"),
            );
        }
    };
    let shared_bindings = super::binding_uses::mutable_captures(bindings, &list[2..], sequential);

    // Validate and unpack each value before evaluating the next initializer.
    // Only let* makes the resulting names visible to subsequent initializers.
    let mut pending = Vec::new();
    for (binding, shared) in bindings.iter().zip(&shared_bindings) {
        let Value::List(pair) = binding else {
            return Err(format!("{form} binding must be a list"));
        };
        let [pattern, init] = pair.as_slice() else {
            return Err(format!("{form} binding invalid"));
        };
        let val = ctx.compile_expr(init)?;
        super::control::ensure_open_block(ctx);
        unpack_pattern(ctx, pattern, val, shared, &mut pending)?;
        if sequential {
            ctx.push_scope(HashMap::new());
            for (name, val, shared) in pending.drain(..) {
                ctx.bind_local(name, val, shared);
            }
        }
    }
    if !sequential {
        ctx.push_scope(HashMap::new());
        for (name, val, shared) in pending {
            ctx.bind_local(name, val, shared);
        }
    }

    let mut res = ctx.make_nil()?;
    for expr in &list[2..] {
        res = ctx.compile_expr(expr)?;
    }

    let scopes = if sequential { bindings.len() } else { 1 };
    for _ in 0..scopes {
        ctx.pop_scope();
    }

    Ok(res)
}

fn unpack_pattern<'a, M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    pattern: &'a Value,
    val: IrValue,
    shared: &HashSet<String>,
    pending: &mut Vec<(&'a str, IrValue, bool)>,
) -> Result<(), String> {
    match pattern {
        Value::Symbol(name) => {
            pending.push((name, val, shared.contains(name)));
            Ok(())
        }
        Value::List(items) => {
            let check = ctx.module.declare_func_in_func(
                ctx.builtins.funcs.dlisp_require_binding_list,
                ctx.builder.func,
            );
            let call = ctx.builder.ins().call(check, &[val]);
            let mut current = ctx.escape_on_thrown(ctx.builder.inst_results(call)[0])?;
            let mut iter = items.iter().peekable();
            while let Some(item) = iter.next() {
                if let Value::Symbol(s) = item
                    && s == "&rest"
                {
                    let rest_pat = iter
                        .next()
                        .ok_or_else(|| "&rest must be followed by a variable".to_string())?;
                    if iter.next().is_some() {
                        return Err(
                            "&rest must be the last element in destructuring pattern".to_string()
                        );
                    }
                    return unpack_pattern(ctx, rest_pat, current, shared, pending);
                }

                let car_func = ctx
                    .module
                    .declare_func_in_func(ctx.builtins.funcs.dlisp_car, ctx.builder.func);
                let car_call = ctx.builder.ins().call(car_func, &[current]);
                let car_val = ctx.builder.inst_results(car_call)[0];
                unpack_pattern(ctx, item, car_val, shared, pending)?;

                let cdr_func = ctx
                    .module
                    .declare_func_in_func(ctx.builtins.funcs.dlisp_cdr, ctx.builder.func);
                let cdr_call = ctx.builder.ins().call(cdr_func, &[current]);
                current = ctx.builder.inst_results(cdr_call)[0];
            }
            Ok(())
        }
        _ => Err("invalid destructuring pattern".to_string()),
    }
}
