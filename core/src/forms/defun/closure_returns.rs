use super::is_codegen_special_form;
use crate::ast::Value;
use crate::environment::Environment;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// A local task can invoke a function compiled by another interpreter in
/// the same session. Keep the return dependencies with those code addresses.
#[derive(Clone, Default)]
pub(crate) struct ClosureReturnRegistry(Arc<Mutex<HashMap<usize, ClosureReturn>>>);

impl ClosureReturnRegistry {
    fn lock(&self) -> MutexGuard<'_, HashMap<usize, ClosureReturn>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn returns_closure(&self, code: usize) -> bool {
        self.lock()
            .get(&code)
            .is_some_and(|result| result.sources.contains(&Source::Closure))
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Source {
    Closure,
    Argument(usize),
    CallbackResult(usize),
}

impl Source {
    fn parameter(self) -> Option<usize> {
        match self {
            Self::Closure => None,
            Self::Argument(position) | Self::CallbackResult(position) => Some(position),
        }
    }
}

type Sources = HashSet<Source>;
type Bindings<'a> = HashMap<&'a str, ClosureInfo>;

/// A compiled result can contain a closure directly, or get one from an
/// argument or callback. Each lambda has distinct parameter IDs, so its
/// result can also depend on parameters captured from the enclosing scope.
#[derive(Clone, Eq, PartialEq)]
struct ClosureReturn {
    parameters: Range<usize>,
    fixed_args: usize,
    sources: Sources,
}

impl ClosureReturn {
    fn captured_sources(&self) -> Sources {
        self.sources
            .iter()
            .copied()
            .filter(|source| {
                !source
                    .parameter()
                    .is_some_and(|id| self.parameters.contains(&id))
            })
            .collect()
    }
}

#[derive(Clone, Default)]
struct ClosureInfo {
    value: Sources,
    callback_result: Sources,
    signature: Option<ClosureReturn>,
}

struct Analysis<'a> {
    env: &'a Environment,
    compiled: &'a HashMap<usize, ClosureReturn>,
    next_parameter: usize,
}

