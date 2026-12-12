use crate::ast::Value;
use crate::environment::Environment;
use async_recursion::async_recursion;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use crate::jit::{JIT, ScriptIoRegistry};

pub mod apply;
pub(crate) mod explanation;
use explanation::JitExplanation;

use crate::eval_failure::EvalFailure;
use crate::forms::defun::ClosureReturnRegistry;
use crate::forms::registry::{FormRegistry, standard_registry};

/// Default maximum concurrent `eval`/`expand`/backquote nesting before evaluation
/// aborts with a catchable depth error.
///
/// Sized below the measured stack-overflow point of interpreted recursion on
/// the 8 MiB main thread (crashes observed at ~400+ nested interpreted
/// calls) but above anything sane programs need. Embeddings running the
/// interpreter on smaller stacks can lower it via the `DLISP_MAX_EVAL_DEPTH`
/// environment variable or by setting `max_eval_depth` directly.
pub const DEFAULT_MAX_EVAL_DEPTH: usize = 256;

fn effective_max_eval_depth() -> usize {
    std::env::var("DLISP_MAX_EVAL_DEPTH")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_MAX_EVAL_DEPTH)
}

#[derive(Default)]
pub(crate) struct LocalSession {
    script_io: ScriptIoRegistry,
    closure_returns: ClosureReturnRegistry,
    pub(crate) jit_explanation: OnceCell<RefCell<JitExplanation>>,
}

/// Tree-walking evaluator with a special form registry and JIT handle.
///
/// `forms` decides which symbols are special forms; everything else is
/// applied as a function (builtin `NativeFunc` or closure).
pub struct Interpreter {
    pub jit: JIT,
    pub forms: FormRegistry,
    pub last_error: Option<Value>,
    /// Maximum concurrent `eval`/`expand`/backquote nesting. Exceeding it raises a
    /// catchable `EvalFailure::Message` ("Maximum evaluation depth ...")
    /// instead of overflowing the stack; it also terminates self-expanding
    /// macro loops.
    pub max_eval_depth: usize,
    walk_depth: Cell<usize>,
    // Each pending or running local task keeps one reference to the session.
    pub(crate) local_session: Rc<LocalSession>,
}

impl Default for Interpreter {
    fn default() -> Self {
        Self::new()
    }
}

impl Interpreter {
    pub fn new() -> Self {
        Self::with_local_session(Rc::new(LocalSession::default()))
    }

    pub(crate) fn with_local_session(local_session: Rc<LocalSession>) -> Self {
        Self {
            jit: JIT::with_registries(
                local_session.script_io.clone(),
                local_session.closure_returns.clone(),
            ),
            forms: standard_registry(),
            last_error: None,
            max_eval_depth: effective_max_eval_depth(),
            walk_depth: Cell::new(0),
            local_session,
        }
    }

    /// Collect compilation outcomes and interpreter boundary fallbacks for this session.
    pub fn enable_jit_explanation(&mut self) {
        self.local_session
            .jit_explanation
            .get_or_init(Default::default);
    }

    /// Write the collected outcomes in function-name order.
    pub fn write_jit_explanation(&self, output: impl std::io::Write) -> std::io::Result<()> {
        if let Some(explanation) = self.local_session.jit_explanation.get() {
            explanation.borrow().write(&self.jit, output)?;
        }
        Ok(())
    }

    fn has_other_local_tasks(&self) -> bool {
        Rc::strong_count(&self.local_session) > 1
    }

    /// Enters one evaluator/expander nesting level, raising the catchable
    /// depth error when `max_eval_depth` would be exceeded. Returns the
    /// new nesting depth (one above the pre-entry value).
    fn enter_walk(&mut self) -> Result<usize, EvalFailure> {
        let depth = self.walk_depth.get() + 1;
        if depth > self.max_eval_depth {
            return Err(EvalFailure::message(format!(
                "Maximum evaluation depth exceeded (limit {})",
                self.max_eval_depth
            )));
        }
        self.walk_depth.set(depth);
        Ok(depth)
    }

    pub async fn eval(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        let depth = self.enter_walk()?;
        let result = self.eval_inner(val, env).await;
        self.walk_depth.set(depth - 1);
        result
    }

