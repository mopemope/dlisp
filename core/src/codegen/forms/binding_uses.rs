use crate::ast::Value;
use crate::forms::defun::{
    collect_pattern_names, is_codegen_special_form, is_interpreter_only_special_form,
};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
struct VariableUse {
    written: bool,
    captured: bool,
}

#[derive(Default)]
struct Uses {
    variables: HashMap<String, VariableUse>,
    streams_records: bool,
    lambda_needs_scope: bool,
    may_save_callback: bool,
    spawns: bool,
}

pub(crate) struct Symbols {
    pub names: Vec<String>,
    pub streams_records: bool,
    pub lambda_needs_scope: bool,
    pub may_save_callback: bool,
    pub spawns: bool,
    pub writes_free_variable: bool,
}

pub(crate) fn free_variables(body: &[Value], args: &[String]) -> Vec<String> {
    symbols(body, args).names
}

pub(crate) fn symbols(body: &[Value], args: &[String]) -> Symbols {
    let mut uses = Uses::default();
    visit_body(body, &args.iter().cloned().collect(), false, &mut uses);
    // An escaped closure cannot re-check a free name after a later setq.
    uses.lambda_needs_scope |= uses.variables.values().any(|v| v.captured);
    let writes_free_variable = uses.variables.values().any(|v| v.written);
    let mut names: Vec<_> = uses.variables.into_keys().collect();
    names.sort();
    Symbols {
        names,
        streams_records: uses.streams_records,
        lambda_needs_scope: uses.lambda_needs_scope,
        may_save_callback: uses.may_save_callback,
        spawns: uses.spawns,
        writes_free_variable,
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
            add_pattern_names(pattern, &mut names);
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

fn add_pattern_names(pattern: &Value, names: &mut impl Extend<String>) {
    if let Value::Symbol(name) = pattern {
        names.extend([name.clone()]);
    } else {
        collect_pattern_names(pattern, names);
    }
}

fn visit_body(body: &[Value], bound: &HashSet<String>, in_lambda: bool, uses: &mut Uses) {
    for expr in body {
        visit_expr(expr, bound, in_lambda, uses);
    }
}

fn visit_expr(expr: &Value, bound: &HashSet<String>, in_lambda: bool, uses: &mut Uses) {
    match expr {
        Value::Symbol(name) if !bound.contains(name) => {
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

fn visit_list(list: &[Value], bound: &HashSet<String>, in_lambda: bool, uses: &mut Uses) {
    let Some((head, args)) = list.split_first() else {
        return;
    };
    let Value::Symbol(op) = head else {
        uses.lambda_needs_scope |= in_lambda;
        visit_body(list, bound, in_lambda, uses);
        return;
    };
    uses.spawns |= op == "spawn";
    uses.may_save_callback |= matches!(op.as_str(), "lambda" | "spawn" | "throw" | "defvar");
    match (op.as_str(), args) {
        ("quote", _) => {}
        // These special forms can block a local task, even though the
        // operator itself is not a variable or a replaceable builtin.
        (name, _) if crate::forms::records::stream_operation(name).is_some() => {
            uses.streams_records = true;
            visit_body(args, bound, in_lambda, uses);
        }
        ("defvar", args) => {
            if let Some(init) = args.get(1) {
                visit_expr(init, bound, in_lambda, uses);
            }
        }
        ("let" | "let*", [bindings, body @ ..]) => {
            let mut inner_bound = bound.clone();
            if let Value::List(bindings) = bindings {
                for binding in bindings {
                    if let Value::List(pair) = binding
                        && let [pattern, init] = pair.as_slice()
                    {
                        let init_bound = if op == "let*" { &inner_bound } else { bound };
                        visit_expr(init, init_bound, in_lambda, uses);
                        add_pattern_names(pattern, &mut inner_bound);
                    }
                }
            }
            visit_body(body, &inner_bound, in_lambda, uses);
        }
        ("lambda", [Value::List(params), body @ ..]) => {
            let mut inner_bound = bound.clone();
            // Even an unused parameter may receive a non-convertible value.
            uses.lambda_needs_scope |= !params.is_empty();
            let mut params = params.iter();
            while let Some(Value::Symbol(name)) = params.next() {
                if name == "&rest" {
                    if let Some(Value::Symbol(rest_name)) = params.next() {
                        inner_bound.insert(rest_name.clone());
                    }
                    break;
                }
                inner_bound.insert(name.clone());
            }
            visit_body(body, &inner_bound, true, uses);
        }
        ("cond", clauses) => {
            for clause in clauses {
                if let Value::List(items) = clause {
                    visit_body(items, bound, in_lambda, uses);
                }
            }
        }
        ("dotimes" | "dolist", [Value::List(binding), body @ ..]) => {
            if let [Value::Symbol(name), init] = binding.as_slice() {
                visit_expr(init, bound, in_lambda, uses);
                let mut inner_bound = bound.clone();
                inner_bound.insert(name.clone());
                visit_body(body, &inner_bound, in_lambda, uses);
            }
        }
        ("loop", [Value::List(bindings) | Value::Vector(bindings), body @ ..]) => {
            let mut inner_bound = bound.clone();
            for [pattern, init] in bindings.as_chunks::<2>().0 {
                visit_expr(init, bound, in_lambda, uses);
                add_pattern_names(pattern, &mut inner_bound);
            }
            visit_body(body, &inner_bound, in_lambda, uses);
        }
        ("setq", args) => {
            for [target, value] in args.as_chunks::<2>().0 {
                if let Value::Symbol(name) = target
                    && !bound.contains(name)
                {
                    let usage = uses.variables.entry(name.clone()).or_default();
                    usage.written = true;
                    usage.captured |= in_lambda;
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
            if !is_codegen_special_form(op) && !is_interpreter_only_special_form(op) {
                visit_expr(head, bound, in_lambda, uses);
            }
            visit_body(args, bound, in_lambda, uses);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::free_variables;
    use crate::parser::parse;

    #[test]
    fn defvar_only_visits_its_initializer() {
        let body = parse("(defvar name init doc)").unwrap();
        assert_eq!(free_variables(&body, &[]), ["init"]);
    }
}
