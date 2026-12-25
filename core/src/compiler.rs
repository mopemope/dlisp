use crate::ast::Value;
use crate::builtins::TRACKED_COMPILED_BUILTINS;
use crate::codegen::CodeGen;
use crate::environment::Environment;
use crate::forms::require;
use crate::interpreter::{Interpreter, default_env};
use async_recursion::async_recursion;
use cranelift::prelude::{Configurable, settings};
use cranelift_module::default_libcall_names;
use cranelift_object::{ObjectBuilder, ObjectModule};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub enum OptimizationLevel {
    None,
    Speed,
    SpeedAndSize,
}

pub struct CompilerOptions {
    pub optimization_level: OptimizationLevel,
    pub enable_verifier: bool,
}

impl Default for CompilerOptions {
    fn default() -> Self {
        Self {
            optimization_level: OptimizationLevel::None,
            enable_verifier: true,
        }
    }
}

pub struct AOTCompiler {
    codegen: CodeGen,
    module: ObjectModule,
    defined_functions: std::collections::HashSet<String>,
    interpreter: Interpreter,
    env: Rc<RefCell<Environment>>,
}

pub struct CompiledObject {
    pub bytes: Vec<u8>,
    /// Source files read by import, require or load during compilation.
    pub dependencies: std::collections::BTreeSet<PathBuf>,
}

#[derive(Clone, Copy)]
enum CompileTimeMode {
    None,
    EvalAll,
    FileRequire,
}

impl AOTCompiler {
    pub fn new() -> Self {
        Self::with_options(CompilerOptions::default())
    }

    pub fn with_options(options: CompilerOptions) -> Self {
        let mut flag_builder = settings::builder();

        // Enable verifier
        if options.enable_verifier {
            flag_builder.set("enable_verifier", "true").unwrap();
        } else {
            flag_builder.set("enable_verifier", "false").unwrap();
        }

        // Optimization level
        match options.optimization_level {
            OptimizationLevel::None => {
                flag_builder.set("opt_level", "none").unwrap();
            }
            OptimizationLevel::Speed => {
                flag_builder.set("opt_level", "speed").unwrap();
            }
            OptimizationLevel::SpeedAndSize => {
                flag_builder.set("opt_level", "speed_and_size").unwrap();
            }
        }

        // cranelift-object has no Mach-O mapping for Aarch64AdrPrelPgHi21
        // (emitted by non-PIC near external-name loads), which panics on
        // arm64 macOS. PIC lowering emits MachO-supported GOT relocations.
        flag_builder.set("is_pic", "true").unwrap();

        // use default ISA
        let isa_builder = cranelift_native::builder().expect("host machine is not supported");
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .expect("Failed to create ISA");

        let builder = ObjectBuilder::new(isa, "dlisp_program", default_libcall_names())
            .expect("Falid to create ObjectBuilder");
        let module = ObjectModule::new(builder);

        Self {
            codegen: CodeGen::new(),
            module,
            defined_functions: Default::default(),
            interpreter: Interpreter::new(),
            env: default_env(),
        }
    }

    pub async fn compile(self, ast: Vec<Value>) -> Result<Vec<u8>, String> {
        Ok(self.compile_impl(ast, None).await?.bytes)
    }

    pub async fn compile_with_base_dir<P: AsRef<Path>>(
        self,
        ast: Vec<Value>,
        base_dir: P,
    ) -> Result<Vec<u8>, String> {
        Ok(self.compile_with_dependencies(ast, base_dir).await?.bytes)
    }

    pub async fn compile_with_dependencies<P: AsRef<Path>>(
        self,
        ast: Vec<Value>,
        base_dir: P,
    ) -> Result<CompiledObject, String> {
        self.compile_impl(ast, Some(base_dir.as_ref().to_path_buf()))
            .await
    }

