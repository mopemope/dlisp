use super::is_codegen_special_form;
use crate::ast::Value;
use crate::environment::Environment;
use dlisp_runtime::records::Operation;
use std::collections::{HashMap, HashSet, hash_map::Entry};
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

    pub(crate) fn stores_closure(&self, code: usize) -> bool {
        self.lock()
            .get(&code)
            .is_some_and(|result| result.stored.contains(&Source::Closure))
    }

    pub(crate) fn returns_closure(&self, code: usize) -> bool {
        // Both the normal result and an escaping throw cross the value bridge.
        self.lock().get(&code).is_some_and(|result| {
            result.sources.contains(&Source::Closure)
                || result.thrown.contains(&Source::Closure)
                || result.stream_accumulators.contains(&Source::Closure)
        })
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Source {
    Closure,
    Argument(usize),
    CallbackResult(usize),
    CallbackThrown(usize),
}

impl Source {
    fn parameter(self) -> Option<usize> {
        match self {
            Self::Closure => None,
            Self::Argument(position)
            | Self::CallbackResult(position)
            | Self::CallbackThrown(position) => Some(position),
        }
    }
}

type Sources = HashSet<Source>;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum BindingId<'a> {
    Local(*const u8),
    Global(&'a str),
}

#[derive(Clone, Default)]
struct Bindings<'a> {
    names: HashMap<&'a str, BindingId<'a>>,
    values: HashMap<BindingId<'a>, ClosureInfo>,
}

