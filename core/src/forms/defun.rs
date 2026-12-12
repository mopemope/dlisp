use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::jit::JIT;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub(crate) fn is_codegen_special_form(name: &str) -> bool {
    matches!(
        name,
        "if" | "let"
            | "let*"
            | "lambda"
            | "spawn"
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
            | "map"
            | "filter"
            | "reduce"
            | "some"
            | "every"
            | "find"
            | "for-each"
    )
}

/// Special forms registered in the interpreter that have no codegen
/// lowering. AOT compilation must reject them with an explicit error
/// instead of emitting unresolvable symbols.
///
/// `some`/`every`/`find`/`for-each` and `map`/`filter`/`reduce`
/// lower through runtime builtins and are listed in
/// `crate::codegen::COMPILED_BUILTINS`.
pub(crate) fn is_interpreter_only_special_form(name: &str) -> bool {
    matches!(
        name,
        "eval"
            | "apply"
            | "macroexpand"
            | "load"
            | "require"
            | "defmacro"
            | "map-indexed"
            | "update"
            | "map-keys"
            | "map-vals"
    )
}

fn can_jit_compile_expr(
    expr: &Value,
    current_func: &str,
    env: &Environment,
    pending_functions: &HashSet<String>,
    locals: &[String],
) -> bool {
    find_uncompiled_call(expr, current_func, env, pending_functions, locals).is_none()
}

