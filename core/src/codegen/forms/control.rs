use super::try_catch::throw_message;
use crate::ast::Value;
use crate::codegen::context::{FunctionTranslationContext, LoopFrame};
use crate::forms::dolist::INVALID_COLLECTION_ERROR;
use cranelift::codegen::ir::StackSlot;
use cranelift::prelude::{Value as IrValue, *};
use cranelift_module::Module;
use std::collections::HashMap;

fn make_bool<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    value: bool,
) -> Result<IrValue, String> {
    let raw = ctx
        .builder
        .ins()
        .iconst(types::I8, if value { 1 } else { 0 });
    let func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_make_bool, ctx.builder.func);
    let call = ctx.builder.ins().call(func, &[raw]);
    Ok(ctx.builder.inst_results(call)[0])
}

/// Calls a `(DlispValue*) -> DlispValue*` runtime helper.
fn call_unary<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    func_id: cranelift_module::FuncId,
    arg: IrValue,
) -> Result<IrValue, String> {
    let func = ctx.module.declare_func_in_func(func_id, ctx.builder.func);
    let call = ctx.builder.ins().call(func, &[arg]);
    Ok(ctx.builder.inst_results(call)[0])
}

/// Calls a `(DlispValue*, DlispValue*) -> DlispValue*` runtime helper.
fn call_binary<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    func_id: cranelift_module::FuncId,
    arg0: IrValue,
    arg1: IrValue,
) -> Result<IrValue, String> {
    let func = ctx.module.declare_func_in_func(func_id, ctx.builder.func);
    let call = ctx.builder.ins().call(func, &[arg0, arg1]);
    Ok(ctx.builder.inst_results(call)[0])
}

fn make_int<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    value: i64,
) -> Result<IrValue, String> {
    let raw = ctx.builder.ins().iconst(types::I64, value);
    call_unary(ctx, ctx.builtins.funcs.dlisp_make_int, raw)
}

fn compile_truthy<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    val: IrValue,
) -> Result<IrValue, String> {
    let func = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_is_truthy, ctx.builder.func);
    let call = ctx.builder.ins().call(func, &[val]);
    Ok(ctx.builder.inst_results(call)[0])
}

fn result_slot<M: Module>(ctx: &mut FunctionTranslationContext<M>) -> StackSlot {
    ctx.builder
        .create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3))
}

/// True when the current block already ends in a terminator instruction.
pub(crate) fn block_terminated<M: Module>(ctx: &FunctionTranslationContext<M>) -> bool {
    let Some(block) = ctx.builder.current_block() else {
        return false;
    };
    let Some(last) = ctx.builder.func.layout.last_inst(block) else {
        return false;
    };
    ctx.builder.func.dfg.insts[last].opcode().is_terminator()
}

/// After compiling an expression that may have terminated the current block
/// (e.g. an unconditional `recur`), reopen a fresh block so the caller can
/// keep emitting instructions. Anything emitted there is dead code, matching
/// the interpreter's abort-on-recur semantics.
pub(crate) fn ensure_open_block<M: Module>(ctx: &mut FunctionTranslationContext<M>) {
    if block_terminated(ctx) {
        let dead = ctx.builder.create_block();
        ctx.builder.switch_to_block(dead);
        // No predecessor will ever be added to this block.
        ctx.builder.seal_block(dead);
    }
}

pub(super) fn compile_body<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    body: &[Value],
) -> Result<IrValue, String> {
    let Some((last, prefix)) = body.split_last() else {
        return ctx.make_nil();
    };
    for expr in prefix {
        ctx.compile_expr(expr)?;
        ensure_open_block(ctx);
    }
    let result = ctx.compile_expr(last)?;
    ensure_open_block(ctx);
    Ok(result)
}

pub fn compile_progn<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    compile_body(ctx, &list[1..])
}

