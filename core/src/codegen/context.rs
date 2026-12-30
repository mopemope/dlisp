use crate::ast::Value;
use crate::codegen::forms::control::ensure_open_block;
use cranelift::codegen::ir::StackSlot;
use cranelift::prelude::{Value as IrValue, *};
use cranelift_module::{DataId, FuncId, Linkage, Module};
use std::collections::HashMap;
use std::sync::atomic::Ordering;

pub struct Builtins {
    pub funcs: crate::codegen::builtins::BuiltinDefinitions,
    pub printf_fmt: IrValue,
}

// The Map key identifies equal syntax in the same lexical scope. The
// actual entry identifies the capture layout, which can vary by binding.
pub struct ClosureForm {
    pub(crate) form: Vec<Value>,
    pub(crate) key: usize,
    pub(crate) entry: FuncId,
    pub(crate) captures: Vec<(String, bool)>,
    pub(crate) lexical: bool,
    pub(crate) nested: Vec<ClosureForm>,
}

pub struct FunctionTranslationContext<'a, 'func, M: Module> {
    pub jit: bool,
    pub callback_eval: bool,
    pub builder: &'a mut FunctionBuilder<'func>,
    pub module: &'a mut M,
    pub builtins: &'a Builtins,
    pub scopes: Vec<HashMap<String, LocalVariable>>,
    pub closure_scope_ids: Vec<Variable>,
    pub closure_forms: Vec<ClosureForm>,
    // Stack of enclosing `(loop ...)` frames for `recur` lowering.
    pub loop_frames: Vec<LoopFrame>,
    // Stack of enclosing `(try ...)` catch blocks for `throw` lowering.
    // A thrown sentinel value escapes to the innermost catch block, or out
    // of the current function when the stack is empty.
    pub try_frames: Vec<Block>,
    pub locations: &'a super::locations::Locations,
    pub location: Option<super::locations::Location>,
    pub captured_vars: HashMap<String, CapturedVariable>,
    pub env_param: Option<IrValue>,
    pub ptr_type: Type,
    pub global_functions: &'a HashMap<String, crate::codegen::FunctionMetadata>,
    pub global_variables: &'a HashMap<String, DataId>,
    pub conditional_globals: &'a std::collections::HashSet<String>,
}

#[derive(Clone, Copy)]
pub struct LocalVariable {
    var: Variable,
    // Mutable captures hold the address of a GC-managed slot in the SSA variable.
    shared: bool,
}

impl From<Variable> for LocalVariable {
    fn from(var: Variable) -> Self {
        Self { var, shared: false }
    }
}

pub struct CapturedVariable {
    pub offset: i32,
    // Shared entries hold the same slot address as the defining scope.
    pub shared: bool,
}

/// One enclosing `loop` on the compile-time stack: its iteration variables
/// (in binding order) and the block a `recur` jumps back to.
#[derive(Clone)]
pub struct LoopFrame {
    pub vars: Vec<LocalVariable>,
    pub header_block: Block,
    pub try_depth: usize,
}

impl<'a, 'func, M: Module> FunctionTranslationContext<'a, 'func, M> {
    pub(super) fn store_stack_ptr(&mut self, slot: StackSlot, value: IrValue) {
        self.builder
            .ins()
            .stack_store(self.ptr_type, value, slot, 0);
    }

    pub(super) fn load_stack_ptr(&mut self, slot: StackSlot) -> IrValue {
        // Both the slot address and the boxed Lisp value are pointers.
        self.builder
            .ins()
            .stack_load(self.ptr_type, self.ptr_type, slot, 0)
    }

    pub fn make_nil(&mut self) -> Result<IrValue, String> {
        let func = self
            .module
            .declare_func_in_func(self.builtins.funcs.dlisp_make_nil, self.builder.func);
        let call = self.builder.ins().call(func, &[]);
        Ok(self.builder.inst_results(call)[0])
    }

    pub(super) fn make_empty_list(&mut self) -> IrValue {
        let func = self
            .module
            .declare_func_in_func(self.builtins.funcs.dlisp_make_empty_list, self.builder.func);
        let call = self.builder.ins().call(func, &[]);
        self.builder.inst_results(call)[0]
    }

    pub fn push_scope(&mut self, bindings: HashMap<String, Variable>) {
        self.scopes.push(
            bindings
                .into_iter()
                .map(|(name, var)| (name, var.into()))
                .collect(),
        );
        let identity = self.builder.declare_var(self.ptr_type);
        let null = self.builder.ins().iconst(self.ptr_type, 0);
        self.builder.def_var(identity, null);
        self.closure_scope_ids.push(identity);
    }

    pub(super) fn pop_scope(&mut self) {
        self.scopes.pop();
        self.closure_scope_ids.pop();
    }

    pub(super) fn gc_alloc(&mut self, bytes: i64) -> IrValue {
        let size = self.builder.ins().iconst(self.ptr_type, bytes);
        let malloc = self
            .module
            .declare_func_in_func(self.builtins.funcs.gc_malloc, self.builder.func);
        let call = self.builder.ins().call(malloc, &[size]);
        self.builder.inst_results(call)[0]
    }