impl<'a> Bindings<'a> {
    fn id(&self, name: &'a str) -> BindingId<'a> {
        self.names
            .get(name)
            .copied()
            .unwrap_or(BindingId::Global(name))
    }

    fn get(&self, name: &'a str) -> Option<&ClosureInfo> {
        self.values.get(&self.id(name))
    }

    fn bind(&mut self, declaration: &'a str, info: ClosureInfo) {
        // Each declaration in the analyzed syntax has a distinct identity,
        // including two declarations of the same name in sequential scopes.
        let id = BindingId::Local(declaration.as_ptr());
        self.names.insert(declaration, id);
        self.values.insert(id, info);
    }

    fn bind_pattern(&mut self, pattern: &'a Value, info: ClosureInfo) {
        match pattern {
            Value::Symbol(name) if name != "&rest" => self.bind(name, info),
            Value::List(items) => {
                let info = ClosureInfo {
                    value: info.value.clone(),
                    callback_result: info.value,
                    ..ClosureInfo::default()
                };
                for item in items {
                    self.bind_pattern(item, info.clone());
                }
            }
            _ => {}
        }
    }

    fn leave_scope(&mut self, scope: Self) {
        for (id, info) in scope.values {
            if matches!(id, BindingId::Global(_)) || self.values.contains_key(&id) {
                self.values.insert(id, info);
            }
        }
    }

    fn join(&mut self, branch: Self) -> bool {
        let mut changed = false;
        for (id, info) in branch.values {
            if matches!(id, BindingId::Global(_)) || self.values.contains_key(&id) {
                changed |= self.values.entry(id).or_default().join(info);
            }
        }
        changed
    }
}

/// A compiled result can contain a closure directly, or get one from an
/// argument or callback. Each lambda has distinct parameter IDs, so its
/// result can also depend on parameters captured from the enclosing scope.
#[derive(Clone, Eq, PartialEq)]
struct ClosureReturn {
    parameters: Range<usize>,
    fixed_args: usize,
    sources: Sources,
    thrown: Sources,
    // Later records may store or invoke a previously returned closure.
    // This effect survives discarding the result and catching all throws.
    stream_accumulators: Sources,
    // A mutable runtime handle outlives the argument/result bridge.
    stored: Sources,
    // Calling a returned function is distinct from calling its factory.
    returned_callback_thrown: Sources,
}

impl ClosureReturn {
    fn captured_sources(&self, sources: &Sources) -> Sources {
        sources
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

type CapturedWrites = HashMap<*const u8, Sources>;

fn merge_writes(into: &mut CapturedWrites, other: CapturedWrites) -> bool {
    let mut changed = false;
    for (id, sources) in other {
        let writes = into.entry(id).or_default();
        let before = writes.len();
        writes.extend(sources);
        changed |= writes.len() != before;
    }
    changed
}

#[derive(Clone, Default)]
struct ClosureInfo {
    // A known convert-records alias cannot return its callbacks.
    conversion: bool,
    stores_argument: bool,
    value: Sources,
    callback_result: Sources,
    callback_thrown: Sources,
    signature: Option<ClosureReturn>,
    // Writes through a captured binding take effect when the lambda is called.
    writes: CapturedWrites,
    // A factory can return a lambda that writes into the enclosing scope.
    // Those writes take effect when that lambda is invoked, not at creation.
    returned_writes: CapturedWrites,
}

impl ClosureInfo {
    fn write_sources(&self, sources: &Sources, arguments: &[ClosureInfo]) -> Sources {
        if let Some(signature) = &self.signature {
            return Analysis::resolve(signature, sources, arguments);
        }
        let mut values = sources.clone();
        values.extend(arguments.iter().flat_map(|arg| &arg.value));
        values
    }

    fn callable(signature: Option<ClosureReturn>) -> Self {
        Self {
            conversion: false,
            stores_argument: false,
            writes: HashMap::new(),
            returned_writes: HashMap::new(),
            value: Sources::from([Source::Closure]),
            callback_result: signature
                .as_ref()
                .map(|signature| signature.captured_sources(&signature.sources))
                .unwrap_or_default(),
            callback_thrown: signature
                .as_ref()
                .map(|signature| signature.captured_sources(&signature.thrown))
                .unwrap_or_default(),
            signature,
        }
    }

    fn join(&mut self, other: Self) -> bool {
        let gained_store = !self.stores_argument && other.stores_argument;
        self.stores_argument |= other.stores_argument;
        let lost_conversion = self.conversion && !other.conversion;
        self.conversion &= other.conversion;
        let previous = self.value.len() + self.callback_result.len() + self.callback_thrown.len();
        self.value.extend(other.value);
        self.callback_result.extend(other.callback_result);
        self.callback_thrown.extend(other.callback_thrown);
        let signature_changed = self.signature.is_some() && self.signature != other.signature;
        let writes_changed = merge_writes(&mut self.writes, other.writes);
        let returned_changed = merge_writes(&mut self.returned_writes, other.returned_writes);
        if signature_changed {
            self.signature = None;
        }
        gained_store
            || lost_conversion
            || signature_changed
            || writes_changed
            || returned_changed
            || previous
                != self.value.len() + self.callback_result.len() + self.callback_thrown.len()
    }
}

struct Analysis<'a> {
    env: &'a Environment,
    compiled: &'a HashMap<usize, ClosureReturn>,
    next_parameter: usize,
    parameter_ranges: HashMap<*const u8, Range<usize>>,
    captured: HashSet<*const u8>,
    assignments: HashMap<*const u8, ClosureInfo>,
    assignments_changed: bool,
    writes: CapturedWrites,
    thrown: Sources,
    stream_accumulators: Sources,
    // A mutable runtime handle outlives the argument/result bridge.
    stored: Sources,
    recur: Option<Vec<ClosureInfo>>,
    // Possible callback values selected by a compound expression.
    candidates: Option<ClosureInfo>,
}

impl Analysis<'_> {
    fn summarize<'a>(
        &mut self,
        fixed_args: usize,
        parameters: impl IntoIterator<Item = &'a str>,
        body: &'a [Value],
        mut bindings: Bindings<'a>,
    ) -> (ClosureReturn, CapturedWrites) {
        let names: Vec<_> = parameters.into_iter().collect();
        // Reanalyzing a lambda must refer to the same parameter sources.
        let parameters = names.first().map_or(0..0, |name| {
            self.parameter_ranges
                .entry(name.as_ptr())
                .or_insert_with(|| {
                    let start = self.next_parameter;
                    self.next_parameter += names.len();
                    start..self.next_parameter
                })
                .clone()
        });
        for (name, position) in names.into_iter().zip(parameters.clone()) {
            bindings.bind(
                name,
                ClosureInfo {
                    value: Sources::from([Source::Argument(position)]),
                    callback_result: Sources::from([Source::CallbackResult(position)]),
                    callback_thrown: Sources::from([Source::CallbackThrown(position)]),
                    ..ClosureInfo::default()
                },
            );
        }
        // A lambda has its own control flow, so analyzing its body must not
        // register throws or loop jumps in the function creating the lambda.
        let outer_candidates = self.candidates.take();
        let outer_recur = self.recur.take();
        let outer_thrown = std::mem::take(&mut self.thrown);
        let outer_stored = std::mem::take(&mut self.stored);
        let outer_streams = std::mem::take(&mut self.stream_accumulators);
        let result = self.binding_body(body, &mut bindings);
        let stream_accumulators = std::mem::replace(&mut self.stream_accumulators, outer_streams);
        let thrown = std::mem::replace(&mut self.thrown, outer_thrown);
        self.recur = outer_recur;
        self.candidates = outer_candidates;
        let signature = ClosureReturn {
            parameters,
            fixed_args,
            sources: result.value,
            thrown,
            stream_accumulators,
            stored: std::mem::replace(&mut self.stored, outer_stored),
            returned_callback_thrown: result.callback_thrown,
        };
        let mut returned = result.writes;
        merge_writes(&mut returned, result.returned_writes);
        (signature, returned)
    }

