use crate::ast::Value;
use crate::forms::defun::{
    analyzed_args, collect_binding_names, is_codegen_special_form, is_interpreter_only_special_form,
};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Default)]
struct VariableUse {
    written: bool,
    captured: bool,
}

// AOT has no evaluator at the call boundary. Use the same lexical walk
// as capture analysis to distinguish a function passed as a value from
// a direct call or a shadowing local. Inspect quoted code before a lambda
// can turn an unresolved free name into an external linker symbol.
#[derive(Default)]
pub(crate) struct AotUses {
    /// Free reads, calls and writes since the last initializer.
    pub references: HashSet<String>,
    pub values: HashSet<String>,
    pub eval_names: BTreeSet<String>,
    pub writes: BTreeSet<String>,
    pub eval_writes: BTreeSet<String>,
    pub eval_calls: BTreeSet<String>,
}

impl AotUses {
    // Return whether this function itself evaluates code. Nested lambdas
    // determine their own eligibility when their captures are collected.
    pub fn record(&mut self, body: &[Value], bound: HashSet<String>) -> bool {
        let mut uses = Uses {
            aot: Some(self),
            ..Default::default()
        };
        visit_body(body, &bound, false, &mut uses);
        let Uses {
            variables,
            direct_eval,
            ..
        } = uses;
        self.references.extend(variables.into_keys());
        direct_eval
    }
}

#[derive(Default)]
struct Uses<'a> {
    aot: Option<&'a mut AotUses>,
    quoted: bool,
    direct_eval: bool,
    variables: HashMap<String, VariableUse>,
    outer_lexical: Option<&'a dyn Fn(&str) -> bool>,
    writes_unrestricted_global: bool,
    stores_in_registry: bool,
    streams_records: bool,
    lambda_needs_scope: bool,
    creates_closure: bool,
    throws: bool,
    spawns: bool,
}

pub(crate) struct Symbols {
    pub names: Vec<String>,
    pub direct_eval: bool,
    pub streams_records: bool,
    pub lambda_needs_scope: bool,
    pub may_save_callback: bool,
    pub creates_closure: bool,
    pub spawns: bool,
    pub writes_free_variable: bool,
    pub writes_unrestricted_global: bool,
    pub stores_in_registry: bool,
}

pub(crate) fn free_variables(body: &[Value], args: &[String]) -> Vec<String> {
    symbols(body, args).names
}

/// Includes conditional assignments that do not declare a global on their own.
pub(crate) fn writes_free_name(body: &[Value], name: &str) -> bool {
    let mut uses = Uses::default();
    visit_body(body, &HashSet::new(), false, &mut uses);
    uses.variables.get(name).is_some_and(|usage| usage.written)
}

pub(crate) fn symbols(body: &[Value], args: &[String]) -> Symbols {
    lambda_symbols(body, args, None)
}

pub(super) fn lambda_symbols(
    body: &[Value],
    args: &[String],
    outer_lexical: Option<&dyn Fn(&str) -> bool>,
) -> Symbols {
    let mut uses = Uses {
        outer_lexical,
        ..Default::default()
    };
    visit_body(body, &args.iter().cloned().collect(), false, &mut uses);
    // An escaped closure cannot re-check a free name after a later setq.
    uses.lambda_needs_scope |= uses.variables.values().any(|v| v.captured);
    let writes_free_variable = uses.variables.values().any(|v| v.written);
    let mut names: Vec<_> = uses.variables.into_keys().collect();
    names.sort();
    Symbols {
        names,
        direct_eval: uses.direct_eval,
        streams_records: uses.streams_records,
        lambda_needs_scope: uses.lambda_needs_scope,
        may_save_callback: uses.creates_closure || uses.throws,
        creates_closure: uses.creates_closure,
        spawns: uses.spawns,
        writes_free_variable,
        writes_unrestricted_global: uses.writes_unrestricted_global,
        stores_in_registry: uses.stores_in_registry,
    }
}