/// Returns the offending call target if `expr` contains a call that codegen
/// cannot lower (an interpreter-only builtin or an unresolved name).
pub(crate) fn find_uncompiled_call(
    expr: &Value,
    current_func: &str,
    env: &Environment,
    pending_functions: &HashSet<String>,
    locals: &[String],
) -> Option<String> {
    find_uncompiled_call_inner(expr, current_func, env, pending_functions, locals)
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

fn find_uncompiled_call_inner(
    expr: &Value,
    current_func: &str,
    env: &Environment,
    pending_functions: &HashSet<String>,
    locals: &[String],
) -> Option<String> {
    match expr {
        Value::List(items) => {
            if items.is_empty() {
                return None;
            }

            if let Value::Symbol(op) = &items[0] {
                if op == "quote" {
                    return None;
                }

                // Each cond clause is a test followed by expressions, not a call.
                if op == "cond" {
                    return items.iter().skip(1).find_map(|clause| match clause {
                        Value::List(expressions) if !expressions.is_empty() => {
                            expressions.iter().find_map(|expression| {
                                find_uncompiled_call_inner(
                                    expression,
                                    current_func,
                                    env,
                                    pending_functions,
                                    locals,
                                )
                            })
                        }
                        _ => Some(op.clone()),
                    });
                }

                // Binding heads are names, not calls. `let` initializers
                // see the outer scope; `let*` sees earlier bindings too.
                if op == "let" || op == "let*" {
                    let mut inner_locals: Vec<String> = locals.to_vec();
                    if let Some(Value::List(bindings)) = items.get(1) {
                        for binding in bindings {
                            if let Value::List(pair) = binding {
                                if pair.is_empty() {
                                    return Some("let".to_string());
                                }
                                if pair.len() != 2 {
                                    return Some(op.clone());
                                }
                                if let Some(target) = find_uncompiled_call_inner(
                                    &pair[1],
                                    current_func,
                                    env,
                                    pending_functions,
                                    if op == "let*" { &inner_locals } else { locals },
                                ) {
                                    return Some(target);
                                }
                                collect_pattern_names(&pair[0], &mut inner_locals);
                            }
                        }
                    }
                    for item in items.iter().skip(2) {
                        if let Some(target) = find_uncompiled_call_inner(
                            item,
                            current_func,
                            env,
                            pending_functions,
                            &inner_locals,
                        ) {
                            return Some(target);
                        }
                    }
                    return None;
                }

                // `loop`: flat name/init bindings introduce locals for the body.
                if op == "loop" {
                    let mut inner_locals: Vec<String> = locals.to_vec();
                    match items.get(1) {
                        Some(Value::List(bs)) | Some(Value::Vector(bs)) => {
                            if bs.len() % 2 != 0 {
                                return Some("loop".to_string());
                            }
                            for pair in bs.as_chunks::<2>().0 {
                                if let Some(target) = find_uncompiled_call_inner(
                                    &pair[1],
                                    current_func,
                                    env,
                                    pending_functions,
                                    locals,
                                ) {
                                    return Some(target);
                                }
                                collect_pattern_names(&pair[0], &mut inner_locals);
                            }
                        }
                        _ => return Some("loop".to_string()),
                    }
                    for item in items.iter().skip(2) {
                        if let Some(target) = find_uncompiled_call_inner(
                            item,
                            current_func,
                            env,
                            pending_functions,
                            &inner_locals,
                        ) {
                            return Some(target);
                        }
                    }
                    return None;
                }

                // Counted-loop binding lists contain a name and an expression,
                // not a function call. The iteration variable is body-local.
                if op == "dotimes" || op == "dolist" {
                    let Some(Value::List(binding)) = items.get(1) else {
                        return Some(op.clone());
                    };
                    if binding.len() != 2 {
                        return Some(op.clone());
                    }
                    if let Some(target) = find_uncompiled_call_inner(
                        &binding[1],
                        current_func,
                        env,
                        pending_functions,
                        locals,
                    ) {
                        return Some(target);
                    }
                    let mut inner_locals = locals.to_vec();
                    collect_pattern_names(&binding[0], &mut inner_locals);
                    return items.iter().skip(2).find_map(|item| {
                        find_uncompiled_call_inner(
                            item,
                            current_func,
                            env,
                            pending_functions,
                            &inner_locals,
                        )
                    });
                }

                // `lambda`: parameters are locals of the lambda body.
                if op == "lambda" {
                    let mut inner_locals: Vec<String> = locals.to_vec();
                    if let Some(Value::List(params)) = items.get(1) {
                        for param in params {
                            collect_pattern_names(param, &mut inner_locals);
                        }
                    }
                    for item in items.iter().skip(2) {
                        if let Some(target) = find_uncompiled_call_inner(
                            item,
                            current_func,
                            env,
                            pending_functions,
                            &inner_locals,
                        ) {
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
                    let mut body_items: &[Value] = &items[1..];
                    if let Some(Value::List(last_list)) = body_items.last()
                        && !last_list.is_empty()
                        && matches!(&last_list[0], Value::Symbol(s) if s == "catch")
                    {
                        let mut inner_locals: Vec<String> = locals.to_vec();
                        if let Some(Value::Symbol(var)) = last_list.get(1) {
                            inner_locals.push(var.clone());
                        }
                        for item in last_list.iter().skip(2) {
                            if let Some(target) = find_uncompiled_call_inner(
                                item,
                                current_func,
                                env,
                                pending_functions,
                                &inner_locals,
                            ) {
                                return Some(target);
                            }
                        }
                        body_items = &body_items[..body_items.len() - 1];
                    }
                    for item in body_items {
                        if let Some(target) = find_uncompiled_call_inner(
                            item,
                            current_func,
                            env,
                            pending_functions,
                            locals,
                        ) {
                            return Some(target);
                        }
                    }
                    return None;
                }

                if op != current_func && !is_codegen_special_form(op) && !locals.contains(op) {
                    match env.get(op) {
                        Some(Value::UserFunc {
                            jit_code: Some(_), ..
                        })
                        | Some(Value::Macro { .. }) => {}
                        Some(Value::NativeFunc(_)) => {
                            if !crate::codegen::COMPILED_BUILTINS.contains(&op.as_str()) {
                                return Some(op.clone());
                            }
                        }
                        Some(Value::UserFunc { jit_code: None, .. }) => {
                            if !pending_functions.contains(op) {
                                return Some(op.clone());
                            }
                        }
                        None => {
                            // Names lowered directly by codegen (e.g. the
                            // higher-order forms registered only in the
                            // interpreter registry) need no env binding.
                            if !crate::codegen::COMPILED_BUILTINS.contains(&op.as_str()) {
                                return Some(op.clone());
                            }
                        }
                        Some(_) => {}
                    }
                }
            }

            items.iter().find_map(|item| {
                find_uncompiled_call_inner(item, current_func, env, pending_functions, locals)
            })
        }
        Value::Vector(items) => items.iter().find_map(|item| {
            find_uncompiled_call_inner(item, current_func, env, pending_functions, locals)
        }),
        Value::Map(map) => map.iter().find_map(|(k, v)| {
            find_uncompiled_call_inner(k, current_func, env, pending_functions, locals).or_else(
                || find_uncompiled_call_inner(v, current_func, env, pending_functions, locals),
            )
        }),
        _ => None,
    }
}

// The value bridge cannot reconstruct a closure returned from compiled code.
fn returns_closure(
    body: &[Value],
    parameters: &[String],
    env: &Environment,
    interpreted_returns: &HashSet<usize>,
) -> bool {
    #[derive(Clone, Copy, Default)]
    struct ClosureInfo {
        contains_closure: bool,
        call_returns_closure: bool,
    }

    fn binding_result<'a>(
        expr: &'a Value,
        bindings: &HashMap<&'a str, ClosureInfo>,
        env: &Environment,
        interpreted_returns: &HashSet<usize>,
    ) -> ClosureInfo {
        match expr {
            Value::Symbol(name) => {
                bindings
                    .get(name.as_str())
                    .copied()
                    .unwrap_or_else(|| match env.get(name) {
                        Some(Value::UserFunc { jit_code, .. }) => ClosureInfo {
                            contains_closure: true,
                            call_returns_closure: jit_code
                                .is_some_and(|code| interpreted_returns.contains(&code)),
                        },
                        Some(Value::NativeFunc(_)) => ClosureInfo {
                            contains_closure: true,
                            call_returns_closure: false,
                        },
                        _ => ClosureInfo::default(),
                    })
            }
            Value::List(items) if matches!(items.first(), Some(Value::Symbol(op)) if op == "lambda") =>
            {
                let mut scope = bindings.clone();
                if let Some(Value::List(parameters)) = items.get(1) {
                    for parameter in parameters {
                        if let Value::Symbol(name) = parameter {
                            scope.insert(name, ClosureInfo::default());
                        }
                    }
                }
                ClosureInfo {
                    contains_closure: true,
                    call_returns_closure: items.get(2..).is_some_and(|body| {
                        body_result(body, &mut scope, env, interpreted_returns)
                    }),
                }
            }
            _ => {
                let contains_closure = expr_result(expr, bindings, env, interpreted_returns);
                ClosureInfo {
                    contains_closure,
                    call_returns_closure: contains_closure,
                }
            }
        }
    }

    fn body_result<'a>(
        body: &'a [Value],
        bindings: &mut HashMap<&'a str, ClosureInfo>,
        env: &Environment,
        interpreted_returns: &HashSet<usize>,
    ) -> bool {
        let Some((result, prefix)) = body.split_last() else {
            return false;
        };
        for expr in prefix {
            if let Value::List(items) = expr
                && matches!(items.first(), Some(Value::Symbol(op)) if op == "setq" || op == "defvar")
            {
                for [target, value] in items[1..].as_chunks::<2>().0 {
                    if let Value::Symbol(name) = target {
                        let closure = binding_result(value, bindings, env, interpreted_returns);
                        bindings.insert(name, closure);
                    }
                }
            }
        }
        expr_result(result, bindings, env, interpreted_returns)
    }

    fn expr_result<'a>(
        expr: &'a Value,
        bindings: &HashMap<&'a str, ClosureInfo>,
        env: &Environment,
        interpreted_returns: &HashSet<usize>,
    ) -> bool {
        let possible = |value: &'a Value| expr_result(value, bindings, env, interpreted_returns);
        match expr {
            Value::Symbol(name) => bindings
                .get(name.as_str())
                .map(|info| info.contains_closure)
                .unwrap_or_else(|| {
                    matches!(
                        env.get(name),
                        Some(Value::UserFunc { .. } | Value::NativeFunc(_))
                    )
                }),
            Value::Vector(items) => items.iter().any(possible),
            Value::Map(items) => items.iter().any(|(k, v)| possible(k) || possible(v)),
            Value::List(items) => match items.as_slice() {
                [Value::Symbol(op), ..]
                    if !is_codegen_special_form(op) && bindings.contains_key(op.as_str()) =>
                {
                    bindings[op.as_str()].call_returns_closure
                }
                [Value::Symbol(op), args @ ..] => match op.as_str() {
                    "lambda" => true,
                    "let" | "let*" => {
                        let Some((Value::List(pairs), body)) = args.split_first() else {
                            return args.get(1..).is_some_and(|body| {
                                body_result(body, &mut bindings.clone(), env, interpreted_returns)
                            });
                        };
                        let mut scope = bindings.clone();
                        for pair in pairs {
                            if let Value::List(pair) = pair
                                && let [pattern, value] = pair.as_slice()
                            {
                                let closure = binding_result(
                                    value,
                                    if op == "let*" { &scope } else { bindings },
                                    env,
                                    interpreted_returns,
                                );
                                // Destructuring is handled by the evaluator when
                                // the source itself carries a closure.
                                if !matches!(pattern, Value::Symbol(_)) && closure.contains_closure
                                {
                                    return true;
                                }
                                if let Value::Symbol(name) = pattern {
                                    scope.insert(name, closure);
                                }
                            }
                        }
                        body_result(body, &mut scope, env, interpreted_returns)
                    }
                    "if" => args.iter().skip(1).any(possible),
                    "when" | "unless" => args.get(1..).is_some_and(|body| {
                        body_result(body, &mut bindings.clone(), env, interpreted_returns)
                    }),
                    "progn" | "do" => {
                        body_result(args, &mut bindings.clone(), env, interpreted_returns)
                    }
                    "and" | "or" => args.iter().any(possible),
                    "cond" => args.iter().any(|branch| match branch {
                        Value::List(items) => body_result(
                            items.get(1..).unwrap_or_default(),
                            &mut bindings.clone(),
                            env,
                            interpreted_returns,
                        ),
                        _ => false,
                    }),
                    "try" => {
                        let Some((last, body)) = args.split_last() else {
                            return false;
                        };
                        if let Value::List(clause) = last
                            && matches!(clause.first(), Some(Value::Symbol(op)) if op == "catch")
                        {
                            body_result(body, &mut bindings.clone(), env, interpreted_returns)
                                || body_result(
                                    clause.get(2..).unwrap_or_default(),
                                    &mut bindings.clone(),
                                    env,
                                    interpreted_returns,
                                )
                        } else {
                            body_result(args, &mut bindings.clone(), env, interpreted_returns)
                        }
                    }
                    "list" | "cons" | "car" | "first" | "cdr" | "rest" | "nth" | "get"
                    | "append" | "conj" | "reverse" | "last" | "butlast" | "flatten" | "take"
                    | "drop" | "vector" | "hash-map" | "keys" | "vals" | "assoc" | "dissoc"
                    | "merge" | "select-keys" | "get-in" | "setq" | "defvar" => {
                        args.iter().any(possible)
                    }
                    "map" | "filter" | "reduce" | "find" | "some" | "merge-with" => {
                        let Some((callback, inputs)) = args.split_first() else {
                            return false;
                        };
                        inputs.iter().any(possible)
                            || matches!(op.as_str(), "map" | "reduce" | "some" | "merge-with")
                                && binding_result(callback, bindings, env, interpreted_returns)
                                    .call_returns_closure
                    }
                    _ => matches!(
                        env.get(op),
                        Some(Value::UserFunc { jit_code: Some(code), .. })
                            if interpreted_returns.contains(&code)
                    ),
                },
                _ => false,
            },
            _ => false,
        }
    }

    let mut bindings = parameters
        .iter()
        .map(|name| (name.as_str(), ClosureInfo::default()))
        .collect();
    body_result(body, &mut bindings, env, interpreted_returns)
}