pub fn compile_when<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
    unless: bool,
) -> Result<IrValue, String> {
    if list.len() < 2 {
        let op = if unless { "unless" } else { "when" };
        return throw_message(ctx, &format!("{op} requires at least a condition"));
    }

    let cond_val = ctx.compile_expr(&list[1])?;
    ensure_open_block(ctx);
    let truthy = compile_truthy(ctx, cond_val)?;

    let body_block = ctx.builder.create_block();
    let nil_block = ctx.builder.create_block();
    let merge_block = ctx.builder.create_block();
    let slot = result_slot(ctx);

    if unless {
        ctx.builder
            .ins()
            .brif(truthy, nil_block, &[], body_block, &[]);
    } else {
        ctx.builder
            .ins()
            .brif(truthy, body_block, &[], nil_block, &[]);
    }

    ctx.builder.switch_to_block(body_block);
    ctx.builder.seal_block(body_block);
    let body_val = compile_body(ctx, &list[2..])?;
    ctx.store_stack_ptr(slot, body_val);
    ctx.builder.ins().jump(merge_block, &[]);

    ctx.builder.switch_to_block(nil_block);
    ctx.builder.seal_block(nil_block);
    let nil_val = ctx.make_nil()?;
    ctx.store_stack_ptr(slot, nil_val);
    ctx.builder.ins().jump(merge_block, &[]);

    ctx.builder.switch_to_block(merge_block);
    ctx.builder.seal_block(merge_block);
    Ok(ctx.load_stack_ptr(slot))
}

pub fn compile_and<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    let args = &list[1..];
    if args.is_empty() {
        return make_bool(ctx, true);
    }

    let slot = result_slot(ctx);
    let end_block = ctx.builder.create_block();

    for (idx, expr) in args.iter().enumerate() {
        let val = ctx.compile_expr(expr)?;
        ensure_open_block(ctx);
        ctx.store_stack_ptr(slot, val);

        if idx + 1 == args.len() {
            ctx.builder.ins().jump(end_block, &[]);
            break;
        }

        let truthy = compile_truthy(ctx, val)?;
        let next_block = ctx.builder.create_block();
        ctx.builder
            .ins()
            .brif(truthy, next_block, &[], end_block, &[]);
        ctx.builder.switch_to_block(next_block);
        ctx.builder.seal_block(next_block);
    }

    ctx.builder.switch_to_block(end_block);
    ctx.builder.seal_block(end_block);
    Ok(ctx.load_stack_ptr(slot))
}

pub fn compile_or<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    let args = &list[1..];
    if args.is_empty() {
        return ctx.make_nil();
    }

    let slot = result_slot(ctx);
    let end_block = ctx.builder.create_block();

    for (idx, expr) in args.iter().enumerate() {
        let val = ctx.compile_expr(expr)?;
        ensure_open_block(ctx);
        ctx.store_stack_ptr(slot, val);

        if idx + 1 == args.len() {
            ctx.builder.ins().jump(end_block, &[]);
            break;
        }

        let truthy = compile_truthy(ctx, val)?;
        let next_block = ctx.builder.create_block();
        ctx.builder
            .ins()
            .brif(truthy, end_block, &[], next_block, &[]);
        ctx.builder.switch_to_block(next_block);
        ctx.builder.seal_block(next_block);
    }

    ctx.builder.switch_to_block(end_block);
    ctx.builder.seal_block(end_block);
    Ok(ctx.load_stack_ptr(slot))
}