/// Names from an enclosing scope whose value is both captured and assigned.
pub(in crate::codegen) fn shared_names(body: &[Value]) -> HashSet<String> {
    captured_names(body, false)
}

/// Iteration itself assigns to loop variables, even without an explicit setq.
pub(super) fn loop_captures(body: &[Value]) -> HashSet<String> {
    captured_names(body, true)
}

fn captured_names(body: &[Value], implicitly_written: bool) -> HashSet<String> {
    let mut uses = Uses::default();
    visit_body(body, &HashSet::new(), false, &mut uses);
    uses.variables
        .into_iter()
        .filter_map(|(name, usage)| {
            ((implicitly_written || usage.written) && usage.captured).then_some(name)
        })
        .collect()
}

/// Finds the bindings that need shared storage in each binding pattern.
pub(super) fn mutable_captures(
    bindings: &[Value],
    body: &[Value],
    sequential: bool,
) -> Vec<HashSet<String>> {
    let bound = HashSet::new();
    let mut uses = Uses::default();
    visit_body(body, &bound, false, &mut uses);

    let mut shared = vec![HashSet::new(); bindings.len()];
    for (binding, shared) in bindings.iter().zip(&mut shared).rev() {
        if let Value::List(pair) = binding
            && let [pattern, init] = pair.as_slice()
        {
            let mut names = Vec::new();
            collect_binding_names(pattern, &mut names);
            // A binding shadows every later use of its name. In let*, its
            // own initializer can still use an earlier binding of that name.
            shared.extend(names.into_iter().filter(|name| {
                uses.variables
                    .remove(name)
                    .is_some_and(|usage| usage.written && usage.captured)
            }));
            if sequential {
                visit_expr(init, &bound, false, &mut uses);
            }
        }
    }
    shared
}

fn visit_body(body: &[Value], bound: &HashSet<String>, in_lambda: bool, uses: &mut Uses) {
    for expr in body {
        visit_expr(expr, bound, in_lambda, uses);
    }
}

fn visit_expr(expr: &Value, bound: &HashSet<String>, in_lambda: bool, uses: &mut Uses) {
    match expr {
        Value::Symbol(name) if !bound.contains(name) => {
            if let Some(aot) = &mut uses.aot {
                aot.values.insert(name.clone());
                if uses.quoted {
                    aot.eval_names.insert(name.clone());
                }
            }
            uses.variables.entry(name.clone()).or_default().captured |= in_lambda;
        }
        Value::List(list) => visit_list(list, bound, in_lambda, uses),
        Value::Vector(items) => visit_body(items, bound, in_lambda, uses),
        Value::Map(_) | Value::MapLiteral(_) => {
            for (key, value) in expr.map_entries() {
                visit_expr(key, bound, in_lambda, uses);
                visit_expr(value, bound, in_lambda, uses);
            }
        }
        _ => {}
    }
}

// Unexpanded macro bodies can contain templates. Only unquoted expressions
// refer to bindings in the defining module.
fn visit_template(
    expr: &Value,
    depth: usize,
    bound: &HashSet<String>,
    in_lambda: bool,
    uses: &mut Uses,
) {
    let (Value::List(items) | Value::Vector(items)) = expr else {
        return;
    };
    let depth = match items.first() {
        Some(Value::Symbol(op)) if op == "backquote" => depth + 1,
        Some(Value::Symbol(op)) if matches!(op.as_str(), "unquote" | "unquote-splicing") => {
            if depth == 1 {
                if let Some(value) = items.get(1) {
                    visit_expr(value, bound, in_lambda, uses);
                }
                return;
            }
            depth - 1
        }
        _ => depth,
    };
    for value in items {
        visit_template(value, depth, bound, in_lambda, uses);
    }
}