impl Analysis<'_> {
    fn summarize<'a>(
        &mut self,
        fixed_args: usize,
        parameters: impl IntoIterator<Item = &'a str>,
        body: &'a [Value],
        mut bindings: Bindings<'a>,
    ) -> ClosureReturn {
        let start = self.next_parameter;
        for name in parameters {
            let position = self.next_parameter;
            self.next_parameter += 1;
            bindings.insert(
                name,
                ClosureInfo {
                    value: Sources::from([Source::Argument(position)]),
                    callback_result: Sources::from([Source::CallbackResult(position)]),
                    signature: None,
                },
            );
        }
        let parameters = start..self.next_parameter;
        ClosureReturn {
            parameters,
            fixed_args,
            sources: self.body(body, &mut bindings),
        }
    }

    fn binding<'a>(&mut self, expr: &'a Value, bindings: &Bindings<'a>) -> ClosureInfo {
        match expr {
            Value::Symbol(name) => {
                bindings
                    .get(name.as_str())
                    .cloned()
                    .unwrap_or_else(|| match self.env.get(name) {
                        Some(Value::UserFunc { jit_code, .. }) => {
                            let signature = jit_code.and_then(|code| self.compiled.get(&code));
                            ClosureInfo {
                                value: Sources::from([Source::Closure]),
                                callback_result: signature
                                    .map(ClosureReturn::captured_sources)
                                    .unwrap_or_default(),
                                signature: signature.cloned(),
                            }
                        }
                        Some(Value::NativeFunc(_)) => ClosureInfo {
                            value: Sources::from([Source::Closure]),
                            ..ClosureInfo::default()
                        },
                        _ => ClosureInfo::default(),
                    })
            }
            Value::List(items)
                if let [Value::Symbol(op), Value::List(parameters), body @ ..] =
                    items.as_slice()
                    && op == "lambda" =>
            {
                let parameters: Vec<_> = parameters
                    .iter()
                    .filter_map(|parameter| match parameter {
                        Value::Symbol(name) => Some(name.as_str()),
                        _ => None,
                    })
                    .collect();
                let fixed_args = parameters
                    .iter()
                    .position(|&name| name == "&rest")
                    .unwrap_or(parameters.len());
                let signature = self.summarize(
                    fixed_args,
                    parameters.into_iter().filter(|&name| name != "&rest"),
                    body,
                    bindings.clone(),
                );
                ClosureInfo {
                    value: Sources::from([Source::Closure]),
                    callback_result: signature.captured_sources(),
                    signature: Some(signature),
                }
            }
            _ => {
                let value = self.expr(expr, bindings);
                ClosureInfo {
                    callback_result: value.clone(),
                    value,
                    signature: None,
                }
            }
        }
    }

    fn call<'a>(
        &mut self,
        signature: &ClosureReturn,
        args: &'a [Value],
        bindings: &Bindings<'a>,
    ) -> Sources {
        let mut result = signature.captured_sources();
        for &source in &signature.sources {
            let Some(parameter) = source
                .parameter()
                .filter(|id| signature.parameters.contains(id))
            else {
                continue;
            };
            let position = parameter - signature.parameters.start;
            let actual = if position == signature.fixed_args {
                args.get(position..).unwrap_or_default()
            } else {
                args.get(position)
                    .map(std::slice::from_ref)
                    .unwrap_or_default()
            };
            for arg in actual {
                match source {
                    Source::Argument(_) => result.extend(self.expr(arg, bindings)),
                    Source::CallbackResult(_) => {
                        result.extend(self.binding(arg, bindings).callback_result);
                    }
                    Source::Closure => unreachable!(),
                }
            }
        }
        result
    }

    fn body<'a>(&mut self, body: &'a [Value], bindings: &mut Bindings<'a>) -> Sources {
        let Some((result, prefix)) = body.split_last() else {
            return Sources::new();
        };
        for expr in prefix {
            if let Value::List(items) = expr
                && matches!(items.first(), Some(Value::Symbol(op)) if op == "setq" || op == "defvar")
            {
                for [target, value] in items[1..].as_chunks::<2>().0 {
                    if let Value::Symbol(name) = target {
                        let closure = self.binding(value, bindings);
                        bindings.insert(name, closure);
                    }
                }
            }
        }
        self.expr(result, bindings)
    }

    fn expressions<'a>(
        &mut self,
        items: impl IntoIterator<Item = &'a Value>,
        bindings: &Bindings<'a>,
    ) -> Sources {
        items
            .into_iter()
            .flat_map(|item| self.expr(item, bindings))
            .collect()
    }

    fn expr<'a>(&mut self, expr: &'a Value, bindings: &Bindings<'a>) -> Sources {
        match expr {
            Value::Symbol(_) => self.binding(expr, bindings).value,
            Value::Vector(items) => self.expressions(items, bindings),
            Value::Map(items) => {
                self.expressions(items.iter().flat_map(|(key, value)| [key, value]), bindings)
            }
            Value::List(items) => {
                let [Value::Symbol(op), args @ ..] = items.as_slice() else {
                    return Sources::new();
                };

                if !is_codegen_special_form(op)
                    && let Some(binding) = bindings.get(op.as_str())
                {
                    return match &binding.signature {
                        Some(signature) => self.call(signature, args, bindings),
                        // An unknown callback may forward any of its arguments.
                        None => {
                            let mut sources = binding.callback_result.clone();
                            sources.extend(self.expressions(args, bindings));
                            sources
                        }
                    };
                }

                let mut result = match op.as_str() {
                    "lambda" => Sources::from([Source::Closure]),
                    "let" | "let*" => {
                        let Some((Value::List(pairs), body)) = args.split_first() else {
                            return self
                                .body(args.get(1..).unwrap_or_default(), &mut bindings.clone());
                        };
                        let mut scope = bindings.clone();
                        let mut result = Sources::new();
                        for pair in pairs {
                            if let Value::List(pair) = pair
                                && let [pattern, value] = pair.as_slice()
                            {
                                let closure = self
                                    .binding(value, if op == "let*" { &scope } else { bindings });
                                if let Value::Symbol(name) = pattern {
                                    scope.insert(name, closure);
                                } else {
                                    // Destructure closure-bearing values in the evaluator.
                                    result.extend(closure.value);
                                }
                            }
                        }
                        result.extend(self.body(body, &mut scope));
                        result
                    }
                    "if" => self.expressions(args.iter().skip(1), bindings),
                    "when" | "unless" => {
                        self.body(args.get(1..).unwrap_or_default(), &mut bindings.clone())
                    }
                    "progn" | "do" => self.body(args, &mut bindings.clone()),
                    "and" | "or" => self.expressions(args, bindings),
                    "cond" => args
                        .iter()
                        .flat_map(|branch| match branch {
                            Value::List(items) => {
                                self.body(items.get(1..).unwrap_or_default(), &mut bindings.clone())
                            }
                            _ => Sources::new(),
                        })
                        .collect(),
                    "try" => {
                        if let Some((Value::List(clause), body)) = args.split_last()
                            && matches!(clause.first(), Some(Value::Symbol(op)) if op == "catch")
                        {
                            let mut result = self.body(body, &mut bindings.clone());
                            let mut scope = bindings.clone();
                            if let Some(Value::Symbol(name)) = clause.get(1) {
                                scope.insert(name, ClosureInfo::default());
                            }
                            result
                                .extend(self.body(clause.get(2..).unwrap_or_default(), &mut scope));
                            result
                        } else {
                            self.body(args, &mut bindings.clone())
                        }
                    }
                    "list" | "cons" | "car" | "first" | "cdr" | "rest" | "nth" | "get"
                    | "append" | "conj" | "reverse" | "last" | "butlast" | "flatten" | "take"
                    | "drop" | "vector" | "hash-map" | "keys" | "vals" | "assoc" | "dissoc"
                    | "merge" | "select-keys" | "get-in" | "setq" | "defvar" => {
                        self.expressions(args, bindings)
                    }
                    "map" | "filter" | "reduce" | "find" | "some" | "merge-with" => {
                        let Some((callback, inputs)) = args.split_first() else {
                            return Sources::new();
                        };
                        let mut result = self.expressions(inputs, bindings);
                        if matches!(op.as_str(), "map" | "reduce" | "some" | "merge-with") {
                            result.extend(self.binding(callback, bindings).callback_result);
                        }
                        result
                    }
                    _ => Sources::new(),
                };
                if !is_codegen_special_form(op)
                    && let Some(Value::UserFunc {
                        jit_code: Some(code),
                        ..
                    }) = self.env.get(op)
                    && let Some(signature) = self.compiled.get(&code)
                {
                    result.extend(self.call(signature, args, bindings));
                }
                result
            }
            _ => Sources::new(),
        }
    }
}

pub(super) fn record<'a>(
    registry: &ClosureReturnRegistry,
    env: &Environment,
    compiled: impl IntoIterator<Item = (&'a str, usize)>,
) {
    let functions: Vec<_> = compiled
        .into_iter()
        .filter_map(|(name, code)| match env.values.get(name) {
            Some(Value::UserFunc {
                args,
                rest_param,
                body,
                ..
            }) => Some((code, args, rest_param, body)),
            _ => None,
        })
        .collect();
    if functions.is_empty() {
        return;
    }
    let mut known_returns = registry.lock();

    // Forward and recursive callees can contribute new dependencies once all
    // code identities in this batch are registered.
    loop {
        let mut changed = false;
        for &(code, args, rest_param, body) in &functions {
            let result = Analysis {
                env,
                compiled: &known_returns,
                next_parameter: 0,
            }
            .summarize(
                args.len(),
                args.iter().chain(rest_param).map(String::as_str),
                body,
                Bindings::new(),
            );
            if known_returns.get(&code) != Some(&result) {
                known_returns.insert(code, result);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}