fn retry_pending_jit_functions(jit: &mut JIT, env: &mut Rc<RefCell<Environment>>) {
    let candidates: Vec<(crate::ast::FuncDef, Option<Rc<RefCell<Environment>>>)> = {
        let borrowed = env.borrow();
        borrowed
            .values
            .iter()
            .filter_map(|(name, value)| match value {
                Value::UserFunc {
                    args,
                    rest_param,
                    body,
                    jit_code: None,
                    env,
                } => Some((
                    (name.clone(), args.clone(), rest_param.clone(), body.clone()),
                    env.clone(),
                )),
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
        .map(|((name, _, _, _), _)| name.clone())
        .collect();
    loop {
        let borrowed = env.borrow();
        let next: HashSet<String> = candidates
            .iter()
            .filter(|((name, args, rest_param, body), _)| {
                let mut locals = args.clone();
                locals.extend(rest_param.iter().cloned());
                selected.contains(name)
                    && body
                        .iter()
                        .all(|expr| can_jit_compile_expr(expr, name, &borrowed, &selected, &locals))
            })
            .map(|((name, _, _, _), _)| name.clone())
            .collect();
        drop(borrowed);
        if next == selected {
            break;
        }
        selected = next;
    }

    let compilable: Vec<_> = candidates
        .into_iter()
        .filter(|((name, _, _, _), _)| selected.contains(name))
        .collect();

    for ((name, args, rest_param, _), _) in &compilable {
        jit.register_signature(name, args, rest_param.clone());
    }

    let defs: Vec<_> = compilable.iter().map(|(def, _)| def.clone()).collect();

    if let Ok(compiled) = jit.compile_batch_with_rest(&defs) {
        for (name, code_ptr) in &compiled {
            if let Some(((name, args, rest_param, body), captured_env)) = compilable
                .iter()
                .find(|((candidate_name, _, _, _), _)| candidate_name == name)
            {
                env.borrow_mut().set(
                    name.clone(),
                    Value::UserFunc {
                        args: args.clone(),
                        rest_param: rest_param.clone(),
                        body: body.clone(),
                        jit_code: Some(*code_ptr as usize),
                        env: captured_env.clone(),
                    },
                );
            }
        }
        // Only new definitions need classification. Propagate results through
        // calls within this batch after all function identities are registered.
        let borrowed = env.borrow();
        loop {
            let previous = jit.interpreted_returns.len();
            for (name, code_ptr) in &compiled {
                let code = *code_ptr as usize;
                if jit.interpreted_returns.contains(&code) {
                    continue;
                }
                if let Some(Value::UserFunc {
                    mut args,
                    rest_param,
                    body,
                    ..
                }) = borrowed.get(name)
                {
                    args.extend(rest_param);
                    if returns_closure(&body, &args, &borrowed, &jit.interpreted_returns) {
                        jit.interpreted_returns.insert(code);
                    }
                }
            }
            if jit.interpreted_returns.len() == previous {
                break;
            }
        }
    }
}

pub fn defun(
    jit: &mut JIT,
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

    jit.register_signature(&func_name, &arg_names, rest_param.clone());

    let mut locals = arg_names.clone();
    locals.extend(rest_param.iter().cloned());
    let compilable = {
        let borrowed = env.borrow();
        body.iter().all(|expr| {
            can_jit_compile_expr(
                expr,
                &func_name,
                &borrowed,
                &HashSet::from([func_name.clone()]),
                &locals,
            )
        })
    };
    let jit_code = if compilable {
        match jit.compile_with_rest(&func_name, &arg_names, rest_param.clone(), &body) {
            Ok(code) => Some(code as usize),
            Err(_) => None,
        }
    } else {
        None
    };

    if let Some(code) = jit_code
        && returns_closure(&body, &locals, &env.borrow(), &jit.interpreted_returns)
    {
        jit.interpreted_returns.insert(code);
    }

    let func = Value::UserFunc {
        args: arg_names,
        rest_param,
        body,
        jit_code,
        env: Some(env.clone()),
    };
    env.borrow_mut().set(func_name.clone(), func);
    retry_pending_jit_functions(jit, env);
    Ok(Some(Value::Symbol(func_name)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{interpreter::default_env, parser::parse};

    #[test]
    fn jit_gate_finds_unsupported_calls_in_scoped_forms() {
        let env = default_env();
        for source in [
            "(let ((x (abs -1))) x)",
            "(let ((x 1) (y (abs -1))) y)",
            "(let ((x 1)) x (abs -1))",
            "(let* ((x 1) (y (abs -1))) y)",
            "(lambda (x) x (abs -1))",
            "(loop (x (abs -1)) x)",
            "(loop (x 1) x (abs -1))",
            "(try (abs -1) (catch e (error-value e)))",
            "(try 1 (abs -1) (catch e 0))",
            "(try 1 (catch e e (abs -1)))",
            "(cond (true (abs -1)))",
            "(cond ((abs -1) 1))",
            "(dotimes (i (abs -1)) i)",
            "(dotimes (i 1) i (abs -1))",
            "(dolist (x (list (abs -1))) x)",
            "(dolist (x '(1)) x (abs -1))",
        ] {
            let expr = parse(source).unwrap().remove(0);
            assert_eq!(
                find_uncompiled_call(&expr, "probe", &env.borrow(), &HashSet::new(), &[]),
                Some("abs".into()),
                "{source}"
            );
        }
    }

    #[test]
    fn jit_gate_respects_sequential_binding_scope() {
        let env = default_env();
        for source in [
            "(let* ((f (lambda () 1)) (x (f))) x)",
            "(let* ((abs (lambda (x) x)) (x (abs 1))) x)",
        ] {
            let expr = parse(source).unwrap().remove(0);
            assert_eq!(
                find_uncompiled_call(&expr, "probe", &env.borrow(), &HashSet::new(), &[]),
                None,
                "{source}"
            );
        }
        for source in [
            "(let ((abs (lambda (x) x)) (x (abs 1))) x)",
            "(let* ((abs (abs 1))) abs)",
            "(loop (abs (abs 1)) abs)",
            "(loop (abs (lambda (x) x) x (abs 1)) x)",
        ] {
            let expr = parse(source).unwrap().remove(0);
            assert_eq!(
                find_uncompiled_call(&expr, "probe", &env.borrow(), &HashSet::new(), &[]),
                Some("abs".into()),
                "{source}"
            );
        }
    }
}