pub fn compile_cond<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    let clauses = &list[1..];
    if clauses.is_empty() {
        return ctx.make_nil();
    }

    let slot = result_slot(ctx);
    let end_block = ctx.builder.create_block();

    for clause in clauses {
        let Value::List(items) = clause else {
            throw_message(ctx, "cond clause must be a list")?;
            break;
        };
        if items.is_empty() {
            throw_message(ctx, "cond clause must be a non-empty list")?;
            break;
        }

        let test_val = ctx.compile_expr(&items[0])?;
        ensure_open_block(ctx);
        let truthy = compile_truthy(ctx, test_val)?;
        let body_block = ctx.builder.create_block();
        let next_block = ctx.builder.create_block();
        ctx.builder
            .ins()
            .brif(truthy, body_block, &[], next_block, &[]);

        ctx.builder.switch_to_block(body_block);
        ctx.builder.seal_block(body_block);
        let result = if items.len() == 1 {
            test_val
        } else {
            compile_body(ctx, &items[1..])?
        };
        ctx.store_stack_ptr(slot, result);
        ctx.builder.ins().jump(end_block, &[]);

        ctx.builder.switch_to_block(next_block);
        ctx.builder.seal_block(next_block);
    }

    let nil_val = ctx.make_nil()?;
    ctx.store_stack_ptr(slot, nil_val);
    ctx.builder.ins().jump(end_block, &[]);

    ctx.builder.switch_to_block(end_block);
    ctx.builder.seal_block(end_block);
    Ok(ctx.load_stack_ptr(slot))
}

fn checkpoint<M: Module>(ctx: &mut FunctionTranslationContext<M>) -> Result<(), String> {
    let function = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_loop_checkpoint, ctx.builder.func);
    let call = ctx.builder.ins().call(function, &[]);
    ctx.escape_on_thrown(ctx.builder.inst_results(call)[0])?;
    Ok(())
}

pub fn compile_while<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    if list.len() < 2 {
        return throw_message(ctx, "while requires at least 1 argument (condition)");
    }

    let header_block = ctx.builder.create_block();
    let body_block = ctx.builder.create_block();
    let end_block = ctx.builder.create_block();

    // The loop evaluates to the last body value of the final iteration,
    // or nil when the condition is false immediately.
    let slot = result_slot(ctx);
    let nil_val = ctx.make_nil()?;
    ctx.store_stack_ptr(slot, nil_val);
    ctx.builder.ins().jump(header_block, &[]);

    ctx.builder.switch_to_block(header_block);
    let cond_val = ctx.compile_expr(&list[1])?;
    ensure_open_block(ctx);
    let truthy = compile_truthy(ctx, cond_val)?;
    ctx.builder
        .ins()
        .brif(truthy, body_block, &[], end_block, &[]);

    ctx.builder.switch_to_block(body_block);
    ctx.builder.seal_block(body_block);
    for expr in &list[2..] {
        let val = ctx.compile_expr(expr)?;
        ensure_open_block(ctx);
        ctx.store_stack_ptr(slot, val);
    }
    checkpoint(ctx)?;
    ctx.builder.ins().jump(header_block, &[]);

    ctx.builder.switch_to_block(end_block);
    ctx.builder.seal_block(end_block);
    ctx.builder.seal_block(header_block);
    Ok(ctx.load_stack_ptr(slot))
}

pub fn compile_dotimes<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    let (var_name, init) = match crate::forms::dotimes::binding(&list[1..]) {
        Ok(pair) => pair,
        Err(message) => return throw_message(ctx, message),
    };

    // The count is evaluated once, before the loop starts.
    let count_val = ctx.compile_expr(init)?;
    ensure_open_block(ctx);
    let checked = call_unary(
        ctx,
        ctx.builtins.funcs.dlisp_require_dotimes_count,
        count_val,
    )?;
    let count_val = ctx.escape_on_thrown(checked)?;
    let zero_val = make_int(ctx, 0)?;
    let one_val = make_int(ctx, 1)?;

    let counter = ctx.builder.declare_var(ctx.ptr_type);
    ctx.builder.def_var(counter, zero_val);

    // Assigning to the Lisp binding only affects the current iteration.
    ctx.push_scope(HashMap::new());
    let captured = super::binding_uses::loop_captures(&list[2..]);
    let binding_var = ctx.bind_local(var_name, zero_val, captured.contains(var_name));

    let header_block = ctx.builder.create_block();
    let body_block = ctx.builder.create_block();
    let end_block = ctx.builder.create_block();
    ctx.builder.ins().jump(header_block, &[]);

    ctx.builder.switch_to_block(header_block);
    let i_val = ctx.builder.use_var(counter);
    let cmp_val = call_binary(ctx, ctx.builtins.funcs.dlisp_lt, i_val, count_val)?;
    let truthy = compile_truthy(ctx, cmp_val)?;
    ctx.builder
        .ins()
        .brif(truthy, body_block, &[], end_block, &[]);

    ctx.builder.switch_to_block(body_block);
    ctx.builder.seal_block(body_block);
    ctx.assign_local(binding_var, i_val);
    for expr in &list[2..] {
        ctx.compile_expr(expr)?;
        ensure_open_block(ctx);
    }
    let next_val = call_binary(ctx, ctx.builtins.funcs.dlisp_add, i_val, one_val)?;
    checkpoint(ctx)?;
    ctx.builder.def_var(counter, next_val);
    ctx.builder.ins().jump(header_block, &[]);

    ctx.builder.switch_to_block(end_block);
    ctx.builder.seal_block(end_block);
    ctx.builder.seal_block(header_block);

    ctx.pop_scope();
    ctx.make_nil()
}