    pub(super) fn bind_parameters(
        &mut self,
        entry: Block,
        args: &[String],
        rest: Option<&String>,
        body: &[Value],
    ) {
        // Both named functions and lambdas enter here. Check before allocating
        // capture cells or running user code, outside the callee's try frames.
        let check = self
            .module
            .declare_func_in_func(self.builtins.funcs.dlisp_check_stack, self.builder.func);
        let call = self.builder.ins().call(check, &[]);
        let failure = self.builder.inst_results(call)[0];
        let abort = self.builder.create_block();
        let start = self.builder.create_block();
        self.builder.ins().brif(failure, abort, &[], start, &[]);
        self.builder.switch_to_block(abort);
        self.builder.seal_block(abort);
        self.builder.ins().return_(&[failure]);
        self.builder.switch_to_block(start);
        self.builder.seal_block(start);

        self.push_scope(HashMap::new());
        let shared = crate::codegen::forms::shared_names(body);
        for (i, name) in args.iter().chain(rest).enumerate() {
            // The first block parameter carries the closure environment.
            let value = self.builder.block_params(entry)[i + 1];
            self.bind_local(name, value, shared.contains(name));
        }
    }

    pub(super) fn bind_local(&mut self, name: &str, value: IrValue, shared: bool) -> LocalVariable {
        let var = self.builder.declare_var(self.ptr_type);
        let storage = if shared {
            let slot = self.gc_alloc(i64::from(self.ptr_type.bytes()));
            self.store_shared(slot, value);
            slot
        } else {
            value
        };
        self.builder.def_var(var, storage);
        let local = LocalVariable { var, shared };
        self.scopes
            .last_mut()
            .expect("local scope exists")
            .insert(name.to_owned(), local);
        local
    }

    /// Allocate one identity per active lexical scope, only if it creates a lambda.
    pub(super) fn closure_scope_id(&mut self) -> IrValue {
        let identity = *self.closure_scope_ids.last().expect("scope exists");
        let value = self.builder.use_var(identity);
        let is_new = self.builder.ins().icmp_imm_u(IntCC::Equal, value, 0);
        let initialize = self.builder.create_block();
        let ready = self.builder.create_block();
        self.builder.ins().brif(is_new, initialize, &[], ready, &[]);

        self.builder.switch_to_block(initialize);
        self.builder.seal_block(initialize);
        let malloc = self
            .module
            .declare_func_in_func(self.builtins.funcs.gc_malloc, self.builder.func);
        let size = self.builder.ins().iconst(self.ptr_type, 1);
        let call = self.builder.ins().call(malloc, &[size]);
        self.builder
            .def_var(identity, self.builder.inst_results(call)[0]);
        self.builder.ins().jump(ready, &[]);

        self.builder.switch_to_block(ready);
        self.builder.seal_block(ready);
        self.builder.use_var(identity)
    }

    pub fn compile_expr(&mut self, val: &Value) -> Result<IrValue, String> {
        match val {
            Value::Integer(n) => {
                let val = self.builder.ins().iconst(types::I64, *n);
                let func = self
                    .module
                    .declare_func_in_func(self.builtins.funcs.dlisp_make_int, self.builder.func);
                let call = self.builder.ins().call(func, &[val]);
                Ok(self.builder.inst_results(call)[0])
            }
            Value::String(s) => {
                if s.contains('\0') {
                    return Err("string literal contains NUL and cannot be compiled".to_string());
                }
                let mut data_ctx = cranelift_module::DataDescription::new();
                let mut bytes = s.as_bytes().to_vec();
                bytes.push(0);
                data_ctx.define(bytes.into_boxed_slice());

                let data_id = self
                    .module
                    .declare_anonymous_data(false, false)
                    .map_err(|e| e.to_string())?;

                self.module
                    .define_data(data_id, &data_ctx)
                    .map_err(|e| e.to_string())?;

                let global_val = self.module.declare_data_in_func(data_id, self.builder.func);
                let ptr = self.builder.ins().symbol_value(self.ptr_type, global_val);

                let func = self
                    .module
                    .declare_func_in_func(self.builtins.funcs.dlisp_make_string, self.builder.func);
                let call = self.builder.ins().call(func, &[ptr]);
                Ok(self.builder.inst_results(call)[0])
            }
            Value::Float(f) => {
                let val = self.builder.ins().f64const(*f);
                let func = self
                    .module
                    .declare_func_in_func(self.builtins.funcs.dlisp_make_float, self.builder.func);
                let call = self.builder.ins().call(func, &[val]);
                Ok(self.builder.inst_results(call)[0])
            }
            Value::Bool(b) => {
                let val = self.builder.ins().iconst(types::I8, if *b { 1 } else { 0 });
                let func = self
                    .module
                    .declare_func_in_func(self.builtins.funcs.dlisp_make_bool, self.builder.func);
                let call = self.builder.ins().call(func, &[val]);
                Ok(self.builder.inst_results(call)[0])
            }
            Value::Nil => self.make_nil(),
            Value::Symbol(s) => self.resolve_variable(s),
            Value::Keyword(s) => {
                let mut data_ctx = cranelift_module::DataDescription::new();
                let mut bytes = s.clone().into_bytes();
                bytes.push(0); // Null terminator
                data_ctx.define(bytes.into_boxed_slice());

                let data_id = self
                    .module
                    .declare_anonymous_data(false, false)
                    .map_err(|e| e.to_string())?;

                self.module
                    .define_data(data_id, &data_ctx)
                    .map_err(|e| e.to_string())?;

                let global_val = self.module.declare_data_in_func(data_id, self.builder.func);
                let ptr = self.builder.ins().symbol_value(self.ptr_type, global_val);

                let func = self.module.declare_func_in_func(
                    self.builtins.funcs.dlisp_make_keyword,
                    self.builder.func,
                );
                let call = self.builder.ins().call(func, &[ptr]);
                Ok(self.builder.inst_results(call)[0])
            }
            Value::List(list) => {
                let previous = self.location;
                self.location = self.locations.get(list).or(previous);
                let result = self.compile_list(list);
                self.location = previous;
                result
            }
            Value::Set(_) | Value::Vector(_) | Value::Map(_) | Value::MapLiteral(_) => {
                self.compile_collection(val, Self::compile_expr)
            }
            _ => Err(format!("Unsupported Value type for JIT: {val}")),
        }
    }

