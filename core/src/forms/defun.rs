use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::forms::registry::FormRegistry;
use crate::interpreter::explanation::{Compilation, JitExplanation};
use crate::jit::JIT;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

mod closure_returns;
pub(crate) use closure_returns::ClosureReturnRegistry;

pub(crate) fn is_codegen_special_form(name: &str) -> bool {
    if crate::forms::records::stream_operation(name).is_some() || is_callback_form(name) {
        return true;
    }
    matches!(
        name,
        "if" | "let"
            | "let*"
            | "lambda"
            | "quote"
            | "setq"
            | "defvar"
            | "progn"
            | "do"
            | "when"
            | "unless"
            | "and"
            | "or"
            | "cond"
            | "while"
            | "dotimes"
            | "dolist"
            | "loop"
            | "recur"
            | "try"
            | "throw"
    )
}

pub(crate) fn is_callback_form(name: &str) -> bool {
    matches!(
        name,
        "spawn"
            | "map"
            | "map-indexed"
            | "apply"
            | "txn-apply"
            | "sort-by"
            | "update"
            | "map-keys"
            | "map-vals"
            | "filter"
            | "reduce"
            | "some"
            | "every"
            | "find"
            | "for-each"
    )
}

/// Forms that cannot be lowered as ordinary calls. Callback eval has
/// a dedicated, checked lowering. Other uses must never become imports.
///
/// The collection higher-order forms
/// lower through runtime builtins and are listed in
/// `crate::codegen::COMPILED_BUILTINS`.
pub(crate) fn is_interpreter_only_special_form(name: &str) -> bool {
    matches!(
        name,
        "eval" | "macroexpand" | "load" | "require" | "import" | "export" | "defmacro"
    )
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum GateFailure<'a> {
    Unsupported(&'a str),
    Unresolved(&'a str),
    UnresolvedValue(&'a str),
    UnsupportedValue(&'a str),
    UncompiledDependency(&'a str),
}

impl std::fmt::Display for GateFailure<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(name) => write!(f, "unsupported call: {name}"),
            Self::Unresolved(name) => write!(f, "unresolved call: {name}"),
            Self::UnresolvedValue(name) => write!(f, "unresolved value: {name}"),
            Self::UnsupportedValue(name) => write!(f, "unsupported value: {name}"),
            Self::UncompiledDependency(name) => write!(f, "uncompiled dependency: {name}"),
        }
    }
}

/// Collects the variable names bound by a destructuring pattern.
pub(crate) fn collect_pattern_names(pattern: &Value, out: &mut impl Extend<String>) {
    match pattern {
        Value::Symbol(s) if s != "&rest" => out.extend([s.clone()]),
        Value::List(items) => {
            for item in items {
                collect_pattern_names(item, out);
            }
        }
        _ => {}
    }
}

/// Both the JIT gate and closure capture analysis must stop at syntax
/// errors that lower to an unconditional throw. Otherwise even an unused
/// identifier can become a linker import. Keep all earlier side effects.
pub(crate) fn analyzed_args<'a>(op: &str, args: &'a [Value]) -> &'a [Value] {
    match op {
        "if" if args.len() < 2 => &[],
        "if" => &args[..args.len().min(3)],
        "throw" if args.len() != 1 => &[],
        "let" | "let*" if !matches!(args.first(), Some(Value::List(_) | Value::Nil)) => &[],
        "try"
            if matches!(args.last(), Some(Value::List(clause))
            if matches!(clause.first(), Some(Value::Symbol(name)) if name == "catch")
            && !matches!(clause.get(1), Some(Value::Symbol(_)))) =>
        {
            &[]
        }
        "setq" => {
            let (pairs, tail) = args.as_chunks::<2>();
            if !tail.is_empty() {
                return &[];
            }
            let valid = pairs
                .iter()
                .take_while(|[name, _]| matches!(name, Value::Symbol(_)))
                .count();
            &args[..2 * valid]
        }
        "cond" => {
            let valid = args
                .iter()
                .take_while(|clause| matches!(clause, Value::List(items) if !items.is_empty()))
                .count();
            &args[..valid]
        }
        _ => args,
    }
}

/// Collect the names of a binding pattern. An invalid pattern stops the
/// analysis *after* its initializer, just as it does at run time.
pub(crate) fn collect_binding_names(pattern: &Value, out: &mut impl Extend<String>) -> bool {
    match pattern {
        Value::Symbol(name) => out.extend([name.clone()]),
        Value::List(items) => {
            for (index, item) in items.iter().enumerate() {
                if matches!(item, Value::Symbol(s) if s == "&rest") {
                    return index + 2 == items.len()
                        && collect_binding_names(&items[index + 1], out);
                }
                if !collect_binding_names(item, out) {
                    return false;
                }
            }
        }
        _ => return false,
    }
    true
}

#[derive(Clone, Copy)]
struct JitGate<'a> {
    registry_callback: bool,
    quoted: bool,
    jit: &'a JIT,
    current_func: &'a str,
    env: &'a Environment,
    pending_functions: &'a HashSet<String>,
    forms: Option<&'a FormRegistry>,
}