pub fn compile_dolist<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    let (var_name, init) = match crate::forms::dolist::binding(&list[1..]) {
        Ok(pair) => pair,
        Err(message) => return throw_message(ctx, message),
    };

    // The collection is evaluated once; vectors are normalized to lists
    // so a single cons walk handles lists, vectors, and nil.
    let coll_val = ctx.compile_expr(init)?;
    ensure_open_block(ctx);
    let vec_check = call_unary(ctx, ctx.builtins.funcs.dlisp_vector_p, coll_val)?;
    let is_vector = compile_truthy(ctx, vec_check)?;

    let conv_block = ctx.builder.create_block();
    let list_block = ctx.builder.create_block();
    let error_block = ctx.builder.create_block();
    let merge_block = ctx.builder.create_block();
    let iter_val = ctx.builder.append_block_param(merge_block, ctx.ptr_type);

    ctx.builder
        .ins()
        .brif(is_vector, conv_block, &[], list_block, &[]);

    ctx.builder.switch_to_block(conv_block);
    ctx.builder.seal_block(conv_block);
    let as_list = call_unary(ctx, ctx.builtins.funcs.dlisp_vector_to_list, coll_val)?;
    let as_list = ctx.escape_on_thrown(as_list)?;
    ctx.builder.ins().jump(merge_block, &[as_list.into()]);

    ctx.builder.switch_to_block(list_block);
    ctx.builder.seal_block(list_block);
    let list_check = call_unary(ctx, ctx.builtins.funcs.dlisp_list_p, coll_val)?;
    let list_or_nil = compile_truthy(ctx, list_check)?;
    let list_or_nil = ctx
        .builder
        .ins()
        .icmp_imm_u(IntCC::NotEqual, list_or_nil, 0);
    // Some compiled expressions (including `if` without an else) represent nil as null.
    let is_null = ctx.builder.ins().icmp_imm_u(IntCC::Equal, coll_val, 0);
    let valid = ctx.builder.ins().bor(list_or_nil, is_null);
    ctx.builder
        .ins()
        .brif(valid, merge_block, &[coll_val.into()], error_block, &[]);

    ctx.builder.switch_to_block(error_block);
    ctx.builder.seal_block(error_block);
    let message = ctx.compile_expr(&Value::String(INVALID_COLLECTION_ERROR.into()))?;
    super::try_catch::throw_value(ctx, message);

    ctx.builder.switch_to_block(merge_block);
    ctx.builder.seal_block(merge_block);

    let current = ctx.builder.declare_var(ctx.ptr_type);
    ctx.builder.def_var(current, iter_val);

    ctx.push_scope(HashMap::new());
    let captured = super::binding_uses::loop_captures(&list[2..]);
    let nil = ctx.builder.ins().iconst(ctx.ptr_type, 0);
    let elem = ctx.bind_local(var_name, nil, captured.contains(var_name));

    let header_block = ctx.builder.create_block();
    let body_block = ctx.builder.create_block();
    let end_block = ctx.builder.create_block();
    ctx.builder.ins().jump(header_block, &[]);

    ctx.builder.switch_to_block(header_block);
    let cur_val = ctx.builder.use_var(current);
    let empty = call_unary(ctx, ctx.builtins.funcs.dlisp_is_empty, cur_val)?;
    let done = compile_truthy(ctx, empty)?;
    ctx.builder
        .ins()
        .brif(done, end_block, &[], body_block, &[]);

    ctx.builder.switch_to_block(body_block);
    ctx.builder.seal_block(body_block);
    let car_val = call_unary(ctx, ctx.builtins.funcs.dlisp_car, cur_val)?;
    ctx.assign_local(elem, car_val);
    for expr in &list[2..] {
        ctx.compile_expr(expr)?;
        ensure_open_block(ctx);
    }
    let walked_val = call_unary(ctx, ctx.builtins.funcs.dlisp_cdr, cur_val)?;
    checkpoint(ctx)?;
    ctx.builder.def_var(current, walked_val);
    ctx.builder.ins().jump(header_block, &[]);

    ctx.builder.switch_to_block(end_block);
    ctx.builder.seal_block(end_block);
    ctx.builder.seal_block(header_block);

    ctx.pop_scope();
    ctx.make_nil()
}