    fn binding_body<'a>(&mut self, body: &'a [Value], bindings: &mut Bindings<'a>) -> ClosureInfo {
        let Some((last, prefix)) = body.split_last() else {
            return ClosureInfo::default();
        };
        for expr in prefix {
            self.expr(expr, bindings);
        }
        self.binding(last, bindings)
    }

    fn binding<'a>(&mut self, expr: &'a Value, bindings: &mut Bindings<'a>) -> ClosureInfo {
        match expr {
            Value::Symbol(name) => {
                bindings
                    .get(name.as_str())
                    .cloned()
                    .unwrap_or_else(|| match self.env.get(name) {
                        Some(Value::UserFunc { jit_code, .. }) => {
                            let signature = jit_code.and_then(|code| self.compiled.get(&code));
                            ClosureInfo::callable(signature.cloned())
                        }
                        // These native values have a lossless JIT representation.
                        Some(Value::NativeFunc(_))
                            if matches!(name.as_str(), "json-parse" | "json-stringify")
                                || dlisp_runtime::builtin_values::id(name).is_some() =>
                        {
                            // Selecting the constructor from a collection
                            // can also produce an escaping callable.
                            let result = if name == "local-cell" {
                                Sources::from([Source::Closure])
                            } else {
                                Sources::new()
                            };
                            ClosureInfo {
                                value: result.clone(),
                                callback_result: result,
                                conversion: name == "convert-records",
                                stores_argument: crate::jit::retains_callback(name),
                                ..ClosureInfo::default()
                            }
                        }
                        Some(Value::NativeFunc(_)) => ClosureInfo::callable(None),
                        _ => ClosureInfo::default(),
                    })
            }
            // setq itself evaluates to the last assigned value. Keep the
            // callable's writes and throws when that value is used directly.
            Value::List(items)
                if let [Value::Symbol(op), args @ ..] = items.as_slice()
                    && op == "setq" =>
            {
                self.assignment(args, bindings)
            }
            // A callback expression carries the signature and assignments of
            // its result, even if intermediate expressions are discarded.
            Value::List(items)
                if let [Value::Symbol(op), prefix @ .., last] = items.as_slice()
                    && matches!(op.as_str(), "progn" | "do") =>
            {
                self.expressions(prefix, bindings);
                self.binding(last, bindings)
            }
            Value::List(items)
                if let [Value::Symbol(op), args @ ..] = items.as_slice()
                    && matches!(op.as_str(), "let" | "let*") =>
            {
                let Some((pairs, body)) = args.split_first() else {
                    return ClosureInfo::default();
                };
                let pairs = match pairs {
                    Value::List(pairs) => pairs.as_slice(),
                    _ => &[],
                };
                let sequential = op == "let*";
                let mut scope = bindings.clone();
                let mut pending = Vec::new();
                let mut result = Sources::new();
                for pair in pairs {
                    if let Value::List(pair) = pair
                        && let [pattern, value] = pair.as_slice()
                    {
                        let closure =
                            self.binding(value, if sequential { &mut scope } else { bindings });
                        if !matches!(pattern, Value::Symbol(_)) {
                            // Destructure closure-bearing values in the evaluator.
                            result.extend(&closure.value);
                        }
                        if sequential {
                            scope.bind_pattern(pattern, closure);
                        } else {
                            pending.push((pattern, closure));
                        }
                    }
                }
                if !sequential {
                    scope = bindings.clone();
                    for (pattern, closure) in pending {
                        scope.bind_pattern(pattern, closure);
                    }
                }
                let mut info = self.binding_body(body, &mut scope);
                info.value.extend(result);
                bindings.leave_scope(scope);
                info
            }
            Value::List(items)
                if let [Value::Symbol(op), args @ ..] = items.as_slice()
                    && op == "if" =>
            {
                let [test, yes, rest @ ..] = args else {
                    return ClosureInfo::default();
                };
                self.expr(test, bindings);
                let mut taken = bindings.clone();
                let mut info = self.binding(yes, &mut taken);
                if let Some(no) = rest.first() {
                    info.join(self.binding(no, bindings));
                }
                bindings.join(taken);
                info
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
                let mut captures = bindings.clone();
                for (&id, info) in &mut captures.values {
                    if let BindingId::Local(declaration) = id {
                        self.captured.insert(declaration);
                        if let Some(assigned) = self.assignments.get(&declaration) {
                            info.join(assigned.clone());
                        }
                    }
                }
                let outer_writes = std::mem::take(&mut self.writes);
                let (signature, returned) = self.summarize(
                    fixed_args,
                    parameters.into_iter().filter(|&name| name != "&rest"),
                    body,
                    captures,
                );
                // Selecting between lambdas can discard their exact signatures.
                // Keep lexical effects even when the eventual call is indirect.
                self.stream_accumulators
                    .extend(signature.captured_sources(&signature.stream_accumulators));
                self.stored
                    .extend(signature.captured_sources(&signature.stored));
                let mut info = ClosureInfo::callable(Some(signature));
                info.returned_writes = returned;
                info.writes = std::mem::replace(&mut self.writes, outer_writes);
                info.writes
                    .retain(|id, _| bindings.values.contains_key(&BindingId::Local(*id)));
                info
            }
            _ => {
                // Dynamic selections such as cond and nth can return a lambda
                // or an existing binding. Collect effects of the candidate
                // values, not of functions called to compute the selection.
                let outer = self.candidates.replace(ClosureInfo::default());
                let value = self.expr(expr, bindings);
                let candidates = std::mem::replace(&mut self.candidates, outer);
                let mut info = ClosureInfo {
                    callback_result: value.clone(),
                    value,
                    ..ClosureInfo::default()
                };
                if !info.value.is_empty()
                    && let Some(candidates) = candidates
                {
                    info.callback_thrown = candidates.callback_thrown;
                    info.writes = candidates.writes;
                    info.returned_writes = candidates.returned_writes;
                }
                info
            }
        }
    }

    fn arguments<'a>(
        &mut self,
        args: &'a [Value],
        bindings: &mut Bindings<'a>,
    ) -> Vec<ClosureInfo> {
        args.iter().map(|arg| self.binding(arg, bindings)).collect()
    }

    // Any option value can be a callback because keyword arguments can
    // be computed. A file row contains no closures. Only effects escape.
    fn conversion_effects(&mut self, arguments: &[ClosureInfo], bindings: &mut Bindings<'_>) {
        let row = [ClosureInfo::default()];
        for callback in arguments.iter().skip(5) {
            self.apply_writes(callback, &row, bindings);
            if let Some(signature) = &callback.signature {
                self.call(signature, &row);
            } else {
                self.thrown.extend(&callback.callback_thrown);
            }
        }
    }

    // A helper can call one of its arguments with any other input. For apply,
    // retain even the callback's own closure source: the spread tail may hold
    // both values, or the callee may pass a new closure to a fixed callback.
    fn forwarded_writes(
        &mut self,
        arguments: &[ClosureInfo],
        spread: bool,
        bindings: &mut Bindings<'_>,
    ) {
        for (i, arg) in arguments.iter().enumerate() {
            if arg.writes.is_empty() && arg.returned_writes.is_empty() {
                continue;
            }
            let mut callback = arg.clone();
            callback.signature = None;
            // The callee may also invoke a callback produced by this argument.
            merge_writes(
                &mut callback.writes,
                std::mem::take(&mut callback.returned_writes),
            );
            if spread {
                self.apply_writes(&callback, arguments, bindings);
            } else {
                let mut inputs = arguments.to_vec();
                inputs.remove(i);
                self.apply_writes(&callback, &inputs, bindings);
            }
        }
    }

    fn apply_writes(
        &mut self,
        binding: &ClosureInfo,
        arguments: &[ClosureInfo],
        bindings: &mut Bindings<'_>,
    ) {
        // This call may supply the callee of a later call, including via
        // apply, a collection operation or an expression in head position.
        if let Some(candidates) = &mut self.candidates {
            for (&id, sources) in &binding.returned_writes {
                candidates
                    .writes
                    .entry(id)
                    .or_default()
                    .extend(binding.write_sources(sources, arguments));
            }
        }
        for (&id, sources) in &binding.writes {
            let Some(target) = bindings.values.get_mut(&BindingId::Local(id)) else {
                continue;
            };
            let values = binding.write_sources(sources, arguments);
            self.writes.entry(id).or_default().extend(&values);
            target.conversion = false;
            target.value.extend(&values);
            if let Some(assigned) = self.assignments.get_mut(&id) {
                // A callback may install a different callable in a captured
                // slot. Later invocations must see its returns and throws,
                // even if the slot previously held a known function.
                target.join(assigned.clone());
                let before = assigned.value.len();
                assigned.value.extend(values);
                self.assignments_changed |= assigned.value.len() != before;
            }
        }
    }

    fn call(&mut self, signature: &ClosureReturn, args: &[ClosureInfo]) -> Sources {
        self.stored
            .extend(Self::resolve(signature, &signature.stored, args));
        self.stream_accumulators.extend(Self::resolve(
            signature,
            &signature.stream_accumulators,
            args,
        ));
        self.thrown
            .extend(Self::resolve(signature, &signature.thrown, args));
        if let Some(candidates) = &mut self.candidates {
            candidates.callback_thrown.extend(Self::resolve(
                signature,
                &signature.returned_callback_thrown,
                args,
            ));
            // A helper can select a callable argument with captured writes.
            for (index, argument) in args.iter().enumerate() {
                let id = signature.parameters.start + index.min(signature.fixed_args);
                if signature.sources.contains(&Source::Argument(id)) {
                    merge_writes(&mut candidates.writes, argument.writes.clone());
                    merge_writes(
                        &mut candidates.returned_writes,
                        argument.returned_writes.clone(),
                    );
                }
            }
        }
        Self::resolve(signature, &signature.sources, args)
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
                    Source::CallbackThrown(_) => result.extend(&arg.callback_thrown),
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
            self.expr(expr, bindings);
        }
        self.expr(result, bindings)
    }

    fn assignment<'a>(&mut self, args: &'a [Value], bindings: &mut Bindings<'a>) -> ClosureInfo {
        let mut result = ClosureInfo::default();
        for [target, value] in args.as_chunks::<2>().0 {
            if let Value::Symbol(name) = target {
                let info = self.binding(value, bindings);
                let id = bindings.id(name);
                if let BindingId::Local(id) = id
                    && self.captured.contains(&id)
                {
                    self.writes.entry(id).or_default().extend(&info.value);
                    self.assignments_changed |= match self.assignments.entry(id) {
                        Entry::Occupied(mut slot) => slot.get_mut().join(info.clone()),
                        Entry::Vacant(slot) => {
                            slot.insert(info.clone());
                            true
                        }
                    };
                }
                result = info.clone();
                bindings.values.insert(id, info);
            }
        }
        result
    }

    fn loop_result<'a>(&mut self, args: &'a [Value], bindings: &mut Bindings<'a>) -> Sources {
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
                info.conversion = false;
                slots.push((name.as_str(), info));
            }
        }

        let outer_recur = self.recur.take();
        let result = loop {
            self.recur = Some(vec![ClosureInfo::default(); slots.len()]);
            let mut scope = bindings.clone();
            for (name, info) in &slots {
                scope.bind(name, info.clone());
            }
            let result = self.body(body, &mut scope);

            // Each recur argument rebinds its corresponding slot. Iterate
            // until dependencies also account for values from earlier iterations.
            let mut changed = false;
            let updates = self.recur.take().expect("loop has active recur bindings");
            for ((_, slot), update) in slots.iter_mut().zip(updates) {
                changed |= slot.join(update);
            }
            changed |= bindings.join(scope);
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
        bindings: &mut Bindings<'a>,
    ) -> Sources {
        items
            .into_iter()
            .flat_map(|item| self.expr(item, bindings))
            .collect()
    }

    fn binding_value<'a>(&mut self, expr: &'a Value, bindings: &mut Bindings<'a>) -> Sources {
        let binding = self.binding(expr, bindings);
        if let Some(candidates) = &mut self.candidates {
            candidates.callback_thrown.extend(binding.callback_thrown);
            merge_writes(&mut candidates.writes, binding.writes);
            merge_writes(&mut candidates.returned_writes, binding.returned_writes);
        }
        binding.value
    }

    fn indirect_call<'a>(
        &mut self,
        binding: ClosureInfo,
        args: &'a [Value],
        bindings: &mut Bindings<'a>,
    ) -> Sources {
        let arguments = self.arguments(args, bindings);
        if binding.stores_argument {
            self.stored
                .extend(arguments.iter().flat_map(|arg| &arg.value));
        }
        if binding.conversion {
            self.conversion_effects(&arguments, bindings);
            return Sources::new();
        }
        self.apply_writes(&binding, &arguments, bindings);
        // Even a known lambda can invoke a callback with a freshly created
        // closure, or pass a callback back to itself. Preserve those writes
        // when the caller discards the result or catches the throw.
        self.forwarded_writes(&arguments, true, bindings);
        match &binding.signature {
            Some(signature) => self.call(signature, &arguments),
            // An unknown callback may forward any of its arguments.
            None => {
                self.thrown.extend(binding.callback_thrown);
                let mut sources = binding.callback_result.clone();
                for arg in arguments {
                    // A helper can forward an argument through a throw,
                    // even if it discards the normal return value.
                    self.thrown.extend(&arg.value);
                    sources.extend(arg.value);
                }
                sources
            }
        }
    }

    fn expr<'a>(&mut self, expr: &'a Value, bindings: &mut Bindings<'a>) -> Sources {
        match expr {
            Value::Symbol(_) => self.binding_value(expr, bindings),
            Value::Vector(items) => self.expressions(items, bindings),
            Value::Map(_) | Value::MapLiteral(_) => self.expressions(
                expr.map_entries().flat_map(|(key, value)| [key, value]),
                bindings,
            ),
            Value::List(items) => {
                // A macro can splice a native predicate into the head.
                // The result is boolean, but its argument can assign or throw.
                let Some((head, args)) = items.split_first() else {
                    return Sources::new();
                };
                if *head == Value::NativeFunc(crate::builtins::type_ops::is_nil) {
                    self.expressions(args, bindings);
                    return Sources::new();
                }
                let Value::Symbol(op) = head else {
                    let callee = self.binding(head, bindings);
                    return self.indirect_call(callee, args, bindings);
                };

                // Expand only a statically visible apply tail. Dynamic
                // spreads still require the conservative forwarding rules.
                if matches!(op.as_str(), "apply" | "txn-apply")
                    && let [callee @ Value::Symbol(_), prefix @ .., tail] = args
                    && self.binding(callee, bindings).conversion
                {
                    let elements = match tail {
                        Value::Vector(items) => Some(items.as_slice()),
                        Value::List(items)
                            if let [Value::Symbol(list), items @ ..] = items.as_slice()
                                && list == "list"
                                && bindings.get(list).is_none()
                                && matches!(self.env.get(list), Some(Value::NativeFunc(_))) =>
                        {
                            Some(items)
                        }
                        _ => None,
                    };
                    if let Some(elements) = elements {
                        let mut arguments = self.arguments(prefix, bindings);
                        arguments.extend(self.arguments(elements, bindings));
                        self.conversion_effects(&arguments, bindings);
                        return Sources::new();
                    }
                }

                if !is_codegen_special_form(op)
                    && let Some(binding) = bindings.get(op).cloned()
                {
                    return self.indirect_call(binding, args, bindings);
                }

                let signature = match self.env.get(op) {
                    Some(Value::UserFunc {
                        jit_code: Some(code),
                        ..
                    }) if !is_codegen_special_form(op) => self.compiled.get(&code),
                    _ => None,
                };
                // A known function can also have builtin return rules below.
                // Both consumers must see the same argument values and effects.
                let arguments = signature.map(|_| self.arguments(args, bindings));
                let stream = crate::forms::records::stream_operation(op);
                let mut result = match op.as_str() {
                    "lambda"
                        if self.candidates.is_none()
                            || !matches!(args.first(), Some(Value::List(_))) =>
                    {
                        Sources::from([Source::Closure])
                    }
                    "lambda" | "let" | "let*" | "if" => self.binding_value(expr, bindings),
                    "when" | "unless" => {
                        self.expressions(args.first(), bindings);
                        let mut taken = bindings.clone();
                        let result = self.body(args.get(1..).unwrap_or_default(), &mut taken);
                        bindings.join(taken);
                        result
                    }
                    "while" => {
                        self.expressions(args.first(), bindings);
                        let mut result = Sources::new();
                        loop {
                            let mut iteration = bindings.clone();
                            result.extend(
                                self.body(args.get(1..).unwrap_or_default(), &mut iteration),
                            );
                            self.expressions(args.first(), &mut iteration);
                            if !bindings.join(iteration) {
                                break result;
                            }
                        }
                    }
                    "progn" | "do" => self.body(args, bindings),
                    "and" | "or" => {
                        let mut result = self.expressions(args.first(), bindings);
                        let mut next = bindings.clone();
                        for item in args.iter().skip(1) {
                            result.extend(self.expr(item, &mut next));
                            bindings.join(next.clone());
                        }
                        result
                    }
                    "cond" => {
                        let mut result = Sources::new();
                        let mut taken = Vec::new();
                        for branch in args {
                            if let Value::List(items) = branch
                                && let Some((condition, body)) = items.split_first()
                            {
                                let test = self.expr(condition, bindings);
                                if body.is_empty() {
                                    result.extend(test);
                                    taken.push(bindings.clone());
                                } else {
                                    let mut scope = bindings.clone();
                                    result.extend(self.body(body, &mut scope));
                                    taken.push(scope);
                                }
                            }
                        }
                        for scope in taken {
                            bindings.join(scope);
                        }
                        result
                    }
                    "loop" => self.loop_result(args, bindings),
                    "recur" => {
                        let updates: Vec<_> =
                            args.iter().map(|arg| self.binding(arg, bindings)).collect();
                        if let Some(recur) = &mut self.recur {
                            for (slot, update) in recur.iter_mut().zip(updates) {
                                slot.join(update);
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
                                    ..ClosureInfo::default()
                                }
                            } else {
                                ClosureInfo::default()
                            };
                            loop {
                                let mut scope = bindings.clone();
                                scope.bind(name, info.clone());
                                self.body(body, &mut scope);
                                if !bindings.join(scope) {
                                    break;
                                }
                            }
                        }
                        Sources::new()
                    }
                    "try" => {
                        if let Some((Value::List(clause), body)) = args.split_last()
                            && matches!(clause.first(), Some(Value::Symbol(op)) if op == "catch")
                        {
                            let outer_thrown = std::mem::take(&mut self.thrown);
                            let mut completed = bindings.clone();
                            let mut result = self.body(body, &mut completed);
                            let caught = std::mem::replace(&mut self.thrown, outer_thrown);
                            let mut scope = bindings.clone();
                            scope.join(completed.clone());
                            if let Some(Value::Symbol(name)) = clause.get(1) {
                                scope.bind(
                                    name,
                                    ClosureInfo {
                                        value: caught,
                                        ..ClosureInfo::default()
                                    },
                                );
                            }
                            result.extend(
                                self.body(
                                    clause.as_slice().get(2..).unwrap_or_default(),
                                    &mut scope,
                                ),
                            );
                            bindings.leave_scope(scope);
                            bindings.join(completed);
                            result
                        } else {
                            self.body(args, bindings)
                        }
                    }
                    "throw" => {
                        let thrown = self.expressions(args, bindings);
                        self.thrown.extend(thrown);
                        Sources::new()
                    }
                    // A returned cell is itself a callable. Its eventual
                    // arguments are unknown while compiling its constructor.
                    "local-cell" if signature.is_none() => {
                        self.expressions(args, bindings);
                        Sources::from([Source::Closure])
                    }
                    name if signature.is_none() && crate::jit::retains_callback(name) => {
                        let inputs = self.arguments(args, bindings);
                        let index = usize::from(!matches!(name, "atom" | "ref"));
                        if let Some(stored) = inputs.get(index) {
                            self.stored.extend(&stored.value);
                        }
                        Sources::new()
                    }
                    // sort retains elements and unary min/max return their input unchanged.
                    "sort" | "min" | "max" | "list" | "cons" | "car" | "first" | "cdr" | "rest"
                    | "nth" | "get" | "zip" | "append" | "conj" | "reverse" | "last"
                    | "butlast" | "flatten" | "take" | "drop" | "vector" | "hash-map" | "keys"
                    | "vals" | "assoc" | "dissoc" | "merge" | "select-keys" | "get-in"
                    | "hash-set" | "set" | "disj" | "set-items" | "error-value" => {
                        if let Some(arguments) = &arguments {
                            arguments
                                .iter()
                                .flat_map(|arg| &arg.value)
                                .copied()
                                .collect()
                        } else {
                            self.expressions(args, bindings)
                        }
                    }
                    "setq" => self.binding_value(expr, bindings),
                    "defvar" => {
                        if let [Value::Symbol(name), init, ..] = args {
                            let mut initialized = bindings.clone();
                            let info = self.binding(init, &mut initialized);
                            initialized.values.insert(BindingId::Global(name), info);
                            bindings.join(initialized);
                        }
                        Sources::new()
                    }
                    "convert-records" if signature.is_none() => {
                        let arguments = self.arguments(args, bindings);
                        self.conversion_effects(&arguments, bindings);
                        Sources::new()
                    }
                    name if stream.is_some()
                        || (name == "pmap" && signature.is_none())
                        || matches!(
                            name,
                            "apply"
                                | "txn-apply"
                                | "sort-by"
                                | "map-indexed"
                                | "map-keys"
                                | "map-vals"
                                | "update"
                                | "map"
                                | "filter"
                                | "reduce"
                                | "find"
                                | "some"
                                | "every"
                                | "for-each"
                        ) =>
                    {
                        let mut inputs = self.arguments(args, bindings);
                        // The width is evaluated first, but is neither the
                        // callback nor an input that reaches its result.
                        if op == "pmap" && !inputs.is_empty() {
                            inputs.remove(0);
                        }
                        let index = if op == "update" { 2 } else { 0 };
                        if inputs.len() <= index {
                            return Sources::new();
                        }
                        let callback = inputs.remove(index);
                        if callback.stores_argument {
                            self.stored.extend(inputs.iter().flat_map(|arg| &arg.value));
                        }
                        // File records and generated indices contain no closures.
                        // Only the reducer also receives the initial Lisp value.
                        match stream {
                            Some(Operation::Reduce) => {
                                inputs.truncate(1);
                                inputs.push(ClosureInfo::default());
                            }
                            Some(_) => inputs = vec![ClosureInfo::default()],
                            None => {}
                        }
                        // The output can retain keys, values or callback arguments.
                        let mut result: Sources =
                            inputs.iter().flat_map(|arg| &arg.value).copied().collect();
                        if matches!(op.as_str(), "apply" | "txn-apply") {
                            self.forwarded_writes(&inputs, true, bindings);
                            // Any element of the spread sequence may supply a fixed or rest argument.
                            if let (Some(signature), Some(tail)) =
                                (&callback.signature, inputs.last().cloned())
                            {
                                let count = signature.fixed_args
                                    + usize::from(
                                        signature.parameters.len() > signature.fixed_args,
                                    );
                                if inputs.len() < count {
                                    inputs.resize(count, tail);
                                }
                            }
                        } else if op == "map-indexed" {
                            inputs.insert(0, ClosureInfo::default());
                        } else if op == "update" {
                            // The old value comes from the map, not the key.
                            inputs.remove(1);
                        }
                        self.apply_writes(&callback, &inputs, bindings);
                        let mapped = if let Some(signature) = &callback.signature {
                            self.call(signature, &inputs)
                        } else {
                            self.thrown.extend(callback.callback_thrown);
                            self.thrown.extend(inputs.iter().flat_map(|arg| &arg.value));
                            callback.callback_result
                        };
                        if let Some(operation) = stream {
                            if operation != Operation::Reduce {
                                return Sources::new();
                            }
                            self.stream_accumulators.extend(&result);
                            self.stream_accumulators.extend(&mapped);
                        }
                        match op.as_str() {
                            "every" | "for-each" => Sources::new(),
                            "filter" | "find" | "sort-by" => result,
                            _ => {
                                result.extend(mapped);
                                result
                            }
                        }
                    }
                    "merge-with" => {
                        let args = arguments
                            .as_deref()
                            .map(std::borrow::Cow::Borrowed)
                            .unwrap_or_else(|| {
                                std::borrow::Cow::Owned(self.arguments(args, bindings))
                            });
                        let mut result = Sources::new();
                        if let Some((callback, inputs)) = args.split_first() {
                            result.extend(&callback.callback_result);
                            result.extend(inputs.iter().flat_map(|arg| &arg.value));
                        }
                        result
                    }
                    "quote" => Sources::new(),
                    _ => {
                        // Even calls with a numeric or nil result (including
                        // spawn) can evaluate arguments that assign or throw.
                        if signature.is_none() {
                            self.expressions(args, bindings);
                        }
                        Sources::new()
                    }
                };
                if let Some((signature, arguments)) = signature.zip(arguments) {
                    self.forwarded_writes(&arguments, false, bindings);
                    result.extend(self.call(signature, &arguments));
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
            let mut analysis = Analysis {
                env,
                compiled: &known_returns,
                next_parameter: 0,
                parameter_ranges: HashMap::new(),
                captured: HashSet::new(),
                assignments: HashMap::new(),
                assignments_changed: false,
                writes: HashMap::new(),
                thrown: Sources::new(),
                stream_accumulators: Sources::new(),
                stored: Sources::new(),
                recur: None,
                candidates: None,
            };
            // Captures share lexical bindings. Account for assignments that
            // occur after a lambda's creation, then propagate those sources
            // through any other assignments that consume its result.
            let result = loop {
                analysis.assignments_changed = false;
                let (result, _) = analysis.summarize(
                    args.len(),
                    args.iter().chain(rest_param).map(String::as_str),
                    body,
                    Bindings::default(),
                );
                if !analysis.assignments_changed {
                    break result;
                }
            };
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
