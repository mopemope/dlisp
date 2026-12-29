use crate::ast::Value;
use crate::builtins::TRACKED_COMPILED_BUILTINS;
use crate::codegen::CodeGen;
use crate::environment::Environment;
use crate::forms::require;
use crate::parser::{LocatedForm, SourceId, SyntaxSpan};

use crate::interpreter::{Interpreter, default_env};
use async_recursion::async_recursion;
use cranelift::prelude::{Configurable, settings};
use cranelift_module::default_libcall_names;
use cranelift_object::{ObjectBuilder, ObjectModule};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

type Input = (Value, Option<(SourceId, SyntaxSpan)>);

fn can_interpret_libraries(form: &Value) -> bool {
    // Library macros may run recursive helpers (e.g. match-rest-index).
    // Derive their names from the bundled sources once per process.
    static MACROS: std::sync::LazyLock<Option<std::collections::HashSet<String>>> =
        std::sync::LazyLock::new(|| {
            let mut names = std::collections::HashSet::new();
            for module in dlisp_stdlib::module_names() {
                for form in crate::parser::parse(dlisp_stdlib::get_module(module)?).ok()? {
                    if let Value::List(xs) = form
                        && let [Value::Symbol(op), Value::Symbol(name), ..] = xs.as_slice()
                        && op == "defmacro"
                    {
                        names.insert(name.clone());
                    }
                }
            }
            Some(names)
        });

    if let Ok(Some(module)) = require::required_module_from_expr(form) {
        return !require::is_file_module_name(&module);
    }
    // A threading macro can introduce a top-level declaration. Check
    // nested syntax too, without recursing on a potentially deep input.
    let mut pending = vec![form];
    while let Some(expr) = pending.pop() {
        match expr {
            Value::Symbol(name)
                if matches!(name.as_str(), "defmacro" | "import" | "require")
                    || MACROS.as_ref().is_none_or(|names| names.contains(name)) =>
            {
                return false;
            }
            Value::List(xs) | Value::Vector(xs) => pending.extend(xs.iter()),
            Value::MapLiteral(_) | Value::Map(_) => {
                pending.extend(expr.map_entries().flat_map(|(k, v)| [k, v]))
            }
            _ => {}
        }
    }
    true
}

fn has_builtin_binding(name: &str) -> bool {
    dlisp_runtime::builtin_values::id(name).is_some()
        || matches!(name, "json-parse" | "json-stringify")
}

