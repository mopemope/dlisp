use crate::ast::Value;
use crate::codegen::context::FunctionTranslationContext;
use cranelift::prelude::{Value as IrValue, *};
use cranelift_module::Module;

pub fn compile_spawn<M: Module>(
    ctx: &mut FunctionTranslationContext<M>,
    list: &[Value],
) -> Result<IrValue, String> {
    if list.len() < 2 {
        let message = ctx.compile_expr(&Value::String(
            "spawn requires a function or function call".into(),
        ))?;
        super::try_catch::throw_value(ctx, message);
        super::control::ensure_open_block(ctx);
        return ctx.make_nil();
    }

    let closure_ptr = if list.len() == 2 {
        let closure = ctx.compile_expr(&list[1])?;
        super::control::ensure_open_block(ctx);
        closure
    } else {
        // Like the evaluator, evaluate the arguments in the caller. The
        // worker must receive this iteration's values even if a captured
        // binding has since been reassigned by the next iteration.
        let mut values = Vec::new();
        let mut thunk_body = Vec::with_capacity(list.len() - 1);
        for (index, expr) in list[1..].iter().enumerate() {
            if index == 0
                && let Value::Symbol(name) = expr
                && !ctx.is_variable_bound(name)
                // The callee is a value. Moving a special form's name
                // into call position would invoke syntax in the worker.
                && !crate::forms::defun::is_codegen_special_form(name)
                // Capture first-class builtins like local callees so arity
                // checks happen in the worker, not while compiling the thunk.
                && dlisp_runtime::builtin_values::id(name).is_none()
            {
                thunk_body.push(expr.clone());
                continue;
            }
            let value = ctx.compile_expr(expr)?;
            super::control::ensure_open_block(ctx);
            let name = format!("dlisp.spawn.{index}");
            values.push((name.clone(), value));
            thunk_body.push(Value::Symbol(name));
        }

        ctx.push_scope(Default::default());
        for (name, value) in values {
            ctx.bind_local(&name, value, false);
        }
        let thunk = Value::list(vec![
            Value::Symbol("lambda".to_string()),
            Value::list(vec![]),
            Value::List(thunk_body.into()),
        ]);

        let result = ctx.compile_expr(&thunk);
        ctx.pop_scope();
        result?
    };

    // Call dlisp_spawn(closure_value_ptr)
    let local_spawn = ctx
        .module
        .declare_func_in_func(ctx.builtins.funcs.dlisp_spawn, ctx.builder.func);

    ctx.builder.ins().call(local_spawn, &[closure_ptr]);

    ctx.make_nil()
}