fn visit_list(list: &[Value], bound: &HashSet<String>, in_lambda: bool, uses: &mut Uses) {
    let Some((head, args)) = list.split_first() else {
        return;
    };
    uses.stores_in_registry |= crate::forms::modules::stores_in_registry(head);
    let Value::Symbol(op) = head else {
        uses.lambda_needs_scope |= in_lambda;
        visit_body(list, bound, in_lambda, uses);
        return;
    };
    if let Some(aot) = &mut uses.aot
        && uses.quoted
        && op != "quote"
    {
        aot.eval_calls.insert(op.clone());
    }
    uses.spawns |= op == "spawn";
    uses.creates_closure |= matches!(op.as_str(), "lambda" | "spawn" | "defvar");
    uses.throws |= op == "throw";
    let args = analyzed_args(op, args);
    match (op.as_str(), args) {
        ("quote", _) => {}
        ("eval", [arg]) => {
            uses.direct_eval |= !in_lambda;
            if let Some(form) = crate::forms::defun::quoted_eval(args) {
                let previous = std::mem::replace(&mut uses.quoted, true);
                visit_expr(form, bound, in_lambda, uses);
                uses.quoted = previous;
            } else {
                visit_expr(arg, bound, in_lambda, uses);
                // Dynamic calls must use the same live slots as direct calls.
                for &name in dlisp_runtime::callback_eval::OPERATORS {
                    if !bound.contains(name) {
                        uses.variables.entry(name.into()).or_default().captured |= in_lambda;
                    }
                }
            }
        }
        ("backquote", [template, ..]) => visit_template(template, 1, bound, in_lambda, uses),
        // These special forms can block a local task, even though the
        // operator itself is not a variable or a replaceable builtin.
        (name, _) if crate::forms::records::stream_operation(name).is_some() => {
            uses.streams_records = true;
            visit_body(args, bound, in_lambda, uses);
        }
        ("defvar", args) => {
            // Capture a visible outer binding even if only defvar tests it.
            // Its skipped initializer must not introduce any imports.
            if let Some(Value::Symbol(name)) = args.first() {
                if bound.contains(name) {
                    return;
                }
                if uses.outer_lexical.is_some_and(|outer| outer(name)) {
                    uses.variables.entry(name.clone()).or_default().captured |= in_lambda;
                    return;
                }
            }
            if let Some(init) = args.get(1) {
                visit_expr(init, bound, in_lambda, uses);
            }
        }
        ("let" | "let*", [bindings, body @ ..]) => {
            let mut inner_bound = bound.clone();
            if let Value::List(bindings) = bindings {
                for binding in bindings {
                    let Value::List(pair) = binding else { return };
                    let [pattern, init] = pair.as_slice() else {
                        return;
                    };
                    let init_bound = if op == "let*" { &inner_bound } else { bound };
                    visit_expr(init, init_bound, in_lambda, uses);
                    if !collect_binding_names(pattern, &mut inner_bound) {
                        return;
                    }
                }
            }
            visit_body(body, &inner_bound, in_lambda, uses);
        }
        ("lambda", args) => {
            let Ok((names, rest)) = crate::forms::lambda::parameters(args) else {
                return;
            };
            let mut inner_bound = bound.clone();
            // Even an unused parameter may receive a non-convertible value.
            uses.lambda_needs_scope |= !names.is_empty() || rest.is_some();
            inner_bound.extend(names);
            inner_bound.extend(rest);
            visit_body(&args[1..], &inner_bound, true, uses);
        }
        ("cond", clauses) => {
            for clause in clauses {
                if let Value::List(items) = clause {
                    visit_body(items, bound, in_lambda, uses);
                }
            }
        }
        ("dotimes" | "dolist", args) => {
            let binding = if op == "dotimes" {
                crate::forms::dotimes::binding(args)
            } else {
                crate::forms::dolist::binding(args)
            };
            if let Ok((name, init)) = binding {
                visit_expr(init, bound, in_lambda, uses);
                let mut inner_bound = bound.clone();
                inner_bound.insert(name.clone());
                visit_body(&args[1..], &inner_bound, in_lambda, uses);
            }
        }
        ("loop", args) => {
            let Ok(bindings) = crate::forms::loop_expr::loop_bindings(args) else {
                return;
            };
            let mut inner_bound = bound.clone();
            for (name, init) in bindings {
                visit_expr(init, bound, in_lambda, uses);
                inner_bound.insert(name.clone());
            }
            visit_body(&args[1..], &inner_bound, in_lambda, uses);
        }
        ("setq", args) => {
            for [target, value] in args.as_chunks::<2>().0 {
                if let Value::Symbol(name) = target
                    && !bound.contains(name)
                {
                    if let Some(aot) = &mut uses.aot {
                        if uses.quoted {
                            aot.eval_writes.insert(name.clone());
                        } else {
                            aot.writes.insert(name.clone());
                        }
                    }
                    let usage = uses.variables.entry(name.clone()).or_default();
                    usage.written = true;
                    usage.captured |= in_lambda;
                    // Keep the write for scope and relinking checks. Only
                    // callback escape analysis can use this narrower fact.
                    uses.writes_unrestricted_global |=
                        !crate::forms::modules::is_hierarchy_update(name, value);
                }
                visit_expr(value, bound, in_lambda, uses);
            }
        }
        ("try", args) => {
            if let Some((Value::List(clause), body)) = args.split_last()
                && let [Value::Symbol(catch), Value::Symbol(name), handler @ ..] = clause.as_slice()
                && catch == "catch"
            {
                let mut inner_bound = bound.clone();
                inner_bound.insert(name.clone());
                visit_body(handler, &inner_bound, in_lambda, uses);
                visit_body(body, bound, in_lambda, uses);
            } else {
                visit_body(args, bound, in_lambda, uses);
            }
        }
        _ => {
            // A returned lambda can receive an evaluator-only callback
            // long after we have chosen how to build its environment.
            uses.lambda_needs_scope |= in_lambda
                && (bound.contains(op)
                    || op == "pmap"
                    || crate::forms::defun::is_callback_form(op));
            if !is_codegen_special_form(op)
                && !is_interpreter_only_special_form(op)
                && !bound.contains(op)
            {
                uses.variables.entry(op.clone()).or_default().captured |= in_lambda;
                if let Some(aot) = &mut uses.aot
                    && uses.quoted
                    && !crate::codegen::COMPILED_BUILTINS.contains(&op.as_str())
                {
                    aot.eval_names.insert(op.clone());
                }
            }
            visit_body(args, bound, in_lambda, uses);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Value, free_variables, symbols};
    use crate::parser::parse;

    #[test]
    fn defvar_only_visits_its_initializer() {
        let body = parse("(defvar name init doc)").unwrap();
        assert_eq!(free_variables(&body, &[]), ["init"]);
    }

    #[test]
    fn only_same_module_hierarchy_transitions_exclude_callback_storage() {
        let sym = |s: &str| Value::Symbol(s.to_owned());
        let slot = "dlisp.mod.7.clojure.state.*hierarchy*.";
        let update = |op: &str, graph: &str, child: Value| {
            Value::list(vec![
                sym("setq"),
                sym(slot),
                Value::list(vec![sym(op), sym(graph), child, sym("parent")]),
            ])
        };
        let derive = "dlisp.mod.7.clojure.op.derive.";
        for op in [derive, "dlisp.mod.7.clojure.op.underive."] {
            let usage = symbols(&[update(op, slot, sym("child"))], &[]);
            assert!(usage.writes_free_variable && usage.names.iter().any(|n| n == slot));
            assert!(!usage.writes_unrestricted_global);
        }
        let store = Value::list(vec![sym("setq"), sym("saved"), sym("f")]);
        for expr in [
            update("dlisp.mod.8.clojure.op.derive.", slot, sym("child")),
            update(derive, "other", sym("child")),
            update(derive, slot, store),
            Value::list(vec![sym("setq"), sym(slot), sym("f")]),
        ] {
            assert!(symbols(&[expr], &[]).writes_unrestricted_global);
        }
    }
}