    async fn compile_impl(
        mut self,
        ast: Vec<Value>,
        base_dir: Option<PathBuf>,
    ) -> Result<CompiledObject, String> {
        let sources = Rc::new(RefCell::default());
        self.env.borrow_mut().compilation_sources = Some(Rc::clone(&sources));
        if let Some(base_dir) = base_dir {
            self.env
                .borrow_mut()
                .push_source_dir(require::normalize_source_dir(&base_dir));
        }

        let mut has_main = false;
        let mut expanded_ast = Vec::new();

        for expr in ast {
            self.collect_expanded_expr(expr, &mut expanded_ast, CompileTimeMode::None)
                .await?;
        }

        let mut init_exprs = Vec::new();
        let mut functions = Vec::new();
        for expr in expanded_ast {
            if let Value::List(ref l) = expr
                && let Some(Value::Symbol(s)) = l.first()
                && s == "defun"
            {
                // (defun name (args) body...)
                if l.len() < 3 {
                    return Err("defun requires at least 3 arguments".to_string());
                }
                let mut name = match &l[1] {
                    Value::Symbol(n) => n.clone(),
                    _ => return Err("defun name must be a symbol".to_string()),
                };
                let args_list = match &l[2] {
                    Value::List(args) => args,
                    _ => return Err("defun args must be a list".to_string()),
                };
                let body = &l[3..];

                let mut arg_names = Vec::new();
                let mut rest_param = None;
                let mut idx = 0;
                while idx < args_list.len() {
                    match &args_list[idx] {
                        Value::Symbol(n) if n == "&rest" => {
                            if idx + 1 >= args_list.len() {
                                return Err("&rest requires a parameter name".to_string());
                            }
                            match &args_list[idx + 1] {
                                Value::Symbol(rest_name) => {
                                    rest_param = Some(rest_name.clone());
                                }
                                _ => {
                                    return Err("&rest parameter must be a symbol".to_string());
                                }
                            }
                            if idx + 2 < args_list.len() {
                                return Err("&rest parameter must be last in the parameter list"
                                    .to_string());
                            }
                            break;
                        }
                        Value::Symbol(n) => arg_names.push(n.clone()),
                        _ => return Err("defun arg must be a symbol".to_string()),
                    }
                    idx += 1;
                }

                // Check the source name before mangling the entry point.
                let needs_binding = self.codegen.global_variables.contains_key(&name);
                if name == "main" {
                    name = "dlisp_user_main".to_string();
                    has_main = true;
                }

                // Forward calls and function values need the callee's exact
                // signature before any body is lowered. Preserve the existing
                // resolution order for builtins with dedicated lowering.
                if !crate::codegen::COMPILED_BUILTINS.contains(&name.as_str())
                    || TRACKED_COMPILED_BUILTINS
                        .iter()
                        .any(|(builtin, _)| *builtin == name)
                {
                    self.codegen.register_function_metadata(
                        &mut self.module,
                        &name,
                        &arg_names,
                        rest_param.clone(),
                    );
                }
                // A later setq reserves a global slot even for calls that
                // precede the assignment. Populate it at the definition.
                functions.push((name, arg_names, rest_param, body.to_vec()));
                if needs_binding {
                    init_exprs.push(expr);
                }
                continue;
            }

            init_exprs.push(expr);
        }

        let fn_names = functions.iter().map(|(name, ..)| name.clone()).collect();
        for (name, arg_names, rest_param, body) in functions {
            for expr in &body {
                if let Some(offender) = find_uncompiled_builtin(
                    expr,
                    &name,
                    &arg_names,
                    rest_param.as_ref(),
                    &fn_names,
                    &self.env.borrow(),
                ) {
                    return Err(format!(
                        "AOT compilation requires codegen support: function '{}' uses '{}', which has no codegen lowering",
                        name, offender
                    ));
                }
            }
            self.codegen.compile_with_rest(
                &mut self.module,
                &name,
                &arg_names,
                rest_param,
                &body,
            )?;
        }

        let has_init = !init_exprs.is_empty();
        if has_init {
            self.codegen.compile_top_level_init(
                &mut self.module,
                "dlisp_user_init",
                &init_exprs,
            )?;
        }

        if has_main || has_init {
            self.codegen.compile_program_entry(
                &mut self.module,
                "dlisp_user_entry",
                has_init.then_some("dlisp_user_init"),
                has_main.then_some("dlisp_user_main"),
            )?;
            self.codegen.compile_entry_point(
                &mut self.module,
                has_main.then_some("dlisp_user_main"),
                has_init.then_some("dlisp_user_init"),
            )?;
        }

        let product = self.module.finish();
        let bytes = product.emit().map_err(|e| e.to_string())?;
        Ok(CompiledObject {
            bytes,
            dependencies: sources.take(),
        })
    }

