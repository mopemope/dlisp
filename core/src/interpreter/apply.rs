use crate::ast::Value;
use crate::builtins::io;
use crate::builtins::jobs;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::interpreter::Interpreter;
use crate::interpreter::explanation::Fallback;
use crate::jit_runner::{JitCall, decode_global, invoke_with_adapters};
use crate::parser::SourceSpan;
use std::cell::RefCell;
use std::rc::Rc;

pub async fn apply(
    interpreter: &mut Interpreter,
    func: Value,
    args: Vec<Value>,
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Value, EvalFailure> {
    let frame = interpreter.frame();
    apply_with_source(frame.interpreter, func, args, env, None).await
}

pub(super) fn finish_call(
    interpreter: &mut Interpreter,
    call: JitCall,
    env: &RefCell<Environment>,
) -> Result<Value, EvalFailure> {
    match call {
        JitCall::Returned(value) => Ok(value),
        JitCall::Threw => {
            let value = dlisp_runtime::errors::dlisp_take_thrown();
            interpreter.last_error = unsafe { decode_global(value, &env.borrow()) };
            Err(EvalFailure::Message("DLISP_THROW".to_string()))
        }
        JitCall::NotExecuted => Err("compiled closure received an unsupported argument"
            .to_string()
            .into()),
        JitCall::UnsupportedReturn => Err("JIT returned an unsupported value".to_string().into()),
    }
}

async fn try_relinked(
    interpreter: &mut Interpreter,
    function: &Value,
    args: &[Value],
    env: &RefCell<Environment>,
) -> Result<JitCall, EvalFailure> {
    if interpreter.has_other_local_tasks() || dlisp_runtime::http_cancel::in_job() {
        return Ok(JitCall::NotExecuted);
    }
    // Bound specialization work, including cyclic or recursive definitions.
    let Some((f, inputs)) = interpreter.relink_call(function, args) else {
        return Ok(JitCall::NotExecuted);
    };
    Ok(crate::jit_runner::invoke_closure(None, &f, inputs, env, false, false).await?)
}

// Keep closure recovery out of the recursive evaluator's stack frame.
async fn apply_compiled(
    interpreter: &mut Interpreter,
    f: crate::ast::CompiledClosure,
    args: Vec<Value>,
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Value, EvalFailure> {
    // Never persist a temporary function adapter in a cell. Reuse the
    // evaluator's shared-capture storage for values without a runtime form.
    if let Some(slot) = f.shared_cell(&interpreter.local_session.cells) {
        return match args.as_slice() {
            [] => slot
                .read(&env.borrow())
                .ok_or_else(|| "unsupported local cell value".to_owned().into()),
            [value] => {
                slot.write(value);
                interpreter.local_session.cycles.borrow_mut().shared(&slot);
                Ok(value.clone())
            }
            _ => Err("local cell expects zero or one argument".to_owned().into()),
        };
    }
    let concurrent = interpreter.has_other_local_tasks() || dlisp_runtime::http_cancel::in_job();
    if let Some(guard) = &f.1 {
        if !concurrent && guard.valid(&f, &interpreter.jit, false) {
            let call = crate::jit_runner::invoke_closure(
                (!interpreter.jit.guarded_atom(guard.owner)).then_some(&mut *interpreter),
                &f,
                args.clone(),
                env,
                false,
                false,
            )
            .await?;
            if !matches!(call, JitCall::NotExecuted) {
                return finish_call(interpreter, call, env);
            }
        }
        let original = guard.recover(&f)?;
        let call = try_relinked(interpreter, &original, &args, env).await?;
        if !matches!(call, JitCall::NotExecuted) {
            return finish_call(interpreter, call, env);
        }
        return Box::pin(apply(interpreter, original, args, env)).await;
    }
    let mut args = args;
    if let [_, method @ Value::UserFunc { .. }] = args.as_mut_slice()
        && env.borrow().is_method_installer(&f)
        && let Some(compiled) = interpreter.method_callback(method)
    {
        *method = Value::Compiled(compiled);
    }
    let library = env.borrow().library_lambda(&f);
    let saved = library.as_ref().map(|_| args.clone());
    let call =
        crate::jit_runner::invoke_closure(Some(interpreter), &f, args, env, concurrent, false)
            .await?;
    if let (JitCall::NotExecuted, Some(guard), Some(args)) = (&call, library, saved) {
        return Box::pin(apply(interpreter, guard.recover(&f)?, args, env)).await;
    }
    finish_call(interpreter, call, env)
}

pub(super) async fn apply_with_source(
    interpreter: &mut Interpreter,
    func: Value,
    args: Vec<Value>,
    env: &mut Rc<RefCell<Environment>>,
    source: Option<Rc<[SourceSpan]>>,
) -> Result<Value, EvalFailure> {
    match func {
        Value::LocalCell(cell) => match args.as_slice() {
            [] => Ok(cell.read()),
            [value] => {
                cell.write(value.clone());
                interpreter.local_session.cycles.borrow_mut().cell(&cell.0);
                Ok(value.clone())
            }
            _ => Err("local cell expects zero or one argument".to_owned().into()),
        },
        Value::Compiled(f) => apply_compiled(interpreter, f, args, env).await,
        // NativeFunc receives only the arguments. Dispatch callbacks here,
        // by the resolved value, so aliases, shadowing and apply all work.
        Value::NativeFunc(_)
            if args.len() >= 6 && func == Value::NativeFunc(io::convert_records) =>
        {
            convert_records(interpreter, args, env).await
        }
        Value::NativeFunc(_)
            if func == Value::NativeFunc(jobs::task)
                || func == Value::NativeFunc(jobs::task_timeout) =>
        {
            jobs::start(
                interpreter,
                env,
                args,
                func == Value::NativeFunc(jobs::task_timeout),
            )
        }
        Value::NativeFunc(_) if func == Value::NativeFunc(jobs::pmap) => {
            Box::pin(jobs::parallel_map(interpreter, env, &args)).await
        }
        Value::NativeFunc(_) if func == Value::NativeFunc(jobs::await_job) => {
            jobs::await_result(interpreter, &args).await
        }
        Value::NativeFunc(f) if func == Value::NativeFunc(crate::builtins::concurrency::deref) => {
            let value = f(&args).await.map_err(EvalFailure::from)?;
            if let Value::Compiled(closure) = &value {
                // Use the same scope-aware conversion as a compiled reader
                // so a function can still be used as its original Map key.
                // SAFETY: value roots this runtime closure during decoding.
                if let Some(original) = unsafe { decode_global(closure.0.ptr(), &env.borrow()) } {
                    return Ok(original);
                }
            }
            Ok(value)
        }
        Value::NativeFunc(f) => f(&args).await.map_err(EvalFailure::from),
        Value::UserFunc {
            args: param_names,
            rest_param,
            body,
            jit_code,
            env: captured_env,
        } => {
            // Validate argument count
            if let Some(ref _rest) = rest_param {
                // With &rest: at least param_names.len() args required
                if args.len() < param_names.len() {
                    return Err(format!(
                        "Function expects at least {} arguments, got {}",
                        param_names.len(),
                        args.len()
                    )
                    .into());
                }
            } else {
                // Without &rest: exact count required
                if args.len() != param_names.len() {
                    return Err(format!(
                        "Function expects {} arguments, got {}",
                        param_names.len(),
                        args.len()
                    )
                    .into());
                }
            }

            // Use the evaluator for blocking I/O and channel receives when local peers need
            // the same thread. Choose before executing any of the body.
            if let Some(code_ptr) = jit_code {
                let registry = interpreter.jit.stores_in_registry(code_ptr);
                let fallback = if dlisp_runtime::http_cancel::in_job() {
                    // A local job must yield even in a CPU loop so its parent can cancel it.
                    Some(Fallback::LocalTasks)
                } else if interpreter.has_other_local_tasks()
                    && let Some(reason) = interpreter.jit.local_task_fallback(code_ptr, &args)
                {
                    Some(reason)
                } else if interpreter.jit.returns_closure(code_ptr)
                    && !interpreter.jit.bridges_closures(code_ptr, &args)
                {
                    Some(Fallback::ClosureReturn)
                } else if let Some(reason) = {
                    let bindings = captured_env.as_ref().unwrap_or(env).borrow();
                    interpreter
                        .jit
                        .check_bindings(code_ptr, &bindings, false, &args)
                } {
                    let scope = captured_env.as_ref().unwrap_or(env);
                    let original = scope.borrow().live.original(code_ptr);
                    if !registry
                        && matches!(
                            reason,
                            Fallback::ChangedBindings
                                | Fallback::ChangedFunctions
                                | Fallback::ChangedGlobals
                        )
                        && let Some(original) = original
                    {
                        let call = try_relinked(interpreter, &original, &args, scope).await?;
                        if !matches!(call, JitCall::NotExecuted) {
                            return finish_call(interpreter, call, env);
                        }
                    }
                    Some(reason)
                } else {
                    let scope = captured_env.as_ref().unwrap_or(env);
                    let adapt = registry
                        || (scope.borrow().has_loaded_module("clojure")
                            && !interpreter.jit.guarded_atom(code_ptr))
                        || (scope.borrow().has_loaded_module("core")
                            && interpreter.jit.accepts_core_callbacks(code_ptr))
                        || interpreter.jit.accepts_temporary_callbacks(code_ptr)
                        || interpreter.jit.live(code_ptr);
                    // Beyond the fixed Rust ABI use the generated list adapter.
                    // It packs &rest and propagates throws like any compiled call.
                    let call = if param_names.len() + usize::from(rest_param.is_some())
                        > crate::jit_runner::DIRECT_SLOTS
                    {
                        match interpreter.jit.wide_adapter(code_ptr) {
                            Some(f) => {
                                crate::jit_runner::invoke_closure(
                                    adapt.then_some(interpreter),
                                    &f,
                                    args.clone(),
                                    scope,
                                    false,
                                    registry,
                                )
                                .await?
                            }
                            None => JitCall::NotExecuted,
                        }
                    } else {
                        unsafe {
                            invoke_with_adapters(
                                code_ptr as *const u8,
                                param_names.len(),
                                rest_param.is_some(),
                                &args,
                                adapt.then_some(interpreter),
                                Some(scope),
                            )
                        }
                    };
                    match call {
                        JitCall::NotExecuted if registry => {
                            return Err("module method registration requires a JIT-compatible callback and arguments".to_string().into());
                        }
                        JitCall::NotExecuted => {
                            let original = scope.borrow().live.original(code_ptr);
                            if let Some(original) = original {
                                let call =
                                    try_relinked(interpreter, &original, &args, scope).await?;
                                if !matches!(call, JitCall::NotExecuted) {
                                    return finish_call(interpreter, call, scope);
                                }
                            }
                            Some(Fallback::UnsupportedCall)
                        }
                        executed => return finish_call(interpreter, executed, scope),
                    }
                };
                if let (Some(explanation), Some(reason)) =
                    (interpreter.local_session.jit_explanation.get(), fallback)
                {
                    explanation.fallback(code_ptr, reason);
                }
            }

            // Lexical scoping: use captured_env if available, otherwise use current env (dynamic/fallback)
            let parent_env = if let Some(c_env) = captured_env {
                c_env
            } else {
                env.clone()
            };

            // Module expansion constructs its helper functions directly
            // from unexpanded source. Ordinary function bodies are ready.
            let expanded = !parent_env
                .borrow()
                .with_imports(|imports| imports.module_expansion);
            let mut func_env = Environment::new(Some(parent_env));

            // Bind named parameters
            for (name, val) in param_names.iter().zip(args.iter()) {
                func_env.set(name.clone(), val.clone());
            }

            // Bind &rest parameter (remaining args as a list)
            if let Some(rest_name) = rest_param {
                let rest_args = if args.len() > param_names.len() {
                    Value::List(args[param_names.len()..].to_vec().into())
                } else {
                    Value::Nil
                };
                func_env.set(rest_name, rest_args);
            }

            let mut func_env_rc = Rc::new(RefCell::new(func_env));
            let mut result = Value::Nil;
            for (index, expr) in body.into_iter().enumerate() {
                // A function's own quotes produce data, even when the caller
                // is a macro. Forwarded syntax arguments remain unchanged.
                result = interpreter
                    .eval_in_context(expr, &mut func_env_rc, false, expanded)
                    .await
                    .map_err(|err| {
                        if let Some(span) = source.as_ref().and_then(|body| body.get(index)) {
                            err.at(span.clone())
                        } else {
                            err
                        }
                    })?;
            }
            Ok(result)
        }
        _ => Err("Value is not a function".to_string().into()),
    }
}

async fn convert_records(
    interpreter: &mut Interpreter,
    args: Vec<Value>,
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Value, EvalFailure> {
    use dlisp_runtime::records::ConversionStep;
    let conversion = io::conversion(&args)?;
    if !conversion.has_callbacks() {
        return Ok(Value::Integer(
            io::blocking(move || conversion.run()).await?,
        ));
    }
    let mut step = io::blocking(move || conversion.start()).await?;
    let mut ticks = dlisp_runtime::http_cancel::NativeLoop::default();
    loop {
        match step {
            ConversionStep::Done(file, count) => {
                io::blocking(move || file.commit()).await?;
                return Ok(Value::Integer(count));
            }
            ConversionStep::Row(pending, value) => {
                let row = crate::builtins::json::from_json(value, &mut ticks)?;
                let callback = args[pending.callback_index()].clone();
                let result = Box::pin(interpreter.apply(callback, vec![row], env)).await?;
                let value = if pending.is_filter() {
                    result.is_truthy().into()
                } else {
                    crate::builtins::json::to_json(&result, 0, &mut ticks)
                        .map_err(|e| pending.result_error(e))?
                };
                step = io::blocking(move || pending.advance(value)).await?;
            }
        }
    }
}