    #[async_recursion(?Send)]
    async fn eval_inner(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        // Expand macros first
        let expanded = self.expand(val, env).await?;

        match expanded {
            Value::Symbol(s) => env
                .borrow()
                .get(&s)
                .ok_or_else(|| EvalFailure::message(format!("Undefined symbol: {}", s))),
            Value::Keyword(_) => Ok(expanded),
            Value::List(list) => {
                if list.is_empty() {
                    return Ok(Value::Nil);
                }

                // Try special forms first
                #[allow(clippy::collapsible_if)]
                if let Value::Symbol(ref s) = list[0] {
                    if s == "defmacro" {
                        let macro_val = crate::macros::construct_macro(&list[1..])?;
                        let name = match &list[1] {
                            Value::Symbol(n) => n.clone(),
                            _ => unreachable!(),
                        };
                        env.borrow_mut().set(name.clone(), macro_val); // Store macro in env
                        return Ok(Value::Symbol(name));
                    }

                    if let Some(result) = self.eval_special_form(s, &list[1..], env).await? {
                        return Ok(result);
                    }
                }

                // Standard function call
                let func_val = self.eval(list[0].clone(), env).await?;
                let mut args = Vec::new();
                for arg in &list[1..] {
                    args.push(self.eval(arg.clone(), env).await?);
                }

                self.apply(func_val, args, env).await
            }
            Value::Vector(vec) => {
                let mut new_vec = Vec::with_capacity(vec.len());
                for item in vec {
                    new_vec.push(self.eval(item, env).await?);
                }
                Ok(Value::Vector(new_vec))
            }
            Value::Map(map) => {
                let mut new_map = std::collections::HashMap::with_capacity(map.len());
                for (k, v) in map {
                    let k_eval = self.eval(k, env).await?;
                    let v_eval = self.eval(v, env).await?;
                    new_map.insert(k_eval, v_eval);
                }
                Ok(Value::Map(new_map))
            }
            _ => Ok(expanded), // Self-evaluating
        }
    }

    pub async fn expand(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        let depth = self.enter_walk()?;
        let result = self.expand_inner(val, env).await;
        self.walk_depth.set(depth - 1);
        result
    }