// A quoted form is executable syntax here. The gate, binding analysis
// and lowering must all inspect the same expression.
pub(crate) fn quoted_eval(args: &[Value]) -> Option<&Value> {
    let [Value::List(items)] = args else {
        return None;
    };
    match items.as_slice() {
        [Value::Symbol(op), form] if op == "quote" => Some(form),
        _ => None,
    }
}

pub(crate) fn can_compile_adapter(
    jit: &JIT,
    env: &Environment,
    expr: &Value,
    registry_callback: bool,
) -> bool {
    let gate = JitGate {
        registry_callback,
        quoted: false,
        jit,
        env,
        current_func: "",
        pending_functions: &HashSet::new(),
        forms: None,
    };
    find_uncompiled_call(&gate, expr, &[]).is_none()
}

fn find_uncompiled_call<'a>(
    gate: &JitGate<'_>,
    expr: &'a Value,
    locals: &[String],
) -> Option<GateFailure<'a>> {
    match expr {
        Value::List(items) => {
            if items.is_empty() {
                return None;
            }

            let mut operands = items.as_slice();
            if let Value::Symbol(op) = &items[0] {
                operands = analyzed_args(op, &items[1..]);
                if op == "quote" {
                    return None;
                }

                if gate.quoted {
                    // The original macro expansion skipped this quoted data.
                    // Do not inline declarations, macros or protected writes.
                    if matches!(
                        op.as_str(),
                        "defvar" | "defun" | "recur" | "lambda" | "spawn"
                    ) || matches!(gate.env.get(op), Some(Value::Macro { .. }))
                        || gate.env.with_imports(|imports| {
                            imports
                                .validate(op, &items[1..], |name| locals.iter().any(|n| n == name))
                                .is_err()
                        })
                    {
                        return Some(GateFailure::Unsupported(op));
                    }
                }
                if op == "eval" {
                    let [arg] = operands else {
                        return Some(GateFailure::Unsupported(op));
                    };
                    if gate.env.compilation_sources.is_some()
                        || !gate.env.with_imports(|imports| imports.registry_writers)
                    {
                        return Some(GateFailure::Unsupported(op));
                    }
                    if let Some(form) = quoted_eval(operands) {
                        return find_uncompiled_call(
                            &JitGate {
                                quoted: true,
                                ..*gate
                            },
                            form,
                            locals,
                        );
                    }
                    // A general evaluator call must retain the full language.
                    // Only the stored callback uses the runtime syntax subset.
                    if !gate.registry_callback {
                        return Some(GateFailure::Unsupported(op));
                    }
                    return find_uncompiled_call(gate, arg, locals);
                }

                if op == "defvar" && gate.current_func.is_empty() {
                    // Adapter execution must never bypass evaluator declarations.
                    return Some(GateFailure::Unsupported(op));
                }
                if op == "defvar" {
                    // Match capture analysis and lowering: a visible local
                    // suppresses the initializer and all of its dependencies.
                    if let Some(Value::Symbol(name)) = items.get(1)
                        && locals.contains(name)
                    {
                        return None;
                    }
                    return items
                        .get(2)
                        .and_then(|v| find_uncompiled_call(gate, v, locals));
                }

                // Each cond clause is a test followed by expressions, not a call.
                if op == "cond" {
                    return operands.iter().find_map(|clause| match clause {
                        Value::List(items) => items
                            .iter()
                            .find_map(|expr| find_uncompiled_call(gate, expr, locals)),
                        _ => None,
                    });
                }

                // Binding heads are names, not calls. `let` initializers
                // see the outer scope; `let*` sees earlier bindings too.
                if op == "let" || op == "let*" {
                    let mut inner_locals: Vec<String> = locals.to_vec();
                    if let Some(Value::List(bindings)) = operands.first() {
                        for binding in bindings {
                            let Value::List(pair) = binding else {
                                return None;
                            };
                            let [pattern, init] = pair.as_slice() else {
                                return None;
                            };
                            if let Some(target) = find_uncompiled_call(
                                gate,
                                init,
                                if op == "let*" { &inner_locals } else { locals },
                            ) {
                                return Some(target);
                            }
                            if !collect_binding_names(pattern, &mut inner_locals) {
                                return None;
                            }
                        }
                    }
                    for item in operands.iter().skip(1) {
                        if let Some(target) = find_uncompiled_call(gate, item, &inner_locals) {
                            return Some(target);
                        }
                    }
                    return None;
                }

                // `loop`: flat name/init bindings introduce locals for the body.
                if op == "loop" {
                    let mut inner_locals: Vec<String> = locals.to_vec();
                    // Invalid headers lower to a throw before any child expression.
                    for (name, init) in crate::forms::loop_expr::loop_bindings(&items[1..]).ok()? {
                        if let Some(target) = find_uncompiled_call(gate, init, locals) {
                            return Some(target);
                        }
                        inner_locals.push(name.clone());
                    }
                    for item in items.iter().skip(2) {
                        if let Some(target) = find_uncompiled_call(gate, item, &inner_locals) {
                            return Some(target);
                        }
                    }
                    return None;
                }

                // Counted-loop binding lists contain a name and an expression,
                // not a function call. The iteration variable is body-local.
                if op == "dotimes" || op == "dolist" {
                    let (name, init) = if op == "dotimes" {
                        crate::forms::dotimes::binding(&items[1..])
                    } else {
                        crate::forms::dolist::binding(&items[1..])
                    }
                    .ok()?;
                    if let Some(target) = find_uncompiled_call(gate, init, locals) {
                        return Some(target);
                    }
                    let mut inner_locals = locals.to_vec();
                    inner_locals.push(name.clone());
                    return items
                        .iter()
                        .skip(2)
                        .find_map(|item| find_uncompiled_call(gate, item, &inner_locals));
                }

                // `lambda`: parameters are locals of the lambda body.
                if op == "lambda" {
                    let (names, rest) = crate::forms::lambda::parameters(operands).ok()?;
                    let mut inner_locals = locals.to_vec();
                    inner_locals.extend(names);
                    inner_locals.extend(rest);
                    for item in items.iter().skip(2) {
                        if let Some(target) = find_uncompiled_call(gate, item, &inner_locals) {
                            return Some(target);
                        }
                    }
                    return None;
                }

                // `try`: the trailing `(catch var handler...)` clause is
                // structure, not a call. The catch variable is a local of
                // the handler body; the try body and handler body are
                // scanned as expressions.
                if op == "try" {
                    let mut body_items = operands;
                    if let Some(Value::List(last_list)) = body_items.last()
                        && !last_list.is_empty()
                        && matches!(&last_list[0], Value::Symbol(s) if s == "catch")
                    {
                        let mut inner_locals: Vec<String> = locals.to_vec();
                        if let Some(Value::Symbol(var)) = last_list.get(1) {
                            inner_locals.push(var.clone());
                        }
                        for item in last_list.iter().skip(2) {
                            if let Some(target) = find_uncompiled_call(gate, item, &inner_locals) {
                                return Some(target);
                            }
                        }
                        body_items = &body_items[..body_items.len() - 1];
                    }
                    for item in body_items {
                        if let Some(target) = find_uncompiled_call(gate, item, locals) {
                            return Some(target);
                        }
                    }
                    return None;
                }

                if op != gate.current_func
                    && !is_codegen_special_form(op)
                    && !locals.contains(op)
                    && !gate.jit.has_global(op, gate.env)
                {
                    match gate.env.get(op) {
                        Some(Value::UserFunc {
                            jit_code: Some(code),
                            ..
                        }) => {
                            if !gate.jit.has_compiled_binding(op, code) {
                                return Some(GateFailure::UncompiledDependency(op));
                            }
                            if gate.jit.stores_in_registry(code) {
                                // Only a direct lambda is known to be the value
                                // passed to registration. A nested lambda might
                                // run immediately while computing that argument.
                                return operands.iter().find_map(|arg| {
                                    let direct = matches!(arg, Value::List(items)
                                        if matches!(items.first(), Some(Value::Symbol(s)) if s == "lambda"));
                                    let inner = JitGate { registry_callback: direct, ..*gate };
                                    find_uncompiled_call(&inner, arg, locals)
                                });
                            }
                        }
                        Some(Value::Macro { .. }) => {}
                        Some(Value::NativeFunc(_)) => {
                            if !crate::codegen::COMPILED_BUILTINS.contains(&op.as_str()) {
                                return Some(GateFailure::Unsupported(op));
                            }
                        }
                        Some(Value::UserFunc { jit_code: None, .. }) => {
                            if !gate.pending_functions.contains(op) {
                                return Some(GateFailure::UncompiledDependency(op));
                            }
                        }
                        None => {
                            // Names lowered directly by codegen (e.g. the
                            // higher-order forms registered only in the
                            // interpreter registry) need no env binding.
                            if !crate::codegen::COMPILED_BUILTINS.contains(&op.as_str()) {
                                return Some(
                                    if is_interpreter_only_special_form(op)
                                        || gate.forms.is_some_and(|forms| forms.get(op).is_some())
                                    {
                                        GateFailure::Unsupported(op)
                                    } else {
                                        GateFailure::Unresolved(op)
                                    },
                                );
                            }
                        }
                        Some(_) => return Some(GateFailure::UnsupportedValue(op)),
                    }
                }
            }

            // Call heads use the lowering rules above. In value position a
            // symbol needs a closure or a local binding, not a direct call.
            operands
                .iter()
                .find_map(|item| find_uncompiled_call(gate, item, locals))
        }
        Value::Symbol(name)
            if name != gate.current_func
                && !locals.contains(name)
                && !gate.jit.has_global(name, gate.env) =>
        {
            match gate.env.get(name) {
                Some(Value::UserFunc {
                    jit_code: Some(code),
                    ..
                }) if gate.jit.has_compiled_binding(name, code) => None,
                Some(Value::UserFunc { .. }) if gate.pending_functions.contains(name) => None,
                Some(Value::UserFunc { .. }) => Some(GateFailure::UncompiledDependency(name)),
                Some(Value::NativeFunc(_))
                    if matches!(name.as_str(), "json-parse" | "json-stringify")
                        || dlisp_runtime::builtin_values::id(name).is_some() =>
                {
                    None
                }
                None => Some(GateFailure::UnresolvedValue(name)),
                Some(_) => Some(GateFailure::UnsupportedValue(name)),
            }
        }
        Value::Vector(items) => items
            .iter()
            .find_map(|item| find_uncompiled_call(gate, item, locals)),
        Value::Map(_) | Value::MapLiteral(_) => {
            let mut failures = expr.map_entries().filter_map(|(k, v)| {
                find_uncompiled_call(gate, k, locals)
                    .or_else(|| find_uncompiled_call(gate, v, locals))
            });
            if gate.forms.is_some() {
                // Map iteration order does not affect eligibility. Pick a stable
                // reason for the report even when multiple entries block JIT.
                failures.min()
            } else {
                failures.next()
            }
        }
        _ => None,
    }
}

