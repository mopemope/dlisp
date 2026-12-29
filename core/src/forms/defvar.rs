use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::interpreter::Interpreter;
use futures::future::LocalBoxFuture;
use std::cell::RefCell;
use std::rc::Rc;

pub fn defvar<'a>(
    interpreter: &'a mut Interpreter,
    args: &'a [Value],
    env: &'a mut Rc<RefCell<Environment>>,
) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
    Box::pin(async move {
        if args.is_empty() || args.len() > 3 {
            return Err(EvalFailure::message(
                "defvar requires 1 to 3 arguments (symbol, [init-value, [doc-string]])",
            ));
        }

        let symbol_name = match &args[0] {
            Value::Symbol(s) => s.clone(),
            _ => return Err("defvar first argument must be a symbol".to_string().into()),
        };

        // Defvar normally defines globally (or at top level).
        // We need to find the root environment to define the variable if strictly following "defvar" semantics
        // for "global definition".
        // However, we must first check if it is bound *anywhere* visible (lexical check).
        let is_bound = env.borrow().get(&symbol_name).is_some();

        if !is_bound && args.len() >= 2 {
            let init_val = interpreter.eval(args[1].clone(), env).await?;

            // Find root
            let mut root;
            let mut current = env.clone();
            loop {
                let parent_opt = current.borrow().parent.clone();
                match parent_opt {
                    Some(p) => {
                        current = p;
                    }
                    None => {
                        root = current;
                        break;
                    }
                }
            }
            let standalone = Rc::ptr_eq(env, &root) && !interpreter.jit.is_loading_library();
            let waiting = standalone
                && root.borrow().pending_jit.iter().any(|name| {
                    let borrowed = root.borrow();
                    let Some(Value::UserFunc {
                        body,
                        args,
                        rest_param,
                        ..
                    }) = borrowed.values.get(name)
                    else {
                        return false;
                    };
                    rest_param.as_ref() != Some(&symbol_name)
                        && crate::codegen::forms::binding_uses::free_variables(body, args)
                            .contains(&symbol_name)
                });
            if (waiting
                || root.borrow().has_loaded_module("clojure")
                || (interpreter.jit.is_loading_library()
                    && symbol_name == super::require::DISTINCT_OPS))
                && root.borrow().compilation_sources.is_none()
                && let Some(value) = interpreter.global_value(&init_val)
            {
                interpreter
                    .jit
                    .publish(&symbol_name, value, &mut root.borrow_mut())?;
            }
            root.borrow_mut().set(symbol_name.clone(), init_val);
            if standalone && !root.borrow().published(&symbol_name) {
                root.borrow_mut().jit_variables.insert(symbol_name.clone());
            }
            if root.borrow().published(&symbol_name) {
                super::defun::retry_pending_jit_functions(
                    &mut interpreter.jit,
                    interpreter
                        .local_session
                        .jit_explanation
                        .get()
                        .map(|e| (e, &interpreter.forms)),
                    &mut root,
                );
            }
        }

        Ok(Some(Value::Symbol(symbol_name)))
    })
}
