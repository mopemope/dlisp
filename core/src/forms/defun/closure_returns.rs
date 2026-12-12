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
        // Both the normal result and an escaping throw cross the value bridge.
        self.lock().get(&code).is_some_and(|result| {
            result.sources.contains(&Source::Closure) || result.thrown.contains(&Source::Closure)
        })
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
    thrown: Sources,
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
    thrown: Sources,
    recur: Option<Vec<ClosureInfo>>,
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
        // A lambda has its own control flow, so analyzing its body must not
        // register throws or loop jumps in the function creating the lambda.
        let outer_recur = self.recur.take();
        let outer_thrown = std::mem::take(&mut self.thrown);
        let sources = self.body(body, &mut bindings);
        let thrown = std::mem::replace(&mut self.thrown, outer_thrown);
        self.recur = outer_recur;
        ClosureReturn {
            parameters,
            fixed_args,
            sources,
            thrown,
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
        let args: Vec<_> = args.iter().map(|arg| self.binding(arg, bindings)).collect();
        self.thrown
            .extend(Self::resolve(signature, &signature.thrown, &args));
        Self::resolve(signature, &signature.sources, &args)
    }

    fn resolve(signature: &ClosureReturn, sources: &Sources, args: &[ClosureInfo]) -> Sources {
        let mut result = Sources::new();
        for &source in sources {
            let Some(parameter) = source
                .parameter()
                .filter(|id| signature.parameters.contains(id))
            else {
                result.insert(source);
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
                    Source::Argument(_) => result.extend(&arg.value),
                    Source::CallbackResult(_) => result.extend(&arg.callback_result),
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
            } else {
                self.expr(expr, bindings);
            }
        }
        self.expr(result, bindings)
    }

    fn loop_result<'a>(&mut self, args: &'a [Value], bindings: &Bindings<'a>) -> Sources {
        let Some((Value::List(items) | Value::Vector(items), body)) = args.split_first() else {
            return Sources::new();
        };
        let mut slots = Vec::new();
        for [name, init] in items.as_chunks::<2>().0 {
            if let Value::Symbol(name) = name {
                let mut info = self.binding(init, bindings);
                // An iteration can replace the callable, so retain its value
                // and callback dependencies without keeping a fixed signature.
                info.signature = None;
                slots.push((name.as_str(), info));
            }
        }

        let outer_recur = self.recur.take();
        let result = loop {
            self.recur = Some(vec![ClosureInfo::default(); slots.len()]);
            let mut scope = bindings.clone();
            scope.extend(slots.iter().cloned());
            let result = self.body(body, &mut scope);

            // Each recur argument rebinds its corresponding slot. Iterate
            // until dependencies also account for values from earlier iterations.
            let mut changed = false;
            let updates = self.recur.take().expect("loop has active recur bindings");
            for ((_, slot), update) in slots.iter_mut().zip(updates) {
                changed |= merge_loop_binding(slot, update);
            }
            if !changed {
                break result;
            }
        };
        self.recur = outer_recur;
        result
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

                let signature = match self.env.get(op) {
                    Some(Value::UserFunc {
                        jit_code: Some(code),
                        ..
                    }) if !is_codegen_special_form(op) => self.compiled.get(&code),
                    _ => None,
                };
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
                    "if" => {
                        self.expressions(args.first(), bindings);
                        self.expressions(args.iter().skip(1), bindings)
                    }
                    "when" | "unless" | "while" => {
                        self.expressions(args.first(), bindings);
                        self.body(args.get(1..).unwrap_or_default(), &mut bindings.clone())
                    }
                    "progn" | "do" => self.body(args, &mut bindings.clone()),
                    "and" | "or" => self.expressions(args, bindings),
                    "cond" => args
                        .iter()
                        .flat_map(|branch| match branch {
                            Value::List(items) if items.len() == 1 => {
                                self.expr(&items[0], bindings)
                            }
                            Value::List(items) => {
                                self.expressions(items.first(), bindings);
                                self.body(items.get(1..).unwrap_or_default(), &mut bindings.clone())
                            }
                            _ => Sources::new(),
                        })
                        .collect(),
                    "loop" => self.loop_result(args, bindings),
                    "recur" => {
                        let updates: Vec<_> =
                            args.iter().map(|arg| self.binding(arg, bindings)).collect();
                        if let Some(recur) = &mut self.recur {
                            for (slot, update) in recur.iter_mut().zip(updates) {
                                merge_loop_binding(slot, update);
                            }
                        }
                        Sources::new()
                    }
                    "dotimes" | "dolist" => {
                        if let Some((Value::List(pair), body)) = args.split_first()
                            && let [Value::Symbol(name), init] = pair.as_slice()
                        {
                            let value = self.expr(init, bindings);
                            let info = if op == "dolist" {
                                ClosureInfo {
                                    callback_result: value.clone(),
                                    value,
                                    signature: None,
                                }
                            } else {
                                ClosureInfo::default()
                            };
                            let mut scope = bindings.clone();
                            scope.insert(name, info);
                            self.body(body, &mut scope);
                        }
                        Sources::new()
                    }
                    "try" => {
                        if let Some((Value::List(clause), body)) = args.split_last()
                            && matches!(clause.first(), Some(Value::Symbol(op)) if op == "catch")
                        {
                            let outer_thrown = std::mem::take(&mut self.thrown);
                            let mut result = self.body(body, &mut bindings.clone());
                            let caught = std::mem::replace(&mut self.thrown, outer_thrown);
                            let mut scope = bindings.clone();
                            if let Some(Value::Symbol(name)) = clause.get(1) {
                                scope.insert(
                                    name,
                                    ClosureInfo {
                                        value: caught,
                                        ..ClosureInfo::default()
                                    },
                                );
                            }
                            result
                                .extend(self.body(clause.get(2..).unwrap_or_default(), &mut scope));
                            result
                        } else {
                            self.body(args, &mut bindings.clone())
                        }
                    }
                    "throw" => {
                        let thrown = self.expressions(args, bindings);
                        self.thrown.extend(thrown);
                        Sources::new()
                    }
                    "list" | "cons" | "car" | "first" | "cdr" | "rest" | "nth" | "get"
                    | "append" | "conj" | "reverse" | "last" | "butlast" | "flatten" | "take"
                    | "drop" | "vector" | "hash-map" | "keys" | "vals" | "assoc" | "dissoc"
                    | "merge" | "select-keys" | "get-in" | "setq" | "defvar" | "error-value" => {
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
                    "quote" | "spawn" => Sources::new(),
                    _ => {
                        // Even a call with a numeric result can evaluate an
                        // argument that throws or restarts the loop.
                        if signature.is_none() {
                            self.expressions(args, bindings);
                        }
                        Sources::new()
                    }
                };
                if let Some(signature) = signature {
                    result.extend(self.call(signature, args, bindings));
                }
                result
            }
            _ => Sources::new(),
        }
    }
}

fn merge_loop_binding(slot: &mut ClosureInfo, update: ClosureInfo) -> bool {
    let previous = slot.value.len() + slot.callback_result.len();
    slot.value.extend(update.value);
    slot.callback_result.extend(update.callback_result);
    previous != slot.value.len() + slot.callback_result.len()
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
                thrown: Sources::new(),
                recur: None,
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