// Imported constants have no JIT slots. Bind only free imported constants
// in an outer lexical scope of the compiled body. Keep the evaluator's AST
// and its source spans intact, and never substitute a local value as syntax.
fn compilation_body<'a>(
    body: &'a [Value],
    locals: &[String],
    env: &Environment,
) -> std::borrow::Cow<'a, [Value]> {
    use std::borrow::Cow;
    if env.imports.published.is_empty() {
        return Cow::Borrowed(body);
    }
    let bindings: Vec<_> = crate::codegen::forms::binding_uses::free_variables(body, locals)
        .into_iter()
        .filter(|name| env.imports.published.contains(name))
        .filter_map(|name| match env.get(&name) {
            None | Some(Value::UserFunc { .. }) => None,
            Some(value) => Some(Value::list(vec![Value::Symbol(name), value])),
        })
        .collect();
    if bindings.is_empty() {
        return Cow::Borrowed(body);
    }
    let mut form = vec![Value::Symbol("let".into()), Value::List(bindings.into())];
    form.extend_from_slice(body);
    Cow::Owned(vec![Value::List(form.into())])
}

#[cfg(test)]
thread_local! { static RETRY_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

pub(super) fn retry_pending_jit_functions(
    jit: &mut JIT,
    explanation: Option<(&JitExplanation, &FormRegistry)>,
    env: &mut Rc<RefCell<Environment>>,
    changed: &str,
    transitive: bool,
) {
    let affected =
        env.borrow_mut()
            .pending_jit
            .take_affected(changed, transitive, explanation.is_some());
    if affected.is_empty() {
        return;
    }
    let candidates: Vec<crate::ast::FuncDef> = {
        let borrowed = env.borrow();
        affected
            .iter()
            .filter_map(|name| match borrowed.values.get(name)? {
                Value::UserFunc {
                    args,
                    rest_param,
                    body,
                    jit_code: None,
                    ..
                } => {
                    let mut locals = args.clone();
                    locals.extend(rest_param.iter().cloned());
                    Some((
                        name.clone(),
                        args.clone(),
                        rest_param.clone(),
                        compilation_body(body, &locals, &borrowed).into_owned(),
                    ))
                }
                _ => None,
            })
            .collect()
    };

    // Iteratively shrink the candidate set until it reaches a fixed point:
    // a candidate stays compilable only while every call target it
    // references is itself compilable in the same batch. Without this loop
    // a candidate could pass the gate while calling another that was
    // rejected (e.g. one containing an unlowerable form), and codegen would
    // emit an import for the rejected function that no module defines,
    // panicking at finalize time.
    let mut selected: HashSet<String> = candidates
        .iter()
        .map(|(name, _, _, _)| name.clone())
        .collect();
    loop {
        let borrowed = env.borrow();
        let next: HashSet<String> = candidates
            .iter()
            .filter(|(name, args, rest_param, body)| {
                if !selected.contains(name) {
                    return false;
                }
                #[cfg(test)]
                RETRY_CHECKS.set(RETRY_CHECKS.get() + 1);
                let mut locals = args.clone();
                locals.extend(rest_param.iter().cloned());
                let gate = JitGate {
                    registry_callback: false,
                    quoted: false,
                    jit,
                    current_func: name,
                    env: &borrowed,
                    pending_functions: &selected,
                    forms: explanation.map(|(_, forms)| forms),
                };
                if let Some(failure) = body
                    .iter()
                    .find_map(|expr| find_uncompiled_call(&gate, expr, &locals))
                {
                    if let Some((explanation, _)) = explanation {
                        explanation.record(env, name, Compilation::Blocked(failure.to_string()));
                    }
                    false
                } else {
                    true
                }
            })
            .map(|(name, _, _, _)| name.clone())
            .collect();
        drop(borrowed);
        if next == selected {
            break;
        }
        selected = next;
    }

    let defs: Vec<_> = candidates
        .into_iter()
        .filter(|(name, _, _, _)| selected.contains(name))
        .collect();

    // Only functions linked to one another need to be compiled together.
    // An invalid body must not poison other forward references.
    let mut groups: Vec<(HashSet<String>, Vec<crate::ast::FuncDef>)> = Vec::new();
    for def in defs {
        let (name, args, rest, body) = &def;
        let mut locals = args.clone();
        locals.extend(rest.iter().cloned());
        let mut links: HashSet<_> =
            crate::codegen::forms::binding_uses::free_variables(body, &locals)
                .into_iter()
                .filter(|s| selected.contains(s))
                .collect();
        links.insert(name.clone());
        let mut group = vec![def];
        for i in (0..groups.len()).rev() {
            if !links.is_disjoint(&groups[i].0) {
                let (names, linked) = groups.swap_remove(i);
                links.extend(names);
                group.extend(linked);
            }
        }
        groups.push((links, group));
    }
    for (_, group) in groups {
        compile_group(jit, explanation, env, group, true);
    }
}

pub(crate) fn compile_group(
    jit: &mut JIT,
    explanation: Option<(&JitExplanation, &FormRegistry)>,
    env: &mut Rc<RefCell<Environment>>,
    mut defs: Vec<crate::ast::FuncDef>,
    retried: bool,
) {
    let mut aliases = std::collections::HashMap::new();
    for (name, args, rest_param, _) in &mut defs {
        env.borrow_mut().pending_jit.remove(name);
        if jit.declared_slot(name) {
            let original = std::mem::replace(name, jit.fresh_name());
            aliases.insert(name.clone(), original);
        }
        jit.register_signature(name, args, rest_param.clone());
    }

    let mut layouts = Vec::new();
    let entries = match jit.compile_pending(&defs, &mut layouts) {
        Ok(compiled) => compiled,
        Err(error) => {
            if let Some((explanation, _)) = explanation {
                for (name, _, _, _) in &defs {
                    let name = aliases.get(name).unwrap_or(name);
                    let failure = if defs.len() == 1 {
                        Compilation::Failed(error.clone())
                    } else {
                        Compilation::BatchFailed(error.clone())
                    };
                    explanation.record(env, name, failure);
                }
            }
            return;
        }
    };
    // Retrying compilation does not rebind the function. Preserve the
    // captured environment and any source spans recorded for this binding.
    let mut compiled = Vec::with_capacity(entries.len());
    for ((mut name, code_ptr), forms) in entries.into_iter().zip(layouts) {
        if let Some(original) = aliases.remove(&name) {
            if let Err(error) =
                jit.publish_function(&original, &name, code_ptr as usize, &mut env.borrow_mut())
            {
                if let Some((explanation, _)) = explanation {
                    explanation.record(env, &original, Compilation::Failed(error));
                }
                continue;
            }
            name = original;
        }
        let mut bindings = env.borrow_mut();
        if let Some(Value::UserFunc { jit_code, .. }) = bindings.values.get_mut(&name) {
            *jit_code = Some(code_ptr as usize);
        }
        drop(bindings);
        jit.bind_definition(&name, code_ptr as usize, env, forms);
        compiled.push((name, code_ptr));
    }
    closure_returns::record(
        &jit.closure_returns,
        &env.borrow(),
        compiled
            .iter()
            .map(|(name, code)| (name.as_str(), *code as usize)),
    );
    if let Some((explanation, _)) = explanation {
        for (name, code_ptr) in &compiled {
            explanation.record(
                env,
                name,
                Compilation::Compiled {
                    code: *code_ptr as usize,
                    retried,
                },
            );
        }
    }
}

pub fn defun(
    jit: &mut JIT,
    args: &[Value],
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Option<Value>, EvalFailure> {
    defun_with_explanation(jit, None, None, args, env)
}

pub(crate) fn defun_with_explanation(
    jit: &mut JIT,
    batch: Option<&mut Vec<crate::ast::FuncDef>>,
    explanation: Option<(&JitExplanation, &FormRegistry)>,
    args: &[Value],
    env: &mut Rc<RefCell<Environment>>,
) -> Result<Option<Value>, EvalFailure> {
    if args.len() < 3 {
        return Err("defun requires at least 3 arguments".to_string().into());
    }
    let func_name = match &args[0] {
        Value::Symbol(n) => n.clone(),
        _ => return Err("defun name must be a symbol".to_string().into()),
    };
    let params = match &args[1] {
        Value::List(l) => l,
        _ => return Err("defun args must be a list".to_string().into()),
    };
    let mut arg_names = Vec::new();
    let mut rest_param = None;
    let mut i = 0;
    while i < params.len() {
        match &params[i] {
            Value::Symbol(n) if n == "&rest" => {
                if i + 1 >= params.len() {
                    return Err("&rest requires a parameter name".to_string().into());
                }
                match &params[i + 1] {
                    Value::Symbol(rest_name) => {
                        rest_param = Some(rest_name.clone());
                    }
                    _ => return Err("&rest parameter must be a symbol".to_string().into()),
                }
                if i + 2 < params.len() {
                    return Err("&rest parameter must be last in the parameter list"
                        .to_string()
                        .into());
                }
                break;
            }
            Value::Symbol(n) => arg_names.push(n.clone()),
            _ => return Err("defun arg must be a symbol".to_string().into()),
        }
        i += 1;
    }
    let body = args[2..].to_vec();

    // The AOT compiler emits its own code for these library functions.
    if env.borrow().interpret_library_definitions {
        let function = Value::UserFunc {
            args: arg_names,
            rest_param,
            body,
            jit_code: None,
            env: Some(env.clone()),
        };
        env.borrow_mut().set(func_name.clone(), function);
        return Ok(Some(Value::Symbol(func_name)));
    }

    // On first redefinition, preserve the original entry and its ABI.
    // Future callers (including recursion) can load the new target from
    // the slot, while direct callers compiled earlier recheck their links.
    jit.prepare_redefinition(&func_name, &mut env.borrow_mut())?;
    if !jit.declared_slot(&func_name) {
        jit.register_signature(&func_name, &arg_names, rest_param.clone());
    }

    let mut locals = arg_names.clone();
    locals.extend(rest_param.iter().cloned());
    let compiled_body = compilation_body(&body, &locals, &env.borrow());
    let failure = {
        let borrowed = env.borrow();
        let gate = JitGate {
            registry_callback: false,
            quoted: false,
            jit,
            current_func: &func_name,
            env: &borrowed,
            pending_functions: &HashSet::new(),
            forms: explanation.map(|(_, forms)| forms),
        };
        compiled_body
            .iter()
            .find_map(|expr| find_uncompiled_call(&gate, expr, &locals))
    };
    // Cranelift definitions are immutable. Rebinding a published name
    // creates a new body and retargets its slot after compilation.
    let symbol = if jit.declared_slot(&func_name) {
        let symbol = jit.fresh_name();
        jit.register_signature(&symbol, &arg_names, rest_param.clone());
        symbol
    } else {
        func_name.clone()
    };
    let retry = matches!(
        failure,
        Some(
            GateFailure::Unresolved(_)
                | GateFailure::UnresolvedValue(_)
                | GateFailure::UncompiledDependency(_)
        )
    );
    // A missing name cannot close a cycle. Avoid walking back up the
    // entire waiting chain as each next unresolved function is added.
    let missing = matches!(
        failure,
        Some(GateFailure::Unresolved(_) | GateFailure::UnresolvedValue(_))
    );
    let mut layout = Vec::new();
    let (jit_code, compilation) = if let Some(failure) = failure {
        (
            None,
            explanation.map(|_| Compilation::Blocked(failure.to_string())),
        )
    } else if let Some(batch) = batch {
        batch.push((
            symbol.clone(),
            arg_names.clone(),
            rest_param.clone(),
            compiled_body.into_owned(),
        ));
        (None, None)
    } else {
        match jit.compile_definition(&symbol, &arg_names, rest_param.clone(), &compiled_body) {
            Ok((code, forms)) => {
                layout = forms;
                let code = code as usize;
                (
                    Some(code),
                    Some(Compilation::Compiled {
                        code,
                        retried: false,
                    }),
                )
            }
            Err(error) => (None, Some(Compilation::Failed(error))),
        }
    };

    let dependencies =
        retry.then(|| crate::codegen::forms::binding_uses::free_variables(&body, &locals));
    let func = Value::UserFunc {
        args: arg_names,
        rest_param,
        body,
        jit_code,
        env: Some(env.clone()),
    };
    env.borrow_mut().set(func_name.clone(), func);
    if let Some(dependencies) = dependencies {
        env.borrow_mut()
            .pending_jit
            .insert(func_name.clone(), dependencies);
    }
    if let Some(code) = jit_code {
        jit.bind_definition(&func_name, code, env, layout);
        if env.borrow().has_loaded_module("clojure") || jit.declared_slot(&func_name) {
            jit.publish_function(&func_name, &symbol, code, &mut env.borrow_mut())?;
        }
        closure_returns::record(
            &jit.closure_returns,
            &env.borrow(),
            [(func_name.as_str(), code)],
        );
    }
    if jit_code.is_none() {
        env.borrow_mut().unpublish(&func_name);
    }
    if let (Some((explanation, _)), Some(compilation)) = (explanation, compilation) {
        explanation.record(env, &func_name, compilation);
    }
    retry_pending_jit_functions(jit, explanation, env, &func_name, !missing);
    Ok(Some(Value::Symbol(func_name)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::Interpreter;
    use crate::jit_runner::{JitCall, invoke_jit_function};
    use crate::{interpreter::default_env, parser::parse};

    #[tokio::test]
    async fn retry_follows_implicit_publication_and_reactivated_slots() {
        for source in [
            "(defun f () n) (defvar n (lambda () (eval '(+ 2 3))))
             (setq n 42) (defun use-n () n)",
            "(defun init () n) (defvar n 1) (setq n (lambda () (undef)))
             (defun f () n) (setq n 42) (defun unrelated () 1)",
        ] {
            let mut env = default_env();
            let mut interpreter = Interpreter::new();
            for form in parse(source).unwrap() {
                interpreter.eval(form, &mut env).await.unwrap();
            }
            assert!(
                matches!(
                    env.borrow().get("f"),
                    Some(Value::UserFunc {
                        jit_code: Some(_),
                        ..
                    })
                ),
                "{source}"
            );
            assert_eq!(
                interpreter
                    .eval(parse("(f)").unwrap().remove(0), &mut env)
                    .await
                    .unwrap(),
                Value::Integer(42)
            );
        }
    }

    #[tokio::test]
    async fn shadowed_defvar_does_not_wait_for_its_initializer() {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        let source = "(defun f (x) (defvar x (later)) x) (f 9)";
        let mut forms = parse(source).unwrap();
        interpreter.eval(forms.remove(0), &mut env).await.unwrap();
        assert!(matches!(
            env.borrow().get("f"),
            Some(Value::UserFunc {
                jit_code: Some(_),
                ..
            })
        ));
        assert_eq!(
            interpreter.eval(forms.remove(0), &mut env).await.unwrap(),
            Value::Integer(9)
        );
    }

    #[tokio::test]
    async fn pending_chain_only_rechecks_affected_functions() {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        RETRY_CHECKS.set(0);
        for i in 0..48 {
            let source = format!("(defun f{i} () (f{}))", i + 1);
            interpreter
                .eval(parse(&source).unwrap().remove(0), &mut env)
                .await
                .unwrap();
        }
        let checks = RETRY_CHECKS.get();
        for form in parse("(defun unrelated () 1) (defvar unrelated-value 2)").unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        assert_eq!(RETRY_CHECKS.get(), checks, "unrelated names woke the chain");
        for form in parse("(defun f48 () answer) (defvar answer 42)").unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        assert!(RETRY_CHECKS.get() <= 2 * 49);
        for i in 0..=48 {
            assert!(matches!(
                env.borrow().get(&format!("f{i}")),
                Some(Value::UserFunc {
                    jit_code: Some(_),
                    ..
                })
            ));
        }
        assert_eq!(
            interpreter
                .eval(parse("(f0)").unwrap().remove(0), &mut env)
                .await
                .unwrap(),
            Value::Integer(42)
        );
    }

    #[tokio::test]
    async fn pending_cycle_waits_for_all_dependencies_and_discards_old_edges() {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        let source = "(defun a (x) (stale)) (defun a (x) (if x (b) 42))
                      (defun b () (a false) answer) (defvar stale 10)";
        for form in parse(source).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        assert!(!env.borrow().published("stale"));
        for name in ["a", "b"] {
            assert!(matches!(
                env.borrow().get(name),
                Some(Value::UserFunc { jit_code: None, .. })
            ));
        }
        for form in parse("(defvar answer 42)").unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for name in ["a", "b"] {
            assert!(matches!(
                env.borrow().get(name),
                Some(Value::UserFunc {
                    jit_code: Some(_),
                    ..
                })
            ));
        }
        assert_eq!(
            interpreter
                .eval(parse("(a true)").unwrap().remove(0), &mut env)
                .await
                .unwrap(),
            Value::Integer(42)
        );
    }

    #[tokio::test]
    async fn forward_function_values_compile_after_the_definition() {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        let forms = parse("(defun caller () (map inc [1 2])) (defun inc (x) (+ x 1))").unwrap();
        for form in forms {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for name in ["inc", "caller"] {
            let Some(Value::UserFunc { jit_code, .. }) = env.borrow().get(name) else {
                panic!("missing {name}");
            };
            assert!(jit_code.is_some(), "{name} must compile");
        }
    }

    #[test]
    fn jit_gate_finds_unsupported_calls_in_scoped_forms() {
        let env = default_env();
        let native = env.borrow().get("abs").unwrap();
        env.borrow_mut().set("test-native".into(), native);
        for source in [
            "(let ((x (test-native -1))) x)",
            "(let ((x 1) (y (test-native -1))) y)",
            "(let ((x 1)) x (test-native -1))",
            "(let* ((x 1) (y (test-native -1))) y)",
            "(lambda (x) x (test-native -1))",
            "(loop (x (test-native -1)) x)",
            "(loop (x 1) x (test-native -1))",
            "(try (test-native -1) (catch e (error-value e)))",
            "(try 1 (test-native -1) (catch e 0))",
            "(try 1 (catch e e (test-native -1)))",
            "(cond (true (test-native -1)))",
            "(cond ((test-native -1) 1))",
            "(dotimes (i (test-native -1)) i)",
            "(dotimes (i 1) i (test-native -1))",
            "(dolist (x (list (test-native -1))) x)",
            "(dolist (x '(1)) x (test-native -1))",
        ] {
            let expr = parse(source).unwrap().remove(0);
            assert_eq!(
                find_uncompiled_call(
                    &JitGate {
                        registry_callback: false,
                        quoted: false,
                        jit: &JIT::default(),
                        current_func: "probe",
                        env: &env.borrow(),
                        pending_functions: &HashSet::new(),
                        forms: None,
                    },
                    &expr,
                    &[]
                ),
                Some(GateFailure::Unsupported("test-native")),
                "{source}"
            );
        }
    }

    #[test]
    fn jit_gate_respects_sequential_binding_scope() {
        let env = default_env();
        let native = env.borrow().get("abs").unwrap();
        env.borrow_mut().set("test-native".into(), native);
        for source in [
            "(let* ((f (lambda () 1)) (x (f))) x)",
            "(let* ((test-native (lambda (x) x)) (x (test-native 1))) x)",
        ] {
            let expr = parse(source).unwrap().remove(0);
            assert_eq!(
                find_uncompiled_call(
                    &JitGate {
                        registry_callback: false,
                        quoted: false,
                        jit: &JIT::default(),
                        current_func: "probe",
                        env: &env.borrow(),
                        pending_functions: &HashSet::new(),
                        forms: None,
                    },
                    &expr,
                    &[]
                ),
                None,
                "{source}"
            );
        }
        for source in [
            "(let ((test-native (lambda (x) x)) (x (test-native 1))) x)",
            "(let* ((test-native (test-native 1))) test-native)",
            "(loop (test-native (test-native 1)) test-native)",
            "(loop (test-native (lambda (x) x) x (test-native 1)) x)",
        ] {
            let expr = parse(source).unwrap().remove(0);
            assert_eq!(
                find_uncompiled_call(
                    &JitGate {
                        registry_callback: false,
                        quoted: false,
                        jit: &JIT::default(),
                        current_func: "probe",
                        env: &env.borrow(),
                        pending_functions: &HashSet::new(),
                        forms: None,
                    },
                    &expr,
                    &[]
                ),
                Some(GateFailure::Unsupported("test-native")),
                "{source}"
            );
        }
    }

    #[tokio::test]
    async fn jit_return_gate_checks_only_arguments_that_reach_the_result() {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        for form in parse(
            "(defun choose (ignored result) result)
             (defun numeric () (choose nil 17))
             (defun ignored-closure () (choose (lambda () 7) 23))
             (defun local-ignored-closure ()
               (let ((select (lambda (ignored result) result))) (select (lambda () 7) 31)))
             (defun returned-closure () (choose 17 (lambda () 7)))
             (defun callback-number () (let ((f (lambda () 43))) (f)))
             (defun branch-return ()
               (let ((v nil)) (if true (setq v (lambda () 7)) nil) v))
             (defun captured-return ()
               (let* ((x nil) (read-x (lambda () x))) (setq x (lambda () 7)) (read-x)))
             (defun branch-number ()
               (let ((v 0)) (if true (setq v 53) (setq v 59)) v))
             (defun captured-number ()
               (let* ((x nil) (ignored (setq x 61)) (read-x (lambda () x))) (read-x)))
             (defun shadowed-number ()
               (let* ((x 67) (read-x (lambda () x)))
                 (let ((x nil)) (if true (setq x (lambda () 7)) nil) (read-x))))
             (defun condition-number () (cond ((lambda () 7) 37)))
             (defun loop-number ()
               (loop [value 0 ignored nil n 0]
                 (if (< n 2) (recur (+ value 2) (lambda () 7) (+ n 1)) value)))
             (defun catch-number ()
               (try (try (throw (lambda () 7)) (catch err 47)) (catch outer outer)))",
        )
        .unwrap()
        {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for (name, expected) in [
            ("numeric", Some(17)),
            ("ignored-closure", Some(23)),
            ("local-ignored-closure", Some(31)),
            ("returned-closure", None),
            ("callback-number", Some(43)),
            ("branch-return", None),
            ("captured-return", None),
            ("branch-number", Some(53)),
            ("captured-number", Some(61)),
            ("shadowed-number", Some(67)),
            ("condition-number", Some(37)),
            ("loop-number", Some(4)),
            ("catch-number", Some(47)),
        ] {
            let Some(Value::UserFunc {
                jit_code: Some(code),
                ..
            }) = env.borrow().get(name)
            else {
                panic!("{name} must compile");
            };
            assert_eq!(
                interpreter.jit.returns_closure(code),
                expected.is_none(),
                "{name}"
            );
            if let Some(expected) = expected {
                let result = unsafe { invoke_jit_function(code as *const u8, 0, false, &[]) };
                assert!(
                    matches!(result, JitCall::Returned(Value::Integer(n)) if n == expected),
                    "{name}"
                );
            }
        }

        interpreter
            .eval(
                parse(
                    "(defun updated-number ()
                          (let* ((x nil) (read-x (lambda () x))) (setq x 73) (read-x)))",
                )
                .unwrap()
                .remove(0),
                &mut env,
            )
            .await
            .unwrap();
        let Some(Value::UserFunc {
            jit_code: Some(code),
            ..
        }) = env.borrow().get("updated-number")
        else {
            panic!("updated-number must compile");
        };
        assert!(!interpreter.jit.returns_closure(code));
    }
}