    fn compile_collection(
        &mut self,
        val: &Value,
        compile_item: fn(&mut Self, &Value) -> Result<IrValue, String>,
    ) -> Result<IrValue, String> {
        match val {
            // A macro may return a materialized set. Its members are data,
            // including symbols and lists that would be executable as forms.
            Value::Set(set) => {
                let constructor = self
                    .builtin_function("hash-set")
                    .expect("registered hash-set");
                let items = Value::List(set.iter().cloned().collect());
                let args = self.compile_quoted_value(&items)?;
                self.call_closure(constructor, args, set.len())
            }
            Value::Vector(vec) => {
                let capacity = vec.len();
                let cap_val = self.builder.ins().iconst(self.ptr_type, capacity as i64);
                let func = self
                    .module
                    .declare_func_in_func(self.builtins.funcs.dlisp_make_vector, self.builder.func);
                let call = self.builder.ins().call(func, &[cap_val]);
                let vec_ptr = self.builder.inst_results(call)[0];

                for arg in vec {
                    let arg_val = compile_item(self, arg)?;
                    ensure_open_block(self);
                    let push_func = self.module.declare_func_in_func(
                        self.builtins.funcs.dlisp_vector_push,
                        self.builder.func,
                    );
                    // dlisp_vector_push returns nothing; it mutates the vector in place.
                    self.builder.ins().call(push_func, &[vec_ptr, arg_val]);
                }
                Ok(vec_ptr)
            }
            Value::Map(_) | Value::MapLiteral(_) => {
                let func = self
                    .module
                    .declare_func_in_func(self.builtins.funcs.dlisp_make_map, self.builder.func);
                let call = self.builder.ins().call(func, &[]);
                let mut map_ptr = self.builder.inst_results(call)[0];

                for (k, v) in val.map_entries() {
                    let k_val = compile_item(self, k)?;
                    ensure_open_block(self);
                    let v_val = compile_item(self, v)?;
                    ensure_open_block(self);
                    let assoc_func = self.module.declare_func_in_func(
                        self.builtins.funcs.dlisp_map_assoc,
                        self.builder.func,
                    );
                    let assoc_call = self
                        .builder
                        .ins()
                        .call(assoc_func, &[map_ptr, k_val, v_val]);
                    map_ptr = self.builder.inst_results(assoc_call)[0]; // Updated map
                }
                Ok(map_ptr)
            }
            _ => unreachable!("expected vector or map"),
        }
    }