    // Visit expressions in source order, while the compile-time environment
    // contains only macros and imports seen before this assignment.
    fn collect_global_bindings(&mut self, expr: &Value, conditional: bool) -> Result<(), String> {
        let Value::List(items) = expr else {
            return Ok(());
        };
        let [Value::Symbol(op), args @ ..] = items.as_slice() else {
            return Ok(());
        };
        match (op.as_str(), args) {
            ("progn" | "do", body) => {
                for form in body {
                    self.collect_global_bindings(form, conditional)?;
                }
            }
            ("if" | "when" | "unless", [condition, branches @ ..]) => {
                self.collect_global_bindings(condition, conditional)?;
                for branch in branches {
                    self.collect_global_bindings(branch, true)?;
                }
            }
            ("defvar", [Value::Symbol(name), init, ..]) => {
                self.collect_global_bindings(init, true)?;
                if conditional {
                    self.codegen.conditional_globals.insert(name.clone());
                }
                self.codegen
                    .declare_global_variable(&mut self.module, name)?;
            }
            ("defun", [Value::Symbol(name), ..]) => {
                self.defined_functions.insert(name.clone());
                // Keep calls before a redefinition bound to the original builtin.
                if dlisp_runtime::builtin_values::id(name).is_some()
                    || matches!(name.as_str(), "json-parse" | "json-stringify")
                {
                    self.codegen
                        .declare_global_variable(&mut self.module, name)?;
                }
            }
            ("setq", args) if args.len().is_multiple_of(2) => {
                for [target, value] in args.as_chunks::<2>().0 {
                    self.collect_global_bindings(value, conditional)?;
                    if conditional {
                        continue;
                    }
                    let Value::Symbol(name) = target else {
                        return Err("setq even arguments must be symbols".into());
                    };
                    if !self.codegen.global_variables.contains_key(name)
                        && !self.defined_functions.contains(name)
                        && self.env.borrow().get(name).is_none()
                    {
                        return Err(format!("Undefined variable '{name}'"));
                    }
                    self.codegen
                        .declare_global_variable(&mut self.module, name)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    #[async_recursion(?Send)]
    async fn collect_required_module(
        &mut self,
        module: &str,
        expanded_ast: &mut Vec<Value>,
    ) -> Result<(), String> {
        if require::is_file_module_name(module) {
            let (canonical, key, forms) = {
                let borrowed = self.env.borrow();
                require::file_module_forms(module, &borrowed)?
            };

            if self.env.borrow().has_loaded_module(&key) {
                return Ok(());
            }

            self.env.borrow_mut().mark_loaded_module(&key);
            if let Some(parent) = canonical.parent() {
                self.env
                    .borrow_mut()
                    .push_source_dir(require::normalize_source_dir(parent));
            }

            let mut result = Ok(());
            for form in forms {
                if let Err(err) = self
                    .collect_expanded_expr(form, expanded_ast, CompileTimeMode::FileRequire)
                    .await
                {
                    result = Err(err);
                    break;
                }
            }

            if canonical.parent().is_some() {
                self.env.borrow_mut().pop_source_dir();
            }

            if result.is_err() {
                self.env.borrow_mut().unmark_loaded_module(&key);
            }

            return result;
        }

        if self.env.borrow().has_loaded_module(module) {
            return Ok(());
        }

        let forms = require::module_forms(module)?;
        self.env.borrow_mut().mark_loaded_module(module);
        for form in forms {
            self.collect_expanded_expr(form, expanded_ast, CompileTimeMode::EvalAll)
                .await?;
        }
        Ok(())
    }

    #[async_recursion(?Send)]
    async fn collect_expanded_expr(
        &mut self,
        expr: Value,
        expanded_ast: &mut Vec<Value>,
        compile_time_mode: CompileTimeMode,
    ) -> Result<(), String> {
        if let Some(args) = crate::forms::modules::import_args(&expr) {
            if !matches!(compile_time_mode, CompileTimeMode::None) {
                return Err("import requires an entry file or imported module".into());
            }
            let plan = crate::forms::modules::plan(
                args,
                &self.env.borrow(),
                self.defined_functions
                    .iter()
                    .chain(self.codegen.global_variables.keys()),
            )?;
            let start = expanded_ast.len();
            plan.collect(&mut self.env.borrow_mut(), expanded_ast)?;
            for form in &expanded_ast[start..] {
                self.collect_global_bindings(form, false)?;
            }
            return Ok(());
        }
        let expanded = self
            .interpreter
            .expand(expr, &mut self.env)
            .await
            .map_err(|e| format!("Macro expansion error: {}", e))?;

        if let Some(module) = require::required_module_from_expr(&expanded)? {
            self.collect_required_module(&module, expanded_ast).await?;
            return Ok(());
        }

        if let Value::List(ref l) = expanded
            && let Some(Value::Symbol(s)) = l.first()
            && s == "defmacro"
        {
            self.interpreter
                .eval(expanded, &mut self.env)
                .await
                .map_err(|e| format!("Macro definition error: {}", e))?;
            return Ok(());
        }

        match compile_time_mode {
            CompileTimeMode::None => {}
            CompileTimeMode::EvalAll => {
                self.interpreter
                    .eval(expanded.clone(), &mut self.env)
                    .await
                    .map_err(|e| format!("Stdlib module evaluation error: {}", e))?;
            }
            CompileTimeMode::FileRequire => {
                if let Value::List(ref l) = expanded
                    && matches!(l.first(), Some(Value::Symbol(s)) if s == "defun")
                {
                    self.interpreter
                        .eval(expanded.clone(), &mut self.env)
                        .await
                        .map_err(|e| format!("File module definition error: {}", e))?;
                }
            }
        }

        self.collect_global_bindings(&expanded, false)?;
        expanded_ast.push(expanded);
        Ok(())
    }
}

impl Default for AOTCompiler {
    fn default() -> Self {
        Self::with_options(CompilerOptions::default())
    }
}

/// Finds a call to an interpreter-only builtin inside an AOT function body.
///
/// Unlike the JIT gate (`forms::defun::can_jit_compile_expr`), unknown
/// symbols are not rejected: they may be parameters or `let` bindings
/// invoked indirectly. Only symbols that resolve to a `NativeFunc` outside
/// [`crate::codegen::COMPILED_BUILTINS`] are reported.
fn find_uncompiled_builtin(
    expr: &Value,
    current_func: &str,
    params: &[String],
    rest_param: Option<&String>,
    fn_names: &std::collections::HashSet<String>,
    env: &Environment,
) -> Option<String> {
    match expr {
        Value::List(items) => {
            if items.is_empty() {
                return None;
            }

            if let Value::Symbol(op) = &items[0] {
                // Quoted data is never called; skip it entirely like the JIT gate.
                if op == "quote" {
                    return None;
                }
                let callable = op == current_func
                    || fn_names.contains(op)
                    || params.iter().any(|p| p == op)
                    || rest_param == Some(op)
                    || crate::forms::defun::is_codegen_special_form(op);
                if !callable
                    && matches!(env.get(op), Some(Value::NativeFunc(_)))
                    && !crate::codegen::COMPILED_BUILTINS.contains(&op.as_str())
                {
                    return Some(op.clone());
                }
                // Interpreter-only special forms have no codegen lowering;
                // rejecting them up front avoids confusing link failures.
                if !callable && crate::forms::defun::is_interpreter_only_special_form(op) {
                    return Some(op.clone());
                }
            }

            items.iter().find_map(|item| {
                find_uncompiled_builtin(item, current_func, params, rest_param, fn_names, env)
            })
        }
        Value::Vector(items) => items.iter().find_map(|item| {
            find_uncompiled_builtin(item, current_func, params, rest_param, fn_names, env)
        }),
        Value::Map(_) | Value::MapLiteral(_) => expr.map_entries().find_map(|(k, v)| {
            find_uncompiled_builtin(k, current_func, params, rest_param, fn_names, env).or_else(
                || find_uncompiled_builtin(v, current_func, params, rest_param, fn_names, env),
            )
        }),
        _ => None,
    }
}