/// `(loop [name init ...] body...)`: iteration with `recur` support.
///
/// Bindings become Cranelift variables in a fresh scope; a `recur` re-defines
/// them with freshly evaluated values and jumps back to the body header.
pub fn compile_loop<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    let bindings = match crate::forms::loop_expr::loop_bindings(&list[1..]) {
        Ok(bindings) => bindings,
        Err(message) => return throw_message(ctx, message),
    };
    let mut evaluated = Vec::with_capacity(bindings.len());
    for (name, init) in bindings {
        evaluated.push((name, ctx.compile_expr(init)?));
        ensure_open_block(ctx);
    }
    ctx.push_scope(HashMap::new());
    let mut vars = Vec::with_capacity(evaluated.len());
    let captured = super::binding_uses::loop_captures(&list[2..]);
    for (name, val) in evaluated {
        vars.push(ctx.bind_local(name, val, captured.contains(name)));
    }

    // The body block doubles as the loop header; `recur` jumps straight to it.
    let body_block = ctx.builder.create_block();
    ctx.builder.ins().jump(body_block, &[]);
    ctx.builder.switch_to_block(body_block);
    // The checkpoint belongs to the loop, outside try forms in its body.
    checkpoint(ctx)?;
    ctx.loop_frames.push(LoopFrame {
        vars,
        header_block: body_block,
        try_depth: ctx.try_frames.len(),
    });
    let result = compile_body(ctx, &list[2..]);
    ctx.loop_frames.pop();
    ctx.pop_scope();
    ctx.builder.seal_block(body_block);
    result
}

/// `(recur expr ...)`: rebind the innermost loop's variables and iterate.
///
/// All new values are evaluated into temporaries before any binding is
/// overwritten, so `(recur (- n 1) (* acc n))` sees the old bindings.
pub fn compile_recur<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    let Some(frame) = ctx.loop_frames.last().cloned() else {
        return Err("recur outside loop".to_string());
    };
    let mut values = Vec::with_capacity(list.len() - 1);
    for arg in &list[1..] {
        values.push(ctx.compile_expr(arg)?);
    }
    if values.len() != frame.vars.len() {
        // Operand errors belong to the current try. The arity error is
        // raised by the target loop after recur has left its inner tries.
        let message = crate::forms::loop_expr::recur_arity_error(frame.vars.len(), values.len());
        let inner = ctx.try_frames.split_off(frame.try_depth);
        let result = throw_message(ctx, &message);
        ctx.try_frames.extend(inner);
        return result;
    }
    for (var, val) in frame.vars.into_iter().zip(values) {
        ctx.assign_local(var, val);
    }
    ctx.builder.ins().jump(frame.header_block, &[]);
    // Keep enclosing expressions (including setq) off the back edge.
    ensure_open_block(ctx);
    ctx.make_nil()
}