    #[async_recursion(?Send)]
    async fn expand_inner(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        match val {
            Value::List(ref list) => {
                if list.is_empty() {
                    return Ok(val);
                }

                if let Value::Symbol(ref s) = list[0] {
                    // Check for special forms that need custom expansion handling
                    match s.as_str() {
                        "quote" => return Ok(val),
                        "let" | "let*" => {
                            // (let bindings body...)
                            // bindings: ((var val) ...)
                            // We must NOT expand the bindings list itself as a macro call, but we MUST expand the 'val's inside it.
                            if list.len() < 2 {
                                return Ok(val); // Malformed, just return
                            }

                            let mut new_list = Vec::new();
                            new_list.push(list[0].clone()); // 'let'

                            // Handle bindings
                            match &list[1] {
                                Value::List(bindings) => {
                                    let mut new_bindings = Vec::new();
                                    for b in bindings {
                                        if let Value::List(pair) = b {
                                            if pair.len() == 2 {
                                                // (var val) -> expand val only
                                                let val_expanded =
                                                    self.expand(pair[1].clone(), env).await?;
                                                new_bindings.push(Value::List(vec![
                                                    pair[0].clone(),
                                                    val_expanded,
                                                ]));
                                            } else {
                                                // Malformed binding, just push as is (or expand recursively if it's weird)
                                                new_bindings
                                                    .push(self.expand(b.clone(), env).await?);
                                            }
                                        } else {
                                            new_bindings.push(b.clone());
                                        }
                                    }
                                    new_list.push(Value::List(new_bindings));
                                }
                                _ => new_list.push(list[1].clone()), // Malformed bindings, keep as is
                            }

                            // Expand body
                            for item in list.iter().skip(2) {
                                new_list.push(self.expand(item.clone(), env).await?);
                            }

                            return Ok(Value::List(new_list));
                        }
                        "defun" | "defmacro" => {
                            // (defun name args body...)
                            // Args list should NOT be expanded
                            if list.len() < 3 {
                                return Ok(val);
                            }
                            let mut new_list = Vec::new();
                            new_list.push(list[0].clone()); // defun
                            new_list.push(list[1].clone()); // name
                            new_list.push(list[2].clone()); // args (unexpanded)

                            // Expand body
                            for item in list.iter().skip(3) {
                                new_list.push(self.expand(item.clone(), env).await?);
                            }
                            return Ok(Value::List(new_list));
                        }
                        "lambda" => {
                            // (lambda args body...)
                            if list.len() < 2 {
                                return Ok(val);
                            }
                            let mut new_list = Vec::new();
                            new_list.push(list[0].clone()); // lambda
                            new_list.push(list[1].clone()); // args (unexpanded)

                            // Expand body
                            for item in list.iter().skip(2) {
                                new_list.push(self.expand(item.clone(), env).await?);
                            }
                            return Ok(Value::List(new_list));
                        }
                        "backquote" => {
                            if list.len() < 2 {
                                return Ok(val);
                            }
                            let expanded = self.expand_backquote(list[1].clone(), env, 1).await?;
                            return self.expand(expanded, env).await;
                        }
                        _ => {} // Fall through to macro check or default expansion
                    }

                    // Check environment for macro definition
                    let resolved_opt = env.borrow().get(s);
                    if let Some(Value::Macro {
                        args,
                        rest_param,
                        body,
                    }) = resolved_opt
                    {
                        // It IS a macro!
                        let macro_args_vals = list[1..].to_vec(); // Unevaluated args

                        let expected_len = args.len();
                        let has_rest = rest_param.is_some();

                        if (!has_rest && macro_args_vals.len() != expected_len)
                            || (has_rest && macro_args_vals.len() < expected_len)
                        {
                            return Err(format!(
                                "Macro {} expects {} arguments{}, got {}",
                                s,
                                expected_len,
                                if has_rest { " or more" } else { "" },
                                macro_args_vals.len()
                            )
                            .into());
                        }

                        // Execute macro body
                        // Create macro environment
                        let mut macro_env = Environment::new(Some(env.clone()));
                        for (i, name) in args.iter().enumerate() {
                            macro_env.set(name.clone(), macro_args_vals[i].clone());
                        }

                        if let Some(rest_name) = rest_param {
                            let rest_vals = if macro_args_vals.len() > expected_len {
                                macro_args_vals[expected_len..].to_vec()
                            } else {
                                Vec::new()
                            };
                            let rest_list = if rest_vals.is_empty() {
                                Value::Nil
                            } else {
                                Value::List(rest_vals)
                            };
                            macro_env.set(rest_name.clone(), rest_list);
                        }

                        let mut macro_env_rc = Rc::new(RefCell::new(macro_env));

                        // Eval body
                        let mut result = Value::Nil;
                        for stmt in body {
                            result = self.eval(stmt.clone(), &mut macro_env_rc).await?;
                        }

                        // Recursive expand the RESULT
                        return self.expand(result, env).await;
                    }
                }

                // Recursively expand list elements (default case)
                let mut new_list = Vec::with_capacity(list.len());
                for item in list {
                    new_list.push(self.expand(item.clone(), env).await?);
                }
                Ok(Value::List(new_list))
            }
            Value::Vector(vec) => {
                let mut new_vec = Vec::with_capacity(vec.len());
                for item in vec {
                    new_vec.push(self.expand(item.clone(), env).await?);
                }
                Ok(Value::Vector(new_vec))
            }
            Value::Map(map) => {
                let mut new_map = std::collections::HashMap::with_capacity(map.len());
                for (k, v) in map {
                    let k_expanded = self.expand(k.clone(), env).await?;
                    let v_expanded = self.expand(v.clone(), env).await?;
                    new_map.insert(k_expanded, v_expanded);
                }
                Ok(Value::Map(new_map))
            }
            _ => Ok(val),
        }
    }

