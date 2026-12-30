use crate::ast::Value;
use crate::environment::Environment;
use async_recursion::async_recursion;
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use crate::jit::{JIT, ScriptIoRegistry};

pub mod apply;
pub(crate) mod explanation;
use explanation::JitExplanation;

use crate::eval_failure::EvalFailure;
use crate::forms::defun::ClosureReturnRegistry;
use crate::forms::registry::{FormRegistry, standard_registry};
use crate::parser::LocatedForm;

/// Default maximum concurrent `eval`/`expand`/backquote nesting before evaluation
/// aborts with a catchable depth error.
///
/// File loads and interpreted calls use different amounts of native stack.
/// Where supported, also check stack space before descending further.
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
    // A task may finish while another evaluator still owns its callbacks.
    pub(crate) cycles: RefCell<crate::jit::Candidates>,
    pub(crate) cells: crate::jit::LiveBindings,
    script_io: ScriptIoRegistry,
    closure_returns: ClosureReturnRegistry,
    pub(crate) jit_explanation: OnceCell<JitExplanation>,
}

/// Tree-walking evaluator with a special form registry and JIT handle.
///
/// `forms` decides which symbols are special forms; everything else is
/// applied as a function (builtin `NativeFunc` or closure).
pub struct Interpreter {
    pub jit: JIT,
    pub(crate) script_batch: Option<Vec<crate::ast::FuncDef>>,
    pub(crate) relinks:
        std::collections::HashMap<(crate::jit::LinkMode, Value), crate::jit::Factory>,
    pub(crate) factories: std::collections::HashMap<Value, (String, usize)>,
    pub forms: FormRegistry,
    pub last_error: Option<Value>,
    /// Maximum concurrent `eval`/`expand`/backquote nesting. Exceeding it raises a
    /// catchable `EvalFailure::Message` ("Maximum evaluation depth ...")
    /// instead of overflowing the stack; it also terminates self-expanding
    /// macro loops.
    pub max_eval_depth: usize,
    walk_depth: usize,
    pub(crate) building_syntax: bool,
    // A function body and its subexpressions were expanded at definition.
    expanded_body: bool,
    // Each pending or running local task keeps one reference to the session.
    pub(crate) local_session: Rc<LocalSession>,
}

