use crate::ast::Value;
use crate::forms::defun::{
    analyzed_args, collect_binding_names, is_codegen_special_form, is_interpreter_only_special_form,
};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Default)]
struct VariableUse {
    captured: bool,
}

// AOT has no evaluator at the call boundary. Use the same lexical walk
// as capture analysis to distinguish a function passed as a value from
// a direct call or a shadowing local. Inspect quoted code before a lambda
// can turn an unresolved free name into an external linker symbol.
#[derive(Default)]
pub(crate) struct AotUses {
    /// Free reads and calls since the last initializer.
    pub references: HashSet<String>,
    pub values: HashSet<String>,
    pub eval_names: BTreeSet<String>,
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
    dynamic_scope: bool,
    variables: HashMap<String, VariableUse>,
    outer_lexical: Option<&'a dyn Fn(&str) -> bool>,
    stores_in_registry: bool,
    streams_records: bool,
    lambda_needs_scope: bool,
    creates_closure: bool,
    indirect_call: bool,
    free_calls: HashSet<String>,
    parameters: HashMap<String, usize>,
    atom_inputs: Vec<usize>,
    throws: bool,
    spawns: bool,
}

impl Uses<'_> {
    fn bound(&self, locals: &HashSet<String>, name: &str) -> bool {
        locals.contains(name) || self.parameters.contains_key(name)
    }
}

pub(crate) struct Symbols {
    pub names: Vec<String>,
    pub direct_eval: bool,
    pub dynamic_scope: bool,
    pub streams_records: bool,
    pub lambda_needs_scope: bool,
    pub may_save_callback: bool,
    pub creates_closure: bool,
    pub indirect_call: bool,
    pub free_calls: HashSet<String>,
    pub atom_inputs: Vec<usize>,
    pub spawns: bool,
    pub stores_in_registry: bool,
}

pub(crate) fn free_variables(body: &[Value], args: &[String]) -> Vec<String> {
    symbols(body, args).names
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
        parameters: args
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, n)| (n, i))
            .collect(),
        ..Default::default()
    };
    visit_body(body, &HashSet::new(), false, &mut uses);
    // An escaped closure cannot re-check a free name after a redefinition.
    uses.lambda_needs_scope |= uses.variables.values().any(|v| v.captured);
    let mut names: Vec<_> = uses.variables.into_keys().collect();
    names.sort();
    Symbols {
        names,
        direct_eval: uses.direct_eval,
        dynamic_scope: uses.dynamic_scope,
        streams_records: uses.streams_records,
        lambda_needs_scope: uses.lambda_needs_scope,
        may_save_callback: uses.creates_closure || uses.throws,
        creates_closure: uses.creates_closure,
        indirect_call: uses.indirect_call,
        free_calls: uses.free_calls,
        atom_inputs: uses.atom_inputs,
        spawns: uses.spawns,
        stores_in_registry: uses.stores_in_registry,
    }
}

fn visit_body(body: &[Value], bound: &HashSet<String>, in_lambda: bool, uses: &mut Uses) {
    for expr in body {
        visit_expr(expr, bound, in_lambda, uses);
    }
}

fn visit_expr(expr: &Value, bound: &HashSet<String>, in_lambda: bool, uses: &mut Uses) {
    match expr {
        Value::Symbol(name) if !uses.bound(bound, name) => {
            // Passing deref itself as a value can hide a reader behind an alias.
            uses.indirect_call |= name == "deref";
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
        uses.indirect_call = true;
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
    // Keep the parameter positions so an unrelated callback in the same
    // call need not satisfy the rules for values retained by an Atom.
    if !uses.bound(bound, op)
        && let ("atom", [Value::Symbol(input)]) | ("reset!", [_, Value::Symbol(input)]) =
            (op.as_str(), args)
        && !bound.contains(input)
        && let Some(&index) = uses.parameters.get(input)
    {
        uses.atom_inputs.push(index);
    }
    // eval and definitions can inspect unmentioned bindings. Expansion
    // also checks for late macros before most special forms (even if).
    // A parameter can itself hold a macro, and expansion can precede
    // an inner let binding. See Interpreter::expand_inner.
    uses.dynamic_scope |= !matches!(op.as_str(), "quote" | "lambda" | "let" | "let*")
        && (uses.bound(bound, op)
            || is_interpreter_only_special_form(op)
            || is_codegen_special_form(op)
            || op == "defun");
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
                    if !uses.bound(bound, name) {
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
                if uses.bound(bound, name) {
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
                    // A late macro may supply a complete binding.
                    let Value::List(pair) = binding else {
                        uses.dynamic_scope = true;
                        return;
                    };
                    let [pattern, init] = pair.as_slice() else {
                        uses.dynamic_scope = true;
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
            let indirect =
                uses.bound(bound, op) || op == "pmap" || crate::forms::defun::is_callback_form(op);
            uses.indirect_call |= indirect;
            uses.lambda_needs_scope |= in_lambda && indirect;
            if !is_codegen_special_form(op)
                && !is_interpreter_only_special_form(op)
                && !uses.bound(bound, op)
            {
                uses.free_calls.insert(op.clone());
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
    use super::free_variables;
    use crate::parser::parse;

    #[test]
    fn atom_inputs_distinguish_parameters_from_shadowing_locals() {
        let body = parse("(let ((f 42)) (atom f)) (reset! sink g) (lambda (g) (atom g))").unwrap();
        let used = super::symbols(&body, &["f".into(), "g".into()]);
        assert_eq!(used.atom_inputs, [1]);
    }

    #[test]
    fn defvar_only_visits_its_initializer() {
        let body = parse("(defvar name init doc)").unwrap();
        assert_eq!(free_variables(&body, &[]), ["init"]);
    }
}