    async fn eval_special_form(
        &mut self,
        name: &str,
        args: &[Value],
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Option<Value>, EvalFailure> {
        if let Some(form) = self.forms.get(name) {
            form.call(self, args, env).await
        } else {
            Ok(None)
        }
    }

    pub async fn expand_backquote(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
        depth: usize,
    ) -> Result<Value, EvalFailure> {
        let walk_depth = self.enter_walk()?;
        let result = self.expand_backquote_inner(val, env, depth).await;
        self.walk_depth.set(walk_depth - 1);
        result
    }

    #[async_recursion(?Send)]
    async fn expand_backquote_inner(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
        depth: usize,
    ) -> Result<Value, EvalFailure> {
        match val {
            Value::List(list) => {
                if list.is_empty() {
                    return Ok(Value::List(vec![
                        Value::Symbol("quote".to_string()),
                        Value::Nil,
                    ]));
                }

                let mut is_bq = false;
                let mut is_uq = false;

                if let Value::Symbol(ref s) = list[0] {
                    if s == "unquote" {
                        if depth == 1 {
                            if list.len() < 2 {
                                return Err("unquote expects 1 argument".to_string().into());
                            }
                            return self.expand(list[1].clone(), env).await;
                        }
                        is_uq = true;
                    } else if s == "unquote-splicing" {
                        if depth == 1 {
                            return Err("unquote-splicing invalid at top-level of backquote"
                                .to_string()
                                .into());
                        }
                        is_uq = true;
                    } else if s == "backquote" {
                        is_bq = true;
                    }
                }

                let mut append_args = Vec::new();
                let mut current_list = Vec::new();

                for (i, item) in list.iter().enumerate() {
                    let mut child_depth = depth;
                    if i > 0 {
                        if is_bq {
                            child_depth += 1;
                        } else if is_uq {
                            child_depth -= 1;
                        }
                    }

                    if depth == 1
                        && let Value::List(inner) = item
                        && !inner.is_empty()
                        && matches!(&inner[0], Value::Symbol(s) if s == "unquote-splicing")
                    {
                        if !current_list.is_empty() {
                            let mut list_call = vec![Value::Symbol("list".to_string())];
                            list_call.append(&mut current_list);
                            append_args.push(Value::List(list_call));
                        }
                        if inner.len() < 2 {
                            return Err("unquote-splicing expects 1 argument".to_string().into());
                        }
                        append_args.push(self.expand(inner[1].clone(), env).await?);
                        continue;
                    }

                    let expanded_item = self
                        .expand_backquote(item.clone(), env, child_depth)
                        .await?;
                    current_list.push(expanded_item);
                }

                if !current_list.is_empty() {
                    let mut list_call = vec![Value::Symbol("list".to_string())];
                    list_call.extend(current_list);
                    append_args.push(Value::List(list_call));
                }

                if append_args.is_empty() {
                    Ok(Value::List(vec![
                        Value::Symbol("quote".to_string()),
                        Value::Nil,
                    ]))
                } else if append_args.len() == 1 {
                    Ok(append_args[0].clone())
                } else {
                    let mut res = vec![Value::Symbol("append".to_string())];
                    res.extend(append_args);
                    Ok(Value::List(res))
                }
            }
            Value::Vector(vec) => {
                let list_val = Value::List(vec);
                let list_expansion = self.expand_backquote(list_val, env, depth).await?;
                Ok(Value::List(vec![
                    Value::Symbol("apply".to_string()),
                    Value::Symbol("vector".to_string()),
                    list_expansion,
                ]))
            }
            Value::Symbol(_) | Value::Map(_) => {
                Ok(Value::List(vec![Value::Symbol("quote".to_string()), val]))
            }
            _ => Ok(val),
        }
    }

    pub async fn apply(
        &mut self,
        func: Value,
        args: Vec<Value>,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        crate::interpreter::apply::apply(self, func, args, env).await
    }
}

/// Fresh global environment with all builtins from `builtins::install`.
pub fn default_env() -> Rc<RefCell<Environment>> {
    let mut env = Environment::new(None);
    crate::builtins::install(&mut env);
    Rc::new(RefCell::new(env))
}

/// Fresh interpreter with the standard special form registry.
pub fn default_interpreter() -> Interpreter {
    Interpreter::new()
}