// A caller can drop any pending evaluator future. Restore the enclosing
// context after the child future (and its local environments) has dropped.
struct Frame<'a> {
    interpreter: &'a mut Interpreter,
    depth: usize,
    syntax: bool,
    expanded_body: bool,
    library: bool,
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        self.interpreter.walk_depth = self.depth;
        self.interpreter.building_syntax = self.syntax;
        self.interpreter.expanded_body = self.expanded_body;
        self.interpreter.jit.loading_library(self.library);
        if !std::thread::panicking() {
            self.interpreter
                .local_session
                .cycles
                .borrow_mut()
                .checkpoint(self.depth == 0);
        }
    }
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
            script_batch: None,
            relinks: Default::default(),
            factories: Default::default(),
            forms: standard_registry(),
            last_error: None,
            max_eval_depth: effective_max_eval_depth(),
            walk_depth: 0,
            building_syntax: false,
            expanded_body: false,
            local_session,
        }
    }

    /// Collect JIT diagnostics for a CLI script and report them at process exit.
    /// The returned function also reports them once if the script returns normally.
    #[doc(hidden)]
    pub fn explain_script_jit(&mut self) -> fn() {
        self.local_session
            .jit_explanation
            .get_or_init(Default::default)
            .register_exit_report();
        dlisp_runtime::sys::run_script_exit_hook
    }

    fn has_other_local_tasks(&self) -> bool {
        Rc::strong_count(&self.local_session) > 1
    }

    fn frame(&mut self) -> Frame<'_> {
        Frame {
            depth: self.walk_depth,
            syntax: self.building_syntax,
            expanded_body: self.expanded_body,
            library: self.jit.is_loading_library(),
            interpreter: self,
        }
    }

    fn enter_walk(&mut self) -> Result<Frame<'_>, EvalFailure> {
        if self.walk_depth >= self.max_eval_depth {
            return Err(EvalFailure::message(format!(
                "Maximum evaluation depth exceeded (limit {})",
                self.max_eval_depth
            )));
        }
        // Leave room to construct and propagate an error, drop suspended
        // futures and release local bindings. Do not switch stacks: the
        // runtime collector must see the original thread stack.
        if dlisp_runtime::errors::low_stack_space() {
            return Err(EvalFailure::message(
                "Maximum evaluation depth exceeded (low stack space)",
            ));
        }
        let frame = self.frame();
        frame.interpreter.walk_depth += 1;
        Ok(frame)
    }

    /// The implicit entry point has no call expression in the script.
    pub async fn run_main(
        &mut self,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<(), EvalFailure> {
        let main = env.borrow().get("main");
        if let Some(func @ (Value::UserFunc { .. } | Value::Compiled(_))) = main {
            let source = env.borrow().function_source("main");
            let frame = self.frame();
            apply::apply_with_source(frame.interpreter, func, vec![], env, source).await?;
        }
        Ok(())
    }

    pub async fn eval_located(
        &mut self,
        form: LocatedForm,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        let result = self
            .eval_fresh(form.value, env)
            .await
            .map_err(|err| err.at(form.span))?;
        if !form.body.is_empty()
            && let Value::Symbol(name) = &result
        {
            env.borrow_mut()
                .function_sources
                .insert(name.clone(), form.body.into());
        }
        Ok(result)
    }

    pub(crate) async fn eval_library(
        &mut self,
        name: &str,
        forms: Vec<LocatedForm>,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        let frame = self.frame();
        frame
            .interpreter
            .jit
            .loading_library(matches!(name, "core" | "clojure"));
        frame.interpreter.eval_module(forms, env).await
    }

    /// Evaluate a complete script. Only adjacent, independent definitions
    /// may share finalization. REPL inputs still use eval_located directly.
    pub async fn eval_script(
        &mut self,
        forms: Vec<LocatedForm>,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        let mut result = Value::Nil;
        for form in forms {
            if self.forms.standard_defun && self.jit.can_batch_leaf(&form.value, &env.borrow()) {
                self.script_batch.get_or_insert_with(Vec::new);
            } else {
                self.finish_script_batch(env);
            }
            // Keep regular expansion, validation, source spans and errors.
            match self.eval_located(form, env).await {
                Ok(value) => result = value,
                Err(error) => {
                    self.finish_script_batch(env);
                    return Err(error);
                }
            }
        }
        self.finish_script_batch(env);
        Ok(result)
    }

    fn finish_script_batch(&mut self, env: &mut Rc<RefCell<Environment>>) {
        if let Some(defs) = self.script_batch.take()
            && !defs.is_empty()
        {
            crate::forms::defun::compile_group(
                &mut self.jit,
                self.local_session
                    .jit_explanation
                    .get()
                    .map(|e| (e, &self.forms)),
                env,
                defs,
                false,
            );
        }
    }

    pub(crate) async fn eval_module(
        &mut self,
        forms: Vec<LocatedForm>,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        let mut result = Value::Nil;
        for form in forms {
            result = self.eval_located(form, env).await?;
        }
        Ok(result)
    }

    /// Macro bodies and explicit eval can pass quoted forms on as executable syntax.
    pub(crate) async fn eval_syntax(
        &mut self,
        expr: Value,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        self.eval_in_context(expr, env, true, self.expanded_body)
            .await
    }

    // New input from eval, load and require starts its own expansion pass.
    pub(crate) async fn eval_fresh(
        &mut self,
        expr: Value,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        self.eval_in_context(expr, env, self.building_syntax, false)
            .await
    }

    pub(super) async fn eval_in_context(
        &mut self,
        expr: Value,
        env: &mut Rc<RefCell<Environment>>,
        building_syntax: bool,
        expanded_body: bool,
    ) -> Result<Value, EvalFailure> {
        let frame = self.enter_walk()?;
        frame.interpreter.building_syntax = building_syntax;
        frame.interpreter.expanded_body = expanded_body;
        let work = frame.interpreter.eval_inner(expr, env);
        if frame.depth == 0 {
            dlisp_runtime::http_cancel::task_scope(work).await
        } else {
            work.await
        }
    }

    pub async fn eval(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        self.eval_in_context(val, env, self.building_syntax, self.expanded_body)
            .await
    }

    #[async_recursion(?Send)]
    async fn eval_inner(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        // Only a literal entry form may introduce a module boundary. Nested
        // and macro-generated declarations are rejected during expansion.
        if self.walk_depth == 1
            && env.borrow().parent.is_none()
            && let Some(args) = crate::forms::modules::import_args(&val)
        {
            return Ok(self
                .eval_special_form("import", args, env)
                .await?
                .unwrap_or(Value::Nil));
        }
        let expanded = if self.expanded_body {
            val
        } else {
            self.expand(val, env).await?
        };

        // Keep a lexical scope with its callbacks. A stateful reducer
        // must share the caller's actual cells, not copies of captured values.
        if !self.building_syntax
            && !self.has_other_local_tasks()
            && !dlisp_runtime::http_cancel::in_job()
            && matches!(&expanded, Value::List(xs) if matches!(xs.first(), Some(Value::Symbol(s)) if matches!(s.as_str(), "let" | "let*")))
            && env.borrow().parent.is_none()
            && env.borrow().has_loaded_module("clojure")
            && let Some(call) = self.expression(&expanded, &env.borrow())
        {
            return apply::finish_call(self, call, env);
        }

        match expanded {
            Value::Symbol(s) => env
                .borrow()
                .get(&s)
                .ok_or_else(|| EvalFailure::message(format!("Undefined symbol: {}", s))),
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
                        env.borrow().check_definition(&name)?;
                        let mut cycles = self.local_session.cycles.borrow_mut();
                        cycles.scope(env);
                        env.borrow_mut()
                            .set_definition(&name, macro_val, Some(&mut cycles));
                        return Ok(Value::Symbol(name));
                    }

                    if let Some(result) = self.eval_special_form(s, &list[1..], env).await? {
                        return Ok(result);
                    }
                }

                // Standard function call
                let func_val = self.eval(list[0].clone(), env).await?;
                // Snapshot the binding before evaluating arguments: an argument
                // may replace the name while we still call the original function.
                let source = match (&list[0], &func_val) {
                    (Value::Symbol(name), Value::UserFunc { .. }) => {
                        env.borrow().function_source(name)
                    }
                    _ => None,
                };
                let mut args = Vec::new();
                for arg in &list[1..] {
                    args.push(self.eval(arg.clone(), env).await?);
                }

                apply::apply_with_source(self, func_val, args, env, source).await
            }
            Value::Vector(_) | Value::MapLiteral(_) | Value::Map(_) => {
                self.eval_collection(expanded, env).await
            }
            _ => Ok(expanded), // Self-evaluating
        }
    }

    // Keep collection builders and their nested evaluation futures out of
    // the recursive call path when evaluating operators and special forms.
    async fn eval_collection(
        &mut self,
        expanded: Value,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        match expanded {
            Value::Vector(vec) => {
                let mut new_vec = Vec::with_capacity(vec.len());
                for item in vec {
                    new_vec.push(self.eval(item, env).await?);
                }
                Ok(Value::Vector(new_vec.into()))
            }
            Value::MapLiteral(pairs) => {
                let mut map = std::collections::HashMap::with_capacity(pairs.len());
                for (k, v) in pairs {
                    let key = self.eval(k, env).await?;
                    let value = self.eval(v, env).await?;
                    map.insert(key.into_data(), value);
                }
                Ok(Value::Map(map.into()))
            }
            Value::Map(map) => {
                let mut new_map = std::collections::HashMap::with_capacity(map.len());
                for (k, v) in map {
                    let k_eval = self.eval(k, env).await?;
                    let v_eval = self.eval(v, env).await?;
                    new_map.insert(k_eval.into_data(), v_eval);
                }
                Ok(Value::Map(new_map.into()))
            }
            _ => unreachable!("expected a vector or map"),
        }
    }

    pub async fn expand(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
    ) -> Result<Value, EvalFailure> {
        self.expand_nested(val, env, &[]).await
    }

    async fn expand_nested(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
        locals: &[String],
    ) -> Result<Value, EvalFailure> {
        self.expand_at(val, env, locals, false).await
    }

    async fn expand_at(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
        locals: &[String],
        try_tail: bool,
    ) -> Result<Value, EvalFailure> {
        let frame = self.enter_walk()?;
        frame
            .interpreter
            .expand_inner(val, env, locals, try_tail)
            .await
    }

    #[async_recursion(?Send)]
    async fn expand_inner(
        &mut self,
        mut val: Value,
        env: &mut Rc<RefCell<Environment>>,
        locals: &[String],
        try_tail: bool,
    ) -> Result<Value, EvalFailure> {
        match val {
            Value::List(ref mut list) => {
                if list.is_empty() {
                    return Ok(val);
                }

                let mut is_try = false;
                if let Value::Symbol(ref s) = list[0] {
                    let module_expansion = {
                        let scope = env.borrow();
                        scope.with_imports(|imports| {
                            imports
                                .validate(s, &list[1..])
                                .map(|()| imports.module_expansion)
                        })?
                    };
                    // Check for special forms that need custom expansion handling
                    match s.as_str() {
                        "import" | "export" => {
                            return Err(
                                format!("{s} requires a literal top-level declaration").into()
                            );
                        }
                        "quote" => return Ok(val),
                        "let" | "let*" => {
                            let sequential = s == "let*";
                            let mut inner = locals.to_vec();
                            // Only expand initializers and the body, never binding names.
                            if let Some(Value::List(bindings)) = list.get_mut(1) {
                                for binding in bindings {
                                    let visible = if sequential { &inner[..] } else { locals };
                                    let expr = match binding {
                                        Value::List(pair) if pair.len() == 2 => {
                                            pair.get_mut(1).unwrap()
                                        }
                                        Value::List(_) => &mut *binding,
                                        _ => continue,
                                    };
                                    let value = std::mem::replace(expr, Value::Nil);
                                    *expr = self.expand_nested(value, env, visible).await?;
                                    // A macro can supply the entire binding.
                                    if let Value::List(pair) = binding
                                        && let [pattern, _] = pair.as_slice()
                                    {
                                        crate::forms::defun::collect_pattern_names(
                                            pattern, &mut inner,
                                        );
                                    }
                                }
                            }
                            for expr in list.iter_mut().skip(2) {
                                let value = std::mem::replace(expr, Value::Nil);
                                *expr = self.expand_nested(value, env, &inner).await?;
                            }
                            return Ok(val);
                        }
                        "defun" | "defmacro" | "lambda" => {
                            let header = if s == "lambda" { 2 } else { 3 };
                            let mut inner = locals.to_vec();
                            // A recursive call refers to this definition, even
                            // when a previous macro has the same name.
                            if s == "defun"
                                && let Some(Value::Symbol(name)) = list.get(1)
                            {
                                inner.push(name.clone());
                            }
                            if let Some(params) = list.get(header - 1) {
                                crate::forms::defun::collect_pattern_names(params, &mut inner);
                            }
                            for expr in list.iter_mut().skip(header) {
                                let value = std::mem::replace(expr, Value::Nil);
                                *expr = self.expand_nested(value, env, &inner).await?;
                            }
                            return Ok(val);
                        }
                        "backquote" => {
                            if list.len() < 2 {
                                return Ok(val);
                            }
                            let expanded = self
                                .expand_backquote_scoped(list.remove(1), env, 1, locals)
                                .await?;
                            return self.expand_at(expanded, env, locals, try_tail).await;
                        }
                        _ => {} // Fall through to macro check or default expansion
                    }

                    // Check environment for macro definition
                    let resolved_opt =
                        if locals.contains(s) || (module_expansion && try_tail && s == "catch") {
                            None
                        } else {
                            env.borrow().macro_binding(s)
                        };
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
                        let parent = crate::forms::modules::macro_parent(env, s);
                        let module_macro = parent.is_some();
                        let mut macro_env =
                            Environment::new(Some(parent.unwrap_or_else(|| env.clone())));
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
                                Value::List(rest_vals.into())
                            };
                            macro_env.set(rest_name.clone(), rest_list);
                        }

                        let mut macro_env_rc = Rc::new(RefCell::new(macro_env));

                        // Eval body
                        let mut result = Value::Nil;
                        for stmt in body {
                            result = self
                                .eval_in_context(stmt, &mut macro_env_rc, true, false)
                                .await?;
                        }

                        if module_macro {
                            crate::forms::modules::validate_syntax(&result)
                                .map_err(EvalFailure::message)?;
                        }
                        // Recursive expand the RESULT
                        return self.expand_at(result, env, locals, try_tail).await;
                    }

                    // A macro can replace the binding clause or even the entire
                    // handler. Establish the new scope only after that expansion.
                    is_try = s == "try";
                    let is_loop = matches!(s.as_str(), "loop" | "dotimes" | "dolist");
                    let is_handler = try_tail && s == "catch";
                    if (is_loop || is_handler) && list.len() >= 2 {
                        let mut inner = locals.to_vec();
                        let flat = s == "loop";
                        let clause = list.get_mut(1).unwrap();
                        // A loop binding named after a module macro is
                        // a declaration. Only expand its initializer.
                        if is_loop
                            && let Value::List(header) = clause
                            && let Some(Value::Symbol(key)) = header.first()
                            && env.borrow().with_imports(|imports| {
                                imports.module_expansion || imports.macro_scopes.contains_key(key)
                            })
                        {
                            for init in header.iter_mut().skip(1).step_by(2) {
                                let value = std::mem::replace(init, Value::Nil);
                                *init = self.expand_nested(value, env, locals).await?;
                            }
                        } else {
                            let value = std::mem::replace(clause, Value::Nil);
                            *clause = self.expand_nested(value, env, locals).await?;
                        }
                        if is_handler {
                            if let Value::Symbol(name) = &list[1] {
                                inner.push(name.clone());
                            }
                        } else {
                            if let Value::List(items) | Value::Vector(items) = &list[1] {
                                for [target, _] in items.as_chunks::<2>().0 {
                                    if let Value::Symbol(name) = target {
                                        inner.push(name.clone());
                                    }
                                    if !flat {
                                        break;
                                    }
                                }
                            }
                        }
                        for expr in list.iter_mut().skip(2) {
                            let value = std::mem::replace(expr, Value::Nil);
                            *expr = self.expand_nested(value, env, &inner).await?;
                        }
                        return Ok(val);
                    }
                }

                let mut new_list = Vec::with_capacity(list.len());
                let last = list.len() - 1;
                for (index, item) in std::mem::take(list).into_iter().enumerate() {
                    new_list.push(
                        self.expand_at(item, env, locals, is_try && index == last)
                            .await?,
                    );
                }
                Ok(Value::List(new_list.into()))
            }
            Value::Vector(vec) => {
                let mut new_vec = Vec::with_capacity(vec.len());
                for item in vec {
                    new_vec.push(self.expand_nested(item, env, locals).await?);
                }
                Ok(Value::Vector(new_vec.into()))
            }
            Value::MapLiteral(pairs) => {
                let mut expanded = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    let key = self.expand_nested(k, env, locals).await?;
                    let value = self.expand_nested(v, env, locals).await?;
                    expanded.push((key, value));
                }
                Ok(Value::MapLiteral(expanded))
            }
            Value::Map(map) => {
                let mut new_map = std::collections::HashMap::with_capacity(map.len());
                for (k, v) in map {
                    let k_expanded = self.expand_nested(k, env, locals).await?;
                    let v_expanded = self.expand_nested(v, env, locals).await?;
                    new_map.insert(k_expanded, v_expanded);
                }
                Ok(Value::Map(new_map.into()))
            }
            Value::Symbol(ref name)
                if name.contains('/')
                    && env.borrow().with_imports(|imports| imports.reserved(name)) =>
            {
                if !env
                    .borrow()
                    .with_imports(|imports| imports.published.contains(name))
                {
                    return Err(format!("name is not exported: {name}").into());
                }
                Ok(val)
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
        self.expand_backquote_scoped(val, env, depth, &[]).await
    }

    async fn expand_backquote_scoped(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
        depth: usize,
        locals: &[String],
    ) -> Result<Value, EvalFailure> {
        let frame = self.enter_walk()?;
        frame
            .interpreter
            .expand_backquote_inner(val, env, depth, locals)
            .await
    }

    #[async_recursion(?Send)]
    async fn expand_backquote_inner(
        &mut self,
        val: Value,
        env: &mut Rc<RefCell<Environment>>,
        depth: usize,
        locals: &[String],
    ) -> Result<Value, EvalFailure> {
        match val {
            Value::List(mut list) => {
                if list.is_empty() {
                    return Ok(Value::list(vec![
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
                            return self.expand_nested(list.remove(1), env, locals).await;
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

                // Cloning a subtree would recursively visit the entire remaining
                // input before the next walk-depth check can run.
                for (i, mut item) in list.into_iter().enumerate() {
                    let mut child_depth = depth;
                    if i > 0 {
                        if is_bq {
                            child_depth += 1;
                        } else if is_uq {
                            child_depth -= 1;
                        }
                    }

                    if depth == 1
                        && let Value::List(ref mut inner) = item
                        && !inner.is_empty()
                        && matches!(&inner[0], Value::Symbol(s) if s == "unquote-splicing")
                    {
                        if !current_list.is_empty() {
                            let mut list_call = vec![Value::Symbol("list".to_string())];
                            list_call.append(&mut current_list);
                            append_args.push(Value::List(list_call.into()));
                        }
                        if inner.len() < 2 {
                            return Err("unquote-splicing expects 1 argument".to_string().into());
                        }
                        append_args.push(self.expand_nested(inner.remove(1), env, locals).await?);
                        continue;
                    }

                    let expanded_item = self
                        .expand_backquote_scoped(item, env, child_depth, locals)
                        .await?;
                    current_list.push(expanded_item);
                }

                if !current_list.is_empty() {
                    let mut list_call = vec![Value::Symbol("list".to_string())];
                    list_call.extend(current_list);
                    append_args.push(Value::List(list_call.into()));
                }

                if append_args.is_empty() {
                    Ok(Value::list(vec![
                        Value::Symbol("quote".to_string()),
                        Value::Nil,
                    ]))
                } else if append_args.len() == 1 {
                    Ok(append_args.remove(0))
                } else {
                    let mut res = vec![Value::Symbol("append".to_string())];
                    res.extend(append_args);
                    Ok(Value::List(res.into()))
                }
            }
            Value::Vector(vec) => {
                let list_val = Value::List(vec);
                let list_expansion = self
                    .expand_backquote_scoped(list_val, env, depth, locals)
                    .await?;
                Ok(Value::list(vec![
                    Value::Symbol("apply".to_string()),
                    Value::Symbol("vector".to_string()),
                    list_expansion,
                ]))
            }
            Value::Symbol(_) | Value::Map(_) | Value::MapLiteral(_) => {
                Ok(Value::list(vec![Value::Symbol("quote".to_string()), val]))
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
        apply::apply(self, func, args, env).await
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

#[cfg(test)]
mod script_tests {
    use super::*;
    use crate::parser::parse_with_source;

    #[tokio::test]
    async fn a_conflicting_definition_does_not_disable_neighboring_functions() {
        for conflict in ["printf", "printf_fmt"] {
            let mut interpreter = Interpreter::new();
            let mut env = default_env();
            let source = format!(
                "(defun a () 1) (defun {conflict} () 2)
                (defun c () 3) (defun f () (a)) (+ (a) ({conflict}) (c) (f))"
            );
            let forms = parse_with_source("conflict", &source).unwrap();
            assert_eq!(
                interpreter.eval_script(forms, &mut env).await.unwrap(),
                Value::Integer(7)
            );
            for name in ["a", "c", "f"] {
                let Some(Value::UserFunc { jit_code, .. }) = env.borrow().get(name) else {
                    panic!("{name}")
                };
                assert!(
                    jit_code.is_some(),
                    "{conflict} prevented {name} from compiling"
                );
            }
        }
    }

    #[tokio::test]
    async fn adjacent_leaf_definitions_share_finalization_and_preserve_observation() {
        let mut interpreter = Interpreter::new();
        let mut env = default_env();
        let forms = parse_with_source(
            "batch",
            "
            (defun a () 42) (defun b (x) x) (defun c (x) (+ x 1))
            (defvar saved a)
            (defun a () 9)
            (defun f () (later))
            (defun later () 11)
            (defmacro old () (saved))
            (defun d () (old))
            (defun e () 8)
            (+ (d) (a) (f) (b (c 0)) (e))",
        )
        .unwrap();
        let result = interpreter.eval_script(forms, &mut env).await.unwrap();
        assert_eq!(result, Value::Integer(71));
        for name in ["a", "b", "c", "f", "later", "d", "e"] {
            let Some(Value::UserFunc { jit_code, .. }) = env.borrow().get(name) else {
                panic!("{name}")
            };
            assert!(jit_code.is_some(), "{name} should compile");
            assert!(
                env.borrow().function_source(name).is_some(),
                "{name} lost its body location"
            );
        }
        let mut interpreter = Interpreter::new();
        let mut env = default_env();
        let forms = parse_with_source(
            "batch",
            "(defun a () 42) (defun b (x) x) (defun c (x) (+ x 1))",
        )
        .unwrap();
        interpreter.eval_script(forms, &mut env).await.unwrap();
        assert_eq!(interpreter.jit.finalizations, 1);
    }
}