fn located(form: LocatedForm) -> Input {
    (form.value, Some((form.span.source_id, form.syntax)))
}
fn unlocated(value: Value) -> Input {
    (value, None)
}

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
        Ok(self
            .compile_impl(ast.into_iter().map(unlocated), None)
            .await?
            .bytes)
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
        self.compile_impl(
            ast.into_iter().map(unlocated),
            Some(base_dir.as_ref().to_path_buf()),
        )
        .await
    }

    /// Compile CLI input without losing positions when functions are hoisted.
    pub async fn compile_located(
        self,
        forms: Vec<LocatedForm>,
        base_dir: &Path,
    ) -> Result<CompiledObject, String> {
        self.compile_impl(forms.into_iter().map(located), Some(base_dir.to_path_buf()))
            .await
    }

    async fn compile_impl(
        mut self,
        ast: impl Iterator<Item = Input>,
        base_dir: Option<PathBuf>,
    ) -> Result<CompiledObject, String> {
        let sources = Rc::new(RefCell::default());
        self.env.borrow_mut().compilation_sources = Some(Rc::clone(&sources));
        if let Some(base_dir) = base_dir {
            self.env
                .borrow_mut()
                .push_source_dir(require::normalize_source_dir(&base_dir));
        }

        let mut user_main = None;
        let mut emitted = std::collections::HashSet::new();
        let mut callbacks = Vec::new();
        let expanded_ast = self.expand_program(ast.collect()).await?;

        let mut init_exprs = Vec::new();
        let mut functions = Vec::new();
        let mut uses = crate::codegen::forms::binding_uses::AotUses::default();
        let mut observable = std::collections::HashSet::new();
        for expr in expanded_ast {
            if let Value::List(ref l) = expr
                && let Some(Value::Symbol(s)) = l.first()
                && s == "defun"
            {
                // (defun name (args) body...)
                if l.len() < 4 {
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

                // A prior initializer can observe a forward reference, even
                // through a helper or a saved lambda. Publish such functions
                // at their defun via the existing checked global binding.
                // Pure declaration runs still support direct mutual calls.
                if observable.contains(&name) {
                    self.codegen
                        .declare_global_variable(&mut self.module, &name)?;
                }

                // Keep each definition's signature and code alive for saved
                // function values. Calls through a redefined name use its slot.
                let public = name.clone();
                if !emitted.insert(public.clone()) {
                    name = format!("dlisp.redef.{}", functions.len());
                }
                // Keep the publication point until all writes (including
                // those inside later helpers) are known.
                init_exprs.push(Value::list(vec![
                    l[0].clone(),
                    l[1].clone(),
                    Value::Symbol(name.clone()),
                ]));
                let locals = arg_names.iter().chain(rest_param.iter()).cloned().collect();
                if uses.record(&l[3..], locals)
                    && !public.starts_with(crate::forms::modules::INTERNAL_PREFIX)
                {
                    callbacks.push((public.clone(), name.clone()));
                }
                if public == "main" {
                    user_main = Some(name.clone());
                }

                // Forward calls and function values need the callee's exact
                // signature before any body is lowered. Preserve the existing
                // resolution order for builtins with dedicated lowering.
                if !crate::codegen::COMPILED_BUILTINS.contains(&name.as_str())
                    // Special forms take precedence only in call position.
                    // A same-named function still needs its value ABI.
                    || crate::forms::defun::is_codegen_special_form(&name)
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
                // Keep all expanded list allocations alive while their source
                // addresses are in use, including during initializer lowering.
                functions.push((name, arg_names, rest_param, expr));
                continue;
            }

            uses.record(std::slice::from_ref(&expr), Default::default());
            // Only executable forms can observe a gap between definitions.
            observable.extend(uses.references.drain());
            init_exprs.push(expr);
        }

        for name in uses
            .writes
            .iter()
            .filter(|name| self.defined_functions.contains(*name) || has_builtin_binding(name))
        {
            self.codegen
                .declare_global_variable(&mut self.module, name)?;
        }
        // Only functions with an observable binding need a runtime store.
        init_exprs.retain(|expr| {
            if let Value::List(list) = expr
                && let [Value::Symbol(op), Value::Symbol(name), _] = list.as_slice()
                && op == "defun"
            {
                if !self.codegen.global_variables.contains_key(name) {
                    return false;
                }
                self.codegen.conditional_globals.insert(name.clone());
            }
            true
        });

        // All signatures and global slots are now known, including forward
        // references. Only callbacks get the bounded runtime eval lowering.
        self.codegen.aot_callbacks.extend(
            callbacks
                .into_iter()
                .filter_map(|(public, symbol)| uses.values.contains(&public).then_some(symbol)),
        );
        self.validate_callback_eval(uses)?;

        for (name, arg_names, rest_param, definition) in &functions {
            let Value::List(items) = definition else {
                unreachable!()
            };
            let body = &items[3..];
            self.codegen.compile_with_rest(
                &mut self.module,
                name,
                arg_names,
                rest_param.clone(),
                body,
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

        // A file containing only definitions still needs an executable entry.
        let init = has_init.then_some("dlisp_user_init");
        self.codegen.compile_program_entry(
            &mut self.module,
            "dlisp_user_entry",
            init,
            user_main.as_deref(),
        )?;
        self.codegen
            .compile_entry_point(&mut self.module, user_main.as_deref(), init)?;

        let product = self.module.finish();
        let bytes = product.emit().map_err(|e| e.to_string())?;
        Ok(CompiledObject {
            bytes,
            dependencies: sources.take(),
        })
    }

    fn validate_callback_eval(
        &self,
        uses: crate::codegen::forms::binding_uses::AotUses,
    ) -> Result<(), String> {
        let env = self.env.borrow();
        let private = crate::forms::modules::INTERNAL_PREFIX;
        for op in uses.eval_calls {
            if matches!(
                op.as_str(),
                "defvar" | "defun" | "recur" | "lambda" | "spawn"
            ) || crate::forms::defun::is_interpreter_only_special_form(&op)
                || matches!(env.get(&op), Some(Value::Macro { .. }))
            {
                return Err(format!("Unsupported form in callback eval: {op}"));
            }
        }
        for name in uses.eval_names {
            if name.starts_with(private)
                || !(self.codegen.global_variables.contains_key(&name)
                    || self.codegen.global_functions.contains_key(&name)
                    || has_builtin_binding(&name))
            {
                return Err(format!("Unknown name in callback eval: {name}"));
            }
        }
        for name in uses.eval_writes {
            if name.starts_with(private)
                || env.imports.reserved(&name)
                || !self.codegen.global_variables.contains_key(&name)
            {
                return Err(format!("Cannot assign '{name}' in callback eval"));
            }
        }
        Ok(())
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
                // A callback can run before even an unconditional defvar.
                self.codegen.conditional_globals.insert(name.clone());
                self.codegen
                    .declare_global_variable(&mut self.module, name)?;
            }
            ("defun", [Value::Symbol(name), ..]) => {
                let redefined = !self.defined_functions.insert(name.clone());
                // Keep calls before a redefinition bound to the original builtin.
                if redefined || has_builtin_binding(name) {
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

    async fn expand_program(&mut self, ast: Vec<Input>) -> Result<Vec<Value>, String> {
        // User macros can execute arbitrary recursive helpers, including
        // library functions. Keep their JIT path and evaluation depth
        // semantics, even when the macro is defined after a require.
        self.env.borrow_mut().interpret_library_definitions =
            ast.iter().any(|(form, _)| {
                matches!(form, Value::List(xs)
                if matches!(xs.first(), Some(Value::Symbol(op)) if op == "require"))
            }) && ast.iter().all(|(form, _)| can_interpret_libraries(form));
        let mut expanded = Vec::new();
        for expr in ast {
            self.collect_expanded_expr(expr, &mut expanded, CompileTimeMode::None)
                .await?;
        }
        Ok(expanded)
    }

    #[async_recursion(?Send)]
    async fn collect_required_module(
        &mut self,
        module: &str,
        expanded_ast: &mut Vec<Value>,
    ) -> Result<(), String> {
        if require::is_file_module_name(module) {
            let (canonical, key) = require::resolve_file_module(module, &self.env.borrow())?;
            if self.env.borrow().has_loaded_module(&key) {
                return Ok(());
            }

            let forms = require::read_file_module(&canonical, &self.env.borrow())?;
            self.env.borrow_mut().mark_loaded_module(&key);
            if let Some(parent) = canonical.parent() {
                self.env
                    .borrow_mut()
                    .push_source_dir(require::normalize_source_dir(parent));
            }

            let mut result = Ok(());
            for form in forms {
                if let Err(err) = self
                    .collect_expanded_expr(
                        located(form),
                        expanded_ast,
                        CompileTimeMode::FileRequire,
                    )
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

        let forms = require::library_forms(module, &self.env.borrow(), |name| {
            self.codegen.global_variables.contains_key(name)
                || crate::codegen::forms::binding_uses::writes_free_name(expanded_ast, name)
        })?;
        self.env.borrow_mut().mark_loaded_module(module);
        for form in forms {
            self.collect_expanded_expr(located(form), expanded_ast, CompileTimeMode::EvalAll)
                .await?;
        }
        Ok(())
    }

    #[async_recursion(?Send)]
    async fn collect_expanded_expr(
        &mut self,
        (expr, source): Input,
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
            let plan = plan.expand(&mut self.interpreter).await?;
            for name in plan.private_globals() {
                self.codegen
                    .declare_global_variable(&mut self.module, name)?;
            }
            let start = expanded_ast.len();
            plan.collect(&mut self.env.borrow_mut(), expanded_ast, |form| {
                self.codegen.locations.record(
                    &mut self.module,
                    &form.value,
                    &form.span.source_id,
                    &form.syntax,
                )
            })?;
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
        if let Some((source, syntax)) = source {
            self.codegen
                .locations
                .record(&mut self.module, &expanded, &source, &syntax)?;
        }
        expanded_ast.push(expanded);
        Ok(())
    }
}

impl Default for AOTCompiler {
    fn default() -> Self {
        Self::with_options(CompilerOptions::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    #[tokio::test]
    async fn ordinary_requires_avoid_compile_time_jit() {
        for module in ["core", "clojure"] {
            let mut compiler = AOTCompiler::new();
            compiler.env.borrow_mut().compilation_sources = Some(Default::default());
            let source = format!(r#"(require "{module}") (print (inc 41))"#);
            let ast = parse(&source).unwrap().into_iter().map(unlocated).collect();
            let expanded = compiler.expand_program(ast).await.unwrap();
            assert_eq!(expanded.last(), parse("(print (inc 41))").unwrap().last());
            assert!(matches!(
                compiler.env.borrow().get("inc"),
                Some(Value::UserFunc { jit_code: None, .. })
            ));
        }
    }

    #[tokio::test]
    async fn library_macros_keep_recursive_helpers_compiled() {
        let mut map = imbl::HashMap::new();
        map.insert(
            Value::Integer(1),
            parse("(match x (_ 42))").unwrap().remove(0),
        );
        assert!(!can_interpret_libraries(&Value::Map(map)));
        let mut compiler = AOTCompiler::new();
        compiler.env.borrow_mut().compilation_sources = Some(Default::default());
        let source = format!(
            r#"(require "core") (match (range 150) ([{}] 42) (_ 0))"#,
            "_ ".repeat(150)
        );
        let ast = parse(&source).unwrap().into_iter().map(unlocated).collect();
        compiler.expand_program(ast).await.unwrap();
        assert!(matches!(
            compiler.env.borrow().get("match-rest-index"),
            Some(Value::UserFunc {
                jit_code: Some(_),
                ..
            })
        ));
    }

    #[tokio::test]
    async fn user_macros_retain_compiled_recursive_helpers() {
        for source in [
            "(defmacro answer () (defun down (n) (if (= n 0) 42 (down (- n 1)))) (down 200))",
            r#"(require "core") (-> answer (defmacro () (get-in (assoc-in {} (range 100) 42) (range 100))))"#,
            r#"(require "core") (defmacro answer () (get-in (assoc-in {} (range 100) 42) (range 100)))"#,
        ] {
            let mut compiler = AOTCompiler::new();
            compiler.env.borrow_mut().compilation_sources = Some(Default::default());
            let source = format!("{source} (answer)");
            let ast = parse(&source).unwrap().into_iter().map(unlocated).collect();
            let expanded = compiler.expand_program(ast).await.unwrap();
            assert_eq!(expanded.last(), Some(&Value::Integer(42)));
        }
    }
}
