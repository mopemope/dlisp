use super::try_catch::throw_message;
use crate::ast::Value;
use crate::codegen::context::FunctionTranslationContext;
use cranelift::prelude::{Value as IrValue, *};
use cranelift_module::Module;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow::{self, Break, Continue};

pub fn compile_let<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
    sequential: bool,
) -> Result<IrValue, String> {
    let form = if sequential { "let*" } else { "let" };
    let Some(bindings_clause) = list.get(1) else {
        return throw_message(ctx, &format!("{form} requires at least a list of bindings"));
    };
    let bindings: &[Value] = match bindings_clause {
        Value::List(l) => l,
        Value::Nil => &[],
        _ => {
            return throw_message(ctx, &format!("{form} bindings must be a list"));
        }
    };
    // A malformed later binding can stop lowering after let* has opened
    // scopes. The surrounding catch handler must see the original scope.
    let depth = ctx.scopes.len();
    let result = compile_bindings(ctx, form, bindings, &list[2..], sequential);
    while ctx.scopes.len() > depth {
        ctx.pop_scope();
    }
    result
}

fn compile_bindings<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    form: &str,
    bindings: &[Value],
    body: &[Value],
    sequential: bool,
) -> Result<IrValue, String> {
    let shared_bindings = super::binding_uses::mutable_captures(bindings, body, sequential);

    // Validate and unpack each value before evaluating the next initializer.
    // Only let* makes the resulting names visible to subsequent initializers.
    let mut pending = Vec::new();
    for (binding, shared) in bindings.iter().zip(&shared_bindings) {
        let Value::List(pair) = binding else {
            return throw_message(ctx, &format!("{form} binding must be a list"));
        };
        let [pattern, init] = pair.as_slice() else {
            return throw_message(
                ctx,
                &format!("{form} binding must be a list of two elements: (pattern value)"),
            );
        };
        let val = ctx.compile_expr(init)?;
        super::control::ensure_open_block(ctx);
        if let Break(message) = unpack_pattern(ctx, pattern, val, shared, &mut pending)? {
            return throw_message(ctx, message);
        }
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

    super::control::compile_body(ctx, body)
}

fn unpack_pattern<'a, M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    pattern: &'a Value,
    val: IrValue,
    shared: &HashSet<String>,
    pending: &mut Vec<(&'a str, IrValue, bool)>,
) -> Result<ControlFlow<&'static str>, String> {
    match pattern {
        Value::Symbol(name) => {
            pending.push((name, val, shared.contains(name)));
            Ok(Continue(()))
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
                    let Some(rest_pat) = iter.next() else {
                        return Ok(Break("&rest must be followed by a variable"));
                    };
                    if iter.next().is_some() {
                        return Ok(Break(
                            "&rest must be the last element in destructuring pattern",
                        ));
                    }
                    return unpack_pattern(ctx, rest_pat, current, shared, pending);
                }

                let car_func = ctx
                    .module
                    .declare_func_in_func(ctx.builtins.funcs.dlisp_car, ctx.builder.func);
                let car_call = ctx.builder.ins().call(car_func, &[current]);
                let car_val = ctx.builder.inst_results(car_call)[0];
                if let stop @ Break(_) = unpack_pattern(ctx, item, car_val, shared, pending)? {
                    return Ok(stop);
                }

                let cdr_func = ctx
                    .module
                    .declare_func_in_func(ctx.builtins.funcs.dlisp_cdr, ctx.builder.func);
                let cdr_call = ctx.builder.ins().call(cdr_func, &[current]);
                current = ctx.builder.inst_results(cdr_call)[0];
            }
            Ok(Continue(()))
        }
        _ => Ok(Break("invalid destructuring pattern")),
    }
}
