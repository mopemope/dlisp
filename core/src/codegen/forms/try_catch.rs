use crate::ast::Value;
use crate::codegen::context::FunctionTranslationContext;
use cranelift::prelude::{Value as IrValue, *};
use cranelift_module::Module;
use std::collections::HashMap;

use super::control::ensure_open_block;

/// Lowers `(try body... (catch var handler-body...))`.
///
/// The catch block is registered on `ctx.try_frames` while the body is
/// compiled. A `throw` (or a user call returning the throw sentinel) inside
/// the body jumps there with the thrown value pending in thread-local state;
/// the handler takes it, wraps it in an error value, and binds `var`.
pub fn compile_try<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    // `(try)` evaluates to nil, matching the interpreter.
    if list.len() < 2 {
        return ctx.make_nil();
    }

    let mut body: &[Value] = &list[1..];
    let mut catch_var: Option<String> = None;
    let mut catch_body: &[Value] = &[];

    if let Some(Value::List(last_list)) = body.last()
        && !last_list.is_empty()
        && let Value::Symbol(s) = &last_list[0]
        && s == "catch"
    {
        if last_list.len() < 2 {
            return throw_message(ctx, "catch requires a variable name");
        }
        let Value::Symbol(var) = &last_list[1] else {
            return throw_message(ctx, "catch variable must be a symbol");
        };
        catch_var = Some(var.clone());
        catch_body = &last_list[2..];
        body = &body[..body.len() - 1];
    }

    let slot =
        ctx.builder
            .create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));

    let catch_block = ctx.builder.create_block();
    let merge_block = ctx.builder.create_block();

    ctx.try_frames.push(catch_block);

    let mut body_result = ctx.make_nil()?;
    for expr in body {
        body_result = ctx.compile_expr(expr)?;
        ensure_open_block(ctx);
    }

    ctx.try_frames.pop();

    // Normal path: body completed without throwing.
    ctx.store_stack_ptr(slot, body_result);
    ctx.builder.ins().jump(merge_block, &[]);

    // Catch path: seal now that all predecessors (throw sites / call-site
    // escapes emitted during body compilation) are registered.
    ctx.builder.switch_to_block(catch_block);
    ctx.builder.seal_block(catch_block);

    if let Some(var) = catch_var {
        let thrown = call_take_thrown(ctx)?;
        let err_val = call_make_error(ctx, thrown)?;
        ctx.push_scope(HashMap::new());
        let shared = super::binding_uses::shared_names(catch_body);
        ctx.bind_local(&var, err_val, shared.contains(&var));

        let mut handler_result = ctx.make_nil()?;
        for expr in catch_body {
            handler_result = ctx.compile_expr(expr)?;
            ensure_open_block(ctx);
        }

        ctx.pop_scope();

        ctx.store_stack_ptr(slot, handler_result);
        ctx.builder.ins().jump(merge_block, &[]);
    } else {
        // No catch clause: the throw escapes this try. Escape to the
        // enclosing try's catch block when one exists (the interpreter
        // bubbles the failure outward), otherwise return the sentinel out
        // of the current function so callers propagate it. The sentinel is
        // fetched explicitly here: the normal-path body_result does not
        // dominate this block.
        match ctx.try_frames.last().copied() {
            Some(outer_catch_block) => {
                ctx.builder.ins().jump(outer_catch_block, &[]);
            }
            None => {
                let sentinel = call_throw_sentinel(ctx)?;
                ctx.builder.ins().return_(&[sentinel]);
            }
        }
    }

    ctx.builder.switch_to_block(merge_block);
    ctx.builder.seal_block(merge_block);
    Ok(ctx.load_stack_ptr(slot))
}

/// Lowers `(throw expr)`: evaluates the argument, stores it in thread-local
/// throw state, and escapes with the sentinel. Inside a `try` body the value
/// jumps to the innermost catch block; otherwise it returns out of the
/// current function so callers propagate it.
pub fn compile_throw<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    if list.len() != 2 {
        return throw_message(ctx, "throw requires exactly 1 argument");
    }

    let val = ctx.compile_expr(&list[1])?;
    ensure_open_block(ctx);

    let sentinel = throw_value(ctx, val);
    // A throw terminates its block even inside try. Let enclosing expressions
    // finish lowering into unreachable code, never after the catch jump.
    ensure_open_block(ctx);
    Ok(sentinel)
}

pub(in crate::codegen) fn throw_message<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    message: &str,
) -> Result<IrValue, String> {
    let value = ctx.compile_expr(&Value::String(message.into()))?;
    throw_value(ctx, value);
    ensure_open_block(ctx);
    ctx.make_nil()
}

/// Raises an already evaluated value and terminates the current block.
pub(in crate::codegen) fn throw_value<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    val: IrValue,
) -> IrValue {
    let func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_throw, ctx.builder.func);
    let call = ctx.builder.ins().call(func, &[val]);
    let sentinel = ctx.builder.inst_results(call)[0];

    ctx.propagate_throw(sentinel);
    sentinel
}

fn call_take_thrown<M: Module>(ctx: &mut FunctionTranslationContext<M>) -> Result<IrValue, String> {
    let func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_take_thrown, ctx.builder.func);
    let call = ctx.builder.ins().call(func, &[]);
    Ok(ctx.builder.inst_results(call)[0])
}

fn call_throw_sentinel<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
) -> Result<IrValue, String> {
    let func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_throw_sentinel, ctx.builder.func);
    let call = ctx.builder.ins().call(func, &[]);
    Ok(ctx.builder.inst_results(call)[0])
}

fn call_make_error<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    inner: IrValue,
) -> Result<IrValue, String> {
    let func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_make_error, ctx.builder.func);
    let call = ctx.builder.ins().call(func, &[inner]);
    Ok(ctx.builder.inst_results(call)[0])
}