    pub fn resolve_variable(&mut self, name: &str) -> Result<IrValue, String> {
        let (value, shared) = self.capture_variable(name)?;
        if shared {
            let loaded = self
                .builder
                .ins()
                .atomic_load(self.ptr_type, MemFlagsData::new(), value);
            // A skipped or later defvar leaves a null slot. Check at
            // the read, even in helpers whose result feeds a callback.
            if self.resolves_to_global(name) {
                self.check_initialized(loaded, &format!("Undefined symbol: {name}"))?;
            } else if self.jit && self.captured_vars.contains_key(name) {
                // A captured lexical cell can be changed by the evaluator
                // after registration, including while this closure is saved.
                use dlisp_runtime::value::{DlispValue, ValueType};
                const { assert!(size_of::<ValueType>() == 4) };
                let tag = self.builder.ins().load(
                    types::I32,
                    MemFlagsData::new(),
                    loaded,
                    std::mem::offset_of!(DlispValue, type_) as i32,
                );
                let pending = self.builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    tag,
                    dlisp_runtime::gc::TraceMarker::TAG as i64,
                );
                self.reject_binding(pending, "binding requires the interpreter")?;
            }
            return Ok(loaded);
        }
        Ok(value)
    }

    fn local_variable(&self, name: &str) -> Option<LocalVariable> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }

    fn captured_location(&mut self, name: &str) -> Option<(IrValue, bool)> {
        let capture = self.captured_vars.get(name)?;
        let env = self.env_param?;
        let addr = self
            .builder
            .ins()
            .iadd_imm_s(env, i64::from(capture.offset));
        Some((addr, capture.shared))
    }

    pub(super) fn capture_variable(&mut self, name: &str) -> Result<(IrValue, bool), String> {
        if let Some(var) = self.local_variable(name) {
            return Ok((self.builder.use_var(var.var), var.shared));
        }
        if let Some((addr, shared)) = self.captured_location(name) {
            let value = self
                .builder
                .ins()
                .load(self.ptr_type, MemFlagsData::new(), addr, 0);
            return Ok((value, shared));
        }
        // A global already has a stable slot. Closures must keep the address
        // so reads and assignments remain visible in both directions.
        if let Some(data_id) = self.global_variables.get(name) {
            let global = self
                .module
                .declare_data_in_func(*data_id, self.builder.func);
            return Ok((self.builder.ins().symbol_value(self.ptr_type, global), true));
        }
        self.resolve_global_function(name)
            .map(|value| (value, false))
    }

    fn store_shared(&mut self, slot: IrValue, value: IrValue) {
        // A spawned closure can use the same slot on another thread.
        self.builder
            .ins()
            .atomic_store(MemFlagsData::new(), value, slot);
    }

    // Global slots exist for the whole program, including before the first
    // assignment or redefinition. Seed existing bindings before running init.
    pub(super) fn initialize_builtin_globals(&mut self) -> Result<(), String> {
        for name in self.global_variables.keys() {
            if let Some(value) = self.builtin_function(name) {
                self.assign_symbol(name, value)?;
            }
        }
        Ok(())
    }

    fn builtin_function(&mut self, name: &str) -> Option<IrValue> {
        let call = if let Some(id) = dlisp_runtime::builtin_values::id(name) {
            let id = self.builder.ins().iconst(types::I64, id);
            let constructor = self.module.declare_func_in_func(
                self.builtins.funcs.dlisp_builtin_function,
                self.builder.func,
            );
            self.builder.ins().call(constructor, &[id])
        } else {
            let constructor = match name {
                "json-parse" => self.builtins.funcs.dlisp_json_parse_function,
                "json-stringify" => self.builtins.funcs.dlisp_json_stringify_function,
                _ => return None,
            };
            let func = self
                .module
                .declare_func_in_func(constructor, self.builder.func);
            self.builder.ins().call(func, &[])
        };
        Some(self.builder.inst_results(call)[0])
    }

    fn resolve_global_function(&mut self, name: &str) -> Result<IrValue, String> {
        let (sig, linkage, fixed, has_rest) = if let Some(meta) = self.global_functions.get(name) {
            (
                meta.signature.clone(),
                Linkage::Export,
                meta.fixed_args.len(),
                meta.rest_param.is_some(),
            )
        } else {
            if let Some(value) = self.builtin_function(name) {
                return Ok(value);
            }
            if !self.jit {
                return crate::codegen::forms::try_catch::throw_message(
                    self,
                    &format!("Undefined symbol: {name}"),
                );
            }
            let mut sig = self.module.make_signature();
            sig.params.push(AbiParam::new(self.ptr_type));
            sig.returns.push(AbiParam::new(self.ptr_type));
            (sig, Linkage::Import, 0, false)
        };
        let callee = self
            .module
            .declare_function(&super::function_symbol(name), linkage, &sig)
            .map_err(|e| e.to_string())?;

        let null = self.builder.ins().iconst(self.ptr_type, 0);
        let key_form = self.builder.ins().iconst(types::I64, 0);
        self.make_compiled_closure(callee, fixed, has_rest, null, key_form, null)
    }

    pub(super) fn make_compiled_closure(
        &mut self,
        callee: FuncId,
        fixed: usize,
        has_rest: bool,
        env: IrValue,
        key_form: IrValue,
        key_scope: IrValue,
    ) -> Result<IrValue, String> {
        let apply = self.compile_closure_entry(callee, fixed, has_rest)?;
        let func_ref = self.module.declare_func_in_func(callee, self.builder.func);
        let apply_ref = self.module.declare_func_in_func(apply, self.builder.func);
        let func_addr = self.builder.ins().func_addr(self.ptr_type, func_ref);
        let apply_addr = self.builder.ins().func_addr(self.ptr_type, apply_ref);
        let arity = self.builder.ins().iconst(types::I64, fixed as i64);
        let rest = self.builder.ins().iconst(types::I8, i64::from(has_rest));
        let constructor = self.module.declare_func_in_func(
            self.builtins.funcs.dlisp_make_compiled_closure,
            self.builder.func,
        );
        let call = self.builder.ins().call(
            constructor,
            &[env, func_addr, key_form, key_scope, apply_addr, arity, rest],
        );
        Ok(self.builder.inst_results(call)[0])
    }

    /// Adapts a checked list of arguments to the original typed entry point.
    fn compile_closure_entry(
        &mut self,
        callee: FuncId,
        fixed: usize,
        has_rest: bool,
    ) -> Result<FuncId, String> {
        let mut entry = self.module.make_context();
        entry
            .func
            .signature
            .params
            .push(AbiParam::new(self.ptr_type));
        entry
            .func
            .signature
            .params
            .push(AbiParam::new(self.ptr_type));
        entry
            .func
            .signature
            .returns
            .push(AbiParam::new(self.ptr_type));
        let name = format!(
            "closure_entry_{}",
            crate::codegen::LAMBDA_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let id = self
            .module
            .declare_function(&name, Linkage::Local, &entry.func.signature)
            .map_err(|e| e.to_string())?;

        let mut builder_context = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut entry.func, &mut builder_context);
        let block = builder.create_block();
        builder.append_block_params_for_function_params(block);
        builder.switch_to_block(block);
        builder.seal_block(block);

        let env = builder.block_params(block)[0];
        let mut remaining = builder.block_params(block)[1];
        let mut args = Vec::with_capacity(1 + fixed + usize::from(has_rest));
        args.push(env);
        let car = self
            .module
            .declare_func_in_func(self.builtins.funcs.dlisp_car, builder.func);
        let cdr = self
            .module
            .declare_func_in_func(self.builtins.funcs.dlisp_cdr, builder.func);
        for _ in 0..fixed {
            let operand = builder.ins().call(car, &[remaining]);
            args.push(builder.inst_results(operand)[0]);
            let tail = builder.ins().call(cdr, &[remaining]);
            remaining = builder.inst_results(tail)[0];
        }
        if has_rest {
            args.push(remaining);
        }

        let func_ref = self.module.declare_func_in_func(callee, builder.func);
        let call = builder.ins().call(func_ref, &args);
        let result = builder.inst_results(call)[0];
        builder.ins().return_(&[result]);
        builder.finalize(self.module.target_config());
        self.module
            .define_function(id, &mut entry)
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    pub(super) fn has_lexical_binding(&self, name: &str) -> bool {
        self.local_variable(name).is_some() || self.captured_vars.contains_key(name)
    }

    pub(super) fn resolves_to_global(&self, name: &str) -> bool {
        self.global_variables.contains_key(name) && !self.has_lexical_binding(name)
    }

    pub fn is_variable_bound(&self, name: &str) -> bool {
        // Check local scopes
        for scope in self.scopes.iter().rev() {
            if scope.contains_key(name) {
                return true;
            }
        }
        // Check captured vars (only if environment is present)
        if self.env_param.is_some() && self.captured_vars.contains_key(name) {
            return true;
        }
        if self.global_variables.contains_key(name) {
            return true;
        }
        false
    }

    pub fn compile_list(&mut self, list: &[Value]) -> Result<IrValue, String> {
        if list.is_empty() {
            return self.make_nil();
        }

        // Presence macros splice the resolved predicate into the call head.
        // Lower its identity directly, without a second lexical lookup.
        if list[0] == Value::NativeFunc(crate::builtins::type_ops::is_nil) {
            return crate::codegen::forms::builtins::compile_builtin(self, "nil?", list);
        }

        if let Value::Symbol(ref op) = list[0] {
            match op.as_str() {
                "let" => crate::codegen::forms::let_expr::compile_let(self, list, false),
                "let*" => crate::codegen::forms::let_expr::compile_let(self, list, true),
                "setq" => self.compile_setq(list),
                "defvar" => self.compile_defvar(list),
                "defun" if !self.jit => Err("AOT supports defun only at top level".into()),
                "if" => crate::codegen::forms::if_expr::compile_if(self, list),
                "eval" if self.jit || self.callback_eval => self.compile_callback_eval(&list[1..]),
                "eval" => Err("AOT supports eval only in callbacks".into()),
                "try" => crate::codegen::forms::try_catch::compile_try(self, list),
                "throw" => crate::codegen::forms::try_catch::compile_throw(self, list),
                "progn" | "do" => crate::codegen::forms::control::compile_progn(self, list),
                "when" => crate::codegen::forms::control::compile_when(self, list, false),
                "unless" => crate::codegen::forms::control::compile_when(self, list, true),
                "and" => crate::codegen::forms::control::compile_and(self, list),
                "or" => crate::codegen::forms::control::compile_or(self, list),
                "cond" => crate::codegen::forms::control::compile_cond(self, list),
                "while" => crate::codegen::forms::control::compile_while(self, list),
                "dotimes" => crate::codegen::forms::control::compile_dotimes(self, list),
                "dolist" => crate::codegen::forms::control::compile_dolist(self, list),
                "loop" => crate::codegen::forms::control::compile_loop(self, list),
                "recur" => crate::codegen::forms::control::compile_recur(self, list),
                "lambda" => crate::codegen::forms::lambda::compile_lambda(self, list),
                "spawn" => crate::codegen::forms::spawn::compile_spawn(self, list),
                "quote" => {
                    if list.len() != 2 {
                        return crate::codegen::forms::try_catch::throw_message(
                            self,
                            "quote requires exactly 1 argument",
                        );
                    }
                    self.compile_quoted_value(&list[1])
                }
                op if crate::forms::defun::is_codegen_special_form(op) => {
                    crate::codegen::forms::builtins::compile_builtin(self, op, list)
                }
                op if self.is_variable_bound(op) => self.compile_indirect_call(op, list),
                op if self.global_functions.contains_key(op) => {
                    self.compile_function_call(op, list)
                }
                op if crate::codegen::COMPILED_BUILTINS.contains(&op) => {
                    crate::codegen::forms::builtins::compile_builtin(self, op, list)
                }
                // Check unsupported direct calls only after resolving lexical
                // bindings. A parameter or let variable can hold that builtin.
                op if dlisp_runtime::builtin_values::id(op).is_some()
                    || crate::forms::defun::is_interpreter_only_special_form(op) =>
                {
                    Err(format!("'{op}' has no codegen lowering for a direct call"))
                }
                _ => self.compile_function_call(op, list),
            }
        } else {
            // Evaluate a computed callee once and before any argument, just
            // like a reference to a function stored in a lexical binding.
            let closure = if let Value::NativeFunc(_) = list[0] {
                // Comprehensions splice these operations to avoid
                // capture. Other native heads (notably blocking I/O) would
                // also need to participate in JIT dependency tracking.
                crate::builtins::TRACKED_COMPILED_BUILTINS
                    .iter()
                    .find(|(_, f)| list[0] == Value::NativeFunc(*f))
                    .filter(|(name, _)| {
                        matches!(
                            *name,
                            "map?"
                                | "set?"
                                | "keys"
                                | "get"
                                | "set-items"
                                | "nth"
                                | "conj"
                                | "local-cell"
                        )
                    })
                    .and_then(|(name, _)| self.builtin_function(name))
                    .ok_or_else(|| "unsupported native call head".to_string())?
            } else {
                self.compile_expr(&list[0])?
            };
            ensure_open_block(self);
            self.compile_closure_call(closure, &list[1..])
        }
    }

    fn compile_callback_eval(&mut self, args: &[Value]) -> Result<IrValue, String> {
        if let Some(form) = crate::forms::defun::quoted_eval(args) {
            return self.compile_expr(form);
        }
        let [arg] = args else {
            return Err("eval requires exactly 1 argument".into());
        };
        let form = self.compile_expr(arg)?;
        ensure_open_block(self);
        // The runtime reads shared cells at the point of use. Keep a
        // private one-word slot for SSA values, and pass only traced
        // addresses, never a Rust environment or an evaluator frame.
        let mut names = std::collections::BTreeSet::new();
        names.extend(self.scopes.iter().flat_map(|scope| scope.keys()).cloned());
        names.extend(self.captured_vars.keys().cloned());
        names.extend(
            dlisp_runtime::callback_eval::OPERATORS
                .iter()
                .map(|s| s.to_string()),
        );
        names.retain(|name| !name.starts_with(crate::forms::modules::INTERNAL_PREFIX));
        let width = i64::from(self.ptr_type.bytes());
        let count = names.len() as i64;
        let env = self.gc_alloc(count * 2 * width);
        for (i, name) in names.into_iter().enumerate() {
            let (value, shared) = self.capture_variable(&name)?;
            let slot = if shared {
                value
            } else {
                let slot = self.gc_alloc(width);
                self.store_shared(slot, value);
                slot
            };
            let key = self.compile_expr(&Value::String(name))?;
            let offset = (i as i64 * 2 * width) as i32;
            self.builder
                .ins()
                .store(MemFlagsData::new(), key, env, offset);
            self.builder
                .ins()
                .store(MemFlagsData::new(), slot, env, offset + width as i32);
        }
        let count = self.builder.ins().iconst(types::I64, count);
        let func = self
            .module
            .declare_func_in_func(self.builtins.funcs.dlisp_callback_eval, self.builder.func);
        let call = self.builder.ins().call(func, &[form, env, count]);
        self.escape_on_thrown(self.builder.inst_results(call)[0])
    }

    pub(super) fn compile_indirect_call(
        &mut self,
        func_var_name: &str,
        list: &[Value],
    ) -> Result<IrValue, String> {
        let closure = self.resolve_variable(func_var_name)?;
        self.compile_closure_call(closure, &list[1..])
    }

    fn compile_closure_call(
        &mut self,
        closure: IrValue,
        arguments: &[Value],
    ) -> Result<IrValue, String> {
        let args = self.compile_list_from_exprs(arguments)?;
        self.call_closure(closure, args, arguments.len())
    }

    pub(super) fn call_closure(
        &mut self,
        closure: IrValue,
        args: IrValue,
        arity: usize,
    ) -> Result<IrValue, String> {
        let count = self.builder.ins().iconst(types::I64, arity as i64);
        let func = self
            .module
            .declare_func_in_func(self.builtins.funcs.dlisp_call_closure, self.builder.func);
        let call = self.builder.ins().call(func, &[closure, args, count]);
        self.escape_on_thrown(self.builder.inst_results(call)[0])
    }

    /// Wraps a user function call result: when the callee (or something it
    /// called) threw, the result is the throw sentinel and execution escapes
    /// to the innermost `try` catch block, or out of the current function.
    pub(crate) fn escape_on_thrown(&mut self, result: IrValue) -> Result<IrValue, String> {
        let sentinel = self.throw_sentinel()?;
        let is_thrown = self.builder.ins().icmp(IntCC::Equal, result, sentinel);

        let catch_block = self.try_frames.last().copied();
        let escape_block = self.builder.create_block();
        let cont_block = self.builder.create_block();
        if let Some(target) = catch_block.filter(|_| self.location.is_none()) {
            self.builder
                .ins()
                .brif(is_thrown, target, &[], cont_block, &[]);
        } else {
            self.builder
                .ins()
                .brif(is_thrown, escape_block, &[], cont_block, &[]);
            self.builder.switch_to_block(escape_block);
            self.builder.seal_block(escape_block);
            self.propagate_throw(result);
        }

        self.builder.switch_to_block(cont_block);
        self.builder.seal_block(cont_block);
        Ok(result)
    }

    pub(crate) fn propagate_throw(&mut self, sentinel: IrValue) {
        if let Some(site) = self.location {
            let data = self
                .module
                .declare_data_in_func(site.file, self.builder.func);
            let path = self.builder.ins().symbol_value(self.ptr_type, data);
            let [line, column, start, end] = [site.line, site.column, site.start, site.end]
                .map(|v| self.builder.ins().iconst(types::I64, v as i64));
            let record = self
                .module
                .declare_func_in_func(self.builtins.funcs.dlisp_record_location, self.builder.func);
            self.builder
                .ins()
                .call(record, &[path, line, column, start, end]);
        }
        if let Some(&target) = self.try_frames.last() {
            self.builder.ins().jump(target, &[]);
        } else {
            self.builder.ins().return_(&[sentinel]);
        }
    }

    fn throw_sentinel(&mut self) -> Result<IrValue, String> {
        let func = self
            .module
            .declare_func_in_func(self.builtins.funcs.dlisp_throw_sentinel, self.builder.func);
        let call = self.builder.ins().call(func, &[]);
        Ok(self.builder.inst_results(call)[0])
    }

    fn compile_quoted_value(&mut self, val: &Value) -> Result<IrValue, String> {
        match val {
            Value::Integer(_)
            | Value::Float(_)
            | Value::Bool(_)
            | Value::Nil
            | Value::Keyword(_)
            | Value::String(_) => self.compile_expr(val),
            Value::Set(_) | Value::Vector(_) | Value::Map(_) | Value::MapLiteral(_) => {
                self.compile_collection(val, Self::compile_quoted_value)
            }
            Value::List(list) => {
                if list.is_empty() {
                    return Ok(self.make_empty_list());
                }
                let mut tail = self.make_nil()?;
                let cons = self
                    .module
                    .declare_func_in_func(self.builtins.funcs.dlisp_make_cons, self.builder.func);
                for item in list.iter().rev() {
                    let head = self.compile_quoted_value(item)?;
                    let call = self.builder.ins().call(cons, &[head, tail]);
                    tail = self.builder.inst_results(call)[0];
                }
                Ok(tail)
            }
            Value::Symbol(s) => {
                // Define symbol data as string
                let mut data_ctx = cranelift_module::DataDescription::new();
                let mut bytes = s.clone().into_bytes();
                bytes.push(0); // Null terminator
                data_ctx.define(bytes.into_boxed_slice());

                let data_id = self
                    .module
                    .declare_anonymous_data(false, false)
                    .map_err(|e| e.to_string())?;

                self.module
                    .define_data(data_id, &data_ctx)
                    .map_err(|e| e.to_string())?;

                let global_val = self.module.declare_data_in_func(data_id, self.builder.func);
                let ptr = self.builder.ins().symbol_value(self.ptr_type, global_val);

                let func = self
                    .module
                    .declare_func_in_func(self.builtins.funcs.dlisp_make_symbol, self.builder.func);
                let call = self.builder.ins().call(func, &[ptr]);
                Ok(self.builder.inst_results(call)[0])
            }
            _ => Err(format!("Unsupported quoted value: {val}")),
        }
    }

    fn compile_function_call(&mut self, op: &str, list: &[Value]) -> Result<IrValue, String> {
        let mut args = vec![self.builder.ins().iconst(self.ptr_type, 0)];

        let (sig, linkage) = if let Some(meta) = self.global_functions.get(op) {
            let supplied = list.len() - 1;
            if supplied < meta.fixed_args.len()
                || (meta.rest_param.is_none() && supplied != meta.fixed_args.len())
            {
                // Use the normal closure ABI so argument effects and throws
                // happen once, before the runtime arity check.
                return self.compile_indirect_call(op, list);
            }
            args.extend(self.compile_call_args(&list[1..], meta)?);
            (meta.signature.clone(), Linkage::Export)
        } else if !self.jit {
            return crate::codegen::forms::try_catch::throw_message(
                self,
                &format!("Undefined symbol: {op}"),
            );
        } else {
            for arg in &list[1..] {
                args.push(self.compile_expr(arg)?);
            }

            let mut sig = self.module.make_signature();
            for _ in &args {
                sig.params.push(AbiParam::new(self.ptr_type));
            }
            sig.returns.push(AbiParam::new(self.ptr_type));
            (sig, Linkage::Import)
        };

        let func_id = self
            .module
            .declare_function(&super::function_symbol(op), linkage, &sig)
            .map_err(|e| e.to_string())?;

        let local_func = self.module.declare_func_in_func(func_id, self.builder.func);
        let call = self.builder.ins().call(local_func, &args);
        let result = self.builder.inst_results(call)[0];
        self.escape_on_thrown(result)
    }

    pub fn compile_top_level_expr(&mut self, expr: &Value) -> Result<IrValue, String> {
        if let Value::List(list) = expr
            && let Some(Value::Symbol(op)) = list.first()
        {
            return match op.as_str() {
                "defun"
                    if let [_, Value::Symbol(name), Value::Symbol(compiled_name)] =
                        list.as_slice() =>
                {
                    let function = self.resolve_global_function(compiled_name)?;
                    self.assign_symbol(name, function)?;
                    Ok(function)
                }
                // Retain the CLI's compile-time diagnostic for an unknown
                // top-level call. Nested expressions can be skipped or caught.
                op if !self.is_variable_bound(op)
                    && !self.global_functions.contains_key(op)
                    && !crate::forms::defun::is_codegen_special_form(op)
                    && !crate::forms::defun::is_interpreter_only_special_form(op)
                    && !crate::codegen::COMPILED_BUILTINS.contains(&op)
                    && dlisp_runtime::builtin_values::id(op).is_none() =>
                {
                    Err(format!("Undefined symbol: {op}"))
                }
                _ => self.compile_expr(expr),
            };
        }
        self.compile_expr(expr)
    }

    fn compile_call_args(
        &mut self,
        args: &[Value],
        meta: &crate::codegen::FunctionMetadata,
    ) -> Result<Vec<IrValue>, String> {
        let mut compiled =
            Vec::with_capacity(meta.fixed_args.len() + usize::from(meta.rest_param.is_some()));
        for arg in &args[..meta.fixed_args.len()] {
            compiled.push(self.compile_expr(arg)?);
        }

        if meta.rest_param.is_some() {
            compiled.push(self.compile_list_from_exprs(&args[meta.fixed_args.len()..])?);
        }

        Ok(compiled)
    }

    pub(super) fn compile_list_from_exprs(&mut self, exprs: &[Value]) -> Result<IrValue, String> {
        let mut values = Vec::with_capacity(exprs.len());
        for expr in exprs {
            values.push(self.compile_expr(expr)?);
            ensure_open_block(self);
        }
        let mut list_val = self.make_nil()?;
        for item in values.into_iter().rev() {
            let func = self
                .module
                .declare_func_in_func(self.builtins.funcs.dlisp_make_cons, self.builder.func);
            let call = self.builder.ins().call(func, &[item, list_val]);
            list_val = self.builder.inst_results(call)[0];
        }
        Ok(list_val)
    }

    pub(super) fn assign_local(&mut self, var: LocalVariable, val: IrValue) {
        if var.shared {
            let slot = self.builder.use_var(var.var);
            self.store_shared(slot, val);
        } else {
            self.builder.def_var(var.var, val);
        }
    }

    fn assign_symbol(&mut self, name: &str, val: IrValue) -> Result<(), String> {
        if let Some(var) = self.local_variable(name) {
            self.assign_local(var, val);
            return Ok(());
        }

        if let Some((addr, shared)) = self.captured_location(name) {
            if shared {
                let slot = self
                    .builder
                    .ins()
                    .load(self.ptr_type, MemFlagsData::new(), addr, 0);
                self.store_shared(slot, val);
            } else {
                self.builder.ins().store(MemFlagsData::new(), val, addr, 0);
            }
            return Ok(());
        }

        if let Some(data_id) = self.global_variables.get(name) {
            let global_val = self
                .module
                .declare_data_in_func(*data_id, self.builder.func);
            let addr = self.builder.ins().symbol_value(self.ptr_type, global_val);
            self.store_shared(addr, val);
            return Ok(());
        }

        Err(format!("Undefined symbol: {}", name))
    }

    fn check_initialized(&mut self, value: IrValue, message: &str) -> Result<(), String> {
        let absent = self.builder.ins().icmp_imm_u(IntCC::Equal, value, 0);
        self.reject_binding(absent, message)
    }

    fn reject_binding(&mut self, absent: IrValue, message: &str) -> Result<(), String> {
        let error = self.builder.create_block();
        let bound = self.builder.create_block();
        self.builder.ins().brif(absent, error, &[], bound, &[]);
        self.builder.switch_to_block(error);
        self.builder.seal_block(error);
        let message = self.compile_expr(&Value::String(message.into()))?;
        crate::codegen::forms::try_catch::throw_value(self, message);
        self.builder.switch_to_block(bound);
        self.builder.seal_block(bound);
        Ok(())
    }

    fn compile_setq(&mut self, list: &[Value]) -> Result<IrValue, String> {
        let args = &list[1..];
        if args.is_empty() || !args.len().is_multiple_of(2) {
            return crate::codegen::forms::try_catch::throw_message(
                self,
                "setq requires pairs of (symbol value) arguments",
            );
        }

        let mut last_val = self.make_nil()?;
        for i in (0..args.len()).step_by(2) {
            let symbol = match &args[i] {
                Value::Symbol(s) => s,
                _ => {
                    return crate::codegen::forms::try_catch::throw_message(
                        self,
                        "setq even arguments must be symbols",
                    );
                }
            };
            let val = self.compile_expr(&args[i + 1])?;
            if !self.jit && !self.is_variable_bound(symbol) {
                return crate::codegen::forms::try_catch::throw_message(
                    self,
                    &format!("Undefined variable '{symbol}'"),
                );
            }
            if self.conditional_globals.contains(symbol) && self.resolves_to_global(symbol) {
                // Preserve the assignment diagnostic even for a skipped defvar.
                let (slot, _) = self.capture_variable(symbol)?;
                let current =
                    self.builder
                        .ins()
                        .atomic_load(self.ptr_type, MemFlagsData::new(), slot);
                self.check_initialized(current, &format!("Undefined variable '{symbol}'"))?;
            }
            self.assign_symbol(symbol, val)?;
            last_val = val;
        }
        Ok(last_val)
    }

    fn compile_defvar(&mut self, list: &[Value]) -> Result<IrValue, String> {
        let args = &list[1..];
        if args.is_empty() || args.len() > 3 {
            return Err(
                "defvar requires 1 to 3 arguments (symbol, [init-value, [doc-string]])".to_string(),
            );
        }

        let symbol_name = match &args[0] {
            Value::Symbol(s) => s,
            _ => return Err("defvar first argument must be a symbol".to_string()),
        };

        // Like the evaluator, skip even the initializer when a lexical
        // binding is visible, regardless of any uninitialized global slot.
        if args.len() >= 2 && !self.has_lexical_binding(symbol_name) {
            let data_id = *self
                .global_variables
                .get(symbol_name)
                .ok_or_else(|| format!("Undefined symbol: {}", symbol_name))?;

            let global_val = self.module.declare_data_in_func(data_id, self.builder.func);
            let addr = self.builder.ins().symbol_value(self.ptr_type, global_val);
            let current = self
                .builder
                .ins()
                .atomic_load(self.ptr_type, MemFlagsData::new(), addr);
            let zero = self.builder.ins().iconst(self.ptr_type, 0);
            let is_unbound = self.builder.ins().icmp(IntCC::Equal, current, zero);

            let store_block = self.builder.create_block();
            let cont_block = self.builder.create_block();
            self.builder
                .ins()
                .brif(is_unbound, store_block, &[], cont_block, &[]);

            self.builder.switch_to_block(store_block);
            let init_val = self.compile_expr(&args[1])?;
            self.store_shared(addr, init_val);
            self.builder.ins().jump(cont_block, &[]);
            self.builder.seal_block(store_block);

            self.builder.switch_to_block(cont_block);
            self.builder.seal_block(cont_block);
        }

        self.compile_quoted_value(&Value::Symbol(symbol_name.clone()))
    }
}
