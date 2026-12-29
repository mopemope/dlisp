//! Resolve only the closed subset whose free names we can identify statically.
//! Do not expand against the importing program's macro environment.
use super::{Binding, Bindings, HashMap, HashSet, Value, local_name};
use crate::forms::{defun, dolist, dotimes, lambda, loop_expr};
use crate::sequence::Sequence;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Function { core: bool },
    Expression,
    State,
    Dispatch,
}

impl Kind {
    pub fn of(form: &super::LocatedForm, libs: &super::libraries::Libraries) -> Self {
        match super::declaration(&form.value) {
            Some(("defun", _)) => Self::Function {
                core: libs.core.as_ref() == Some(&form.span.source_id),
            },
            Some(("defvar", _)) if libs.clojure.as_ref() == Some(&form.span.source_id) => {
                Self::State
            }
            Some(("defmulti" | "defprotocol", _)) if libs.clojure.is_some() => Self::Dispatch,
            _ => Self::Expression,
        }
    }
}

struct Names<'a> {
    pub bindings: &'a Bindings,
    pub aliases: &'a HashMap<String, usize>,
    pub position: usize,
    checking: bool,
    core: bool,
}

pub(super) fn check_order(
    aliases: &HashMap<String, usize>,
    position: usize,
    name: &str,
) -> Result<(), String> {
    if let Some((alias, _)) = name.split_once('/')
        && let Some(start) = aliases.get(alias)
        && position < *start
    {
        return Err(format!("'{name}' used before import"));
    }
    Ok(())
}

impl Names<'_> {
    fn lookup(&self, name: &str) -> Result<Option<&Binding>, String> {
        check_order(self.aliases, self.position, name)?;
        if self.core && crate::codegen::COMPILED_BUILTINS.contains(&name) {
            return Ok(None);
        }
        let binding = self.bindings.get(name);
        if let Some(Binding::Private(_, Some(start))) = binding
            && self.position < *start
        {
            return Err(format!("'{name}' used before declaration"));
        }
        Ok(binding)
    }
}

pub(super) fn form(
    value: &mut Value,
    position: usize,
    bindings: &Bindings,
    aliases: &HashMap<String, usize>,
    kind: Kind,
    checking: bool,
) -> Result<(), String> {
    let names = Names {
        bindings,
        aliases,
        position,
        checking,
        core: matches!(kind, Kind::Function { core: true }),
    };
    let mut locals = HashSet::new();
    if matches!(kind, Kind::Function { .. }) {
        let Value::List(items) = value else {
            unreachable!()
        };
        let [_, Value::Symbol(key), args @ ..] = items.as_slice() else {
            unreachable!()
        };
        let Binding::Function(internal, ..) = &bindings[key] else {
            unreachable!()
        };
        let (params, rest) = lambda::parameters(args)?;
        for name in params.into_iter().chain(rest) {
            if name == "&rest" || !locals.insert(name) {
                return Err(format!("duplicate or invalid parameter in '{key}'"));
            }
        }
        *items.get_mut(1).unwrap() = Value::Symbol(internal.clone());
        Scope {
            names: &names,
            locals: &locals,
            in_loop: false,
        }
        .body(items.iter_mut().skip(3))
    } else {
        let scope = Scope {
            names: &names,
            locals: &locals,
            in_loop: false,
        };
        if matches!(kind, Kind::State) || (matches!(kind, Kind::Dispatch) && !checking) {
            scope.initialize(value)
        } else {
            scope.resolve(value)
        }
    }
}

#[derive(Clone, Copy)]
struct Scope<'a> {
    names: &'a Names<'a>,
    locals: &'a HashSet<String>,
    in_loop: bool,
}

impl Scope<'_> {
    // defprotocol produces a do of defvars. Only the declarations discovered
    // during linking can allocate private slots, never an arbitrary macro.
    fn initialize(self, value: &mut Value) -> Result<(), String> {
        let Value::List(items) = value else {
            return Err("expected a dispatch declaration".into());
        };
        match items.as_slice() {
            [Value::Symbol(op), ..] if op == "do" => {
                for item in items.iter_mut().skip(1) {
                    self.initialize(item)?;
                }
                Ok(())
            }
            [Value::Symbol(op), Value::Symbol(key), _] if op == "defvar" => {
                let Some(Binding::Private(internal, _)) = self.names.lookup(key)? else {
                    return Err(format!("unknown dispatch binding '{key}'"));
                };
                *items.get_mut(1).unwrap() = Value::Symbol(internal.clone());
                self.resolve(items.get_mut(2).unwrap())
            }
            _ => Err("invalid dispatch declaration".into()),
        }
    }

    fn resolve(self, expr: &mut Value) -> Result<(), String> {
        if stacker::remaining_stack().is_some_and(|n| n < 256 * 1024) {
            return Err("module expression too deeply nested".into());
        }
        match expr {
            Value::Symbol(s) if !self.locals.contains(s) => {
                *expr = match self.names.lookup(s)? {
                    Some(Binding::Constant(v)) => v.clone(),
                    Some(Binding::Function(internal, ..) | Binding::Private(internal, _)) => {
                        Value::Symbol(internal.clone())
                    }
                    Some(Binding::Macro(..)) => {
                        return Err(format!("module macro '{s}' requires a call"));
                    }
                    None if dlisp_runtime::builtin_values::id(s).is_some()
                        || matches!(s.as_str(), "json-parse" | "json-stringify") =>
                    {
                        return Ok(());
                    }
                    None => return Err(format!("unbound module name '{s}'")),
                }
            }
            Value::List(items) if !items.is_empty() => self.call(items)?,
            Value::Vector(items) => self.body(items.iter_mut())?,
            Value::Map(pairs) => {
                // A macro can build a map whose *keys* are also expressions.
                *expr = Value::MapLiteral(std::mem::take(pairs).into_iter().collect());
                self.resolve(expr)?;
            }
            Value::MapLiteral(pairs) => {
                for (k, v) in pairs {
                    self.resolve(k)?;
                    self.resolve(v)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn body<'a>(self, mut exprs: impl Iterator<Item = &'a mut Value>) -> Result<(), String> {
        exprs.try_for_each(|expr| self.resolve(expr))
    }

    fn call(self, items: &mut Sequence) -> Result<(), String> {
        let [Value::Symbol(op), args @ ..] = items.as_slice() else {
            return self.body(items.iter_mut());
        };
        // The bundled methods/defmethod macros pass the registry key as
        // quoted data. Check its declaration without rewriting the key.
        if op == "clojure.op.multi"
            && let [_, Value::List(quoted), _] = args
            && let [Value::Symbol(quote), Value::Symbol(name)] = quoted.as_slice()
            && quote == "quote"
        {
            self.names.lookup(name)?;
        }
        match op.as_str() {
            "quote" => return Ok(()),
            "backquote" if self.names.checking => return Ok(()),
            "let" | "let*" => {
                let sequential = op == "let*";
                let mut locals = self.locals.clone();
                let Some(Value::List(pairs)) = items.get_mut(1) else {
                    return Err("expected module let bindings".into());
                };
                for pair in pairs {
                    let Value::List(parts) = pair else {
                        return Err("invalid module let binding".into());
                    };
                    if parts.len() != 2 {
                        return Err("expected (name value)".into());
                    }
                    let visible = if sequential { &locals } else { self.locals };
                    Scope {
                        locals: visible,
                        ..self
                    }
                    .resolve(parts.get_mut(1).unwrap())?;
                    locals.insert(local_name(&parts[0])?.to_owned());
                }
                return Scope {
                    locals: &locals,
                    ..self
                }
                .body(items.iter_mut().skip(2));
            }
            "loop" | "dotimes" | "dolist" => {
                let mut locals = self.locals.clone();
                let is_loop = op == "loop";
                if is_loop {
                    for (name, _) in loop_expr::loop_bindings(args)? {
                        locals.insert(name.clone());
                    }
                } else {
                    let (name, _) = if op == "dotimes" {
                        dotimes::binding(args)?
                    } else {
                        dolist::binding(args)?
                    };
                    locals.insert(name.clone());
                }
                // All initializers see the enclosing bindings and recur target.
                let Some(Value::List(pairs) | Value::Vector(pairs)) = items.get_mut(1) else {
                    unreachable!("validated loop header")
                };
                self.body(pairs.iter_mut().skip(1).step_by(2))?;
                return Scope {
                    locals: &locals,
                    in_loop: is_loop || self.in_loop,
                    ..self
                }
                .body(items.iter_mut().skip(2));
            }
            "recur" if !self.in_loop => {
                return Err("recur requires a loop in the same function".into());
            }
            "lambda" => {
                let (params, rest) = lambda::parameters(args)?;
                let mut locals = self.locals.clone();
                locals.extend(params);
                locals.extend(rest);
                return Scope {
                    locals: &locals,
                    in_loop: false,
                    ..self
                }
                .body(items.iter_mut().skip(2));
            }
            "setq" => {
                if args.is_empty() || !args.len().is_multiple_of(2) {
                    return Err("setq requires pairs of (symbol value) arguments".into());
                }
                for target in items.iter_mut().skip(1).step_by(2) {
                    let name = local_name(target)?;
                    if self.locals.contains(name) {
                        continue;
                    }
                    if let Some(Binding::Private(internal, None)) = self.names.lookup(name)? {
                        *target = Value::Symbol(internal.clone());
                    } else {
                        return Err(format!("cannot assign non-local module name '{name}'"));
                    }
                }
                return self.body(items.iter_mut().skip(2).step_by(2));
            }
            "cond" => {
                for clause in items.iter_mut().skip(1) {
                    let Value::List(parts) = clause else {
                        return Err("cond clause must be a list".into());
                    };
                    self.body(parts.iter_mut())?;
                }
                return Ok(());
            }
            "try" => {
                let mut body = items.iter_mut().skip(1);
                if let Some(last) = body.next_back() {
                    self.body(body)?;
                    if let Value::List(clause) = last
                        && matches!(clause.first(), Some(Value::Symbol(s)) if s == "catch")
                    {
                        let mut locals = self.locals.clone();
                        let var = clause.get(1).ok_or("catch requires a variable name")?;
                        locals.insert(local_name(var)?.to_owned());
                        return Scope {
                            locals: &locals,
                            ..self
                        }
                        .body(clause.iter_mut().skip(2));
                    }
                    self.resolve(last)?;
                }
                return Ok(());
            }
            "if" | "progn" | "do" | "and" | "or" | "when" | "unless" | "throw" | "while"
            | "recur" | "spawn" => {}
            // A local value cannot override syntax or turn a dynamic load into a local call.
            "defvar" | "defun" | "backquote" => {
                return Err(format!("unsupported module form '{op}'"));
            }
            _ if defun::is_interpreter_only_special_form(op) => {
                return Err(format!("unsupported module form '{op}'"));
            }
            _ if self.locals.contains(op) => {}
            _ => match self.names.lookup(op)? {
                None if crate::codegen::COMPILED_BUILTINS.contains(&op.as_str()) => {}
                Some(Binding::Private(internal, _)) => {
                    *items.get_mut(0).unwrap() = Value::Symbol(internal.clone());
                }
                Some(Binding::Function(internal, params, _)) => {
                    let valid = match params.as_slice() {
                        [fixed @ .., Value::Symbol(rest), _] if rest == "&rest" => {
                            args.len() >= fixed.len()
                        }
                        _ => params.len() == args.len(),
                    };
                    if !valid {
                        return Err(format!("wrong argument count for '{op}'"));
                    }
                    *items.get_mut(0).unwrap() = Value::Symbol(internal.clone());
                }
                Some(Binding::Macro(
                    Value::Macro {
                        args: fixed,
                        rest_param,
                        ..
                    },
                    _,
                )) if self.names.checking => {
                    if args.len() < fixed.len()
                        || (rest_param.is_none() && args.len() != fixed.len())
                    {
                        return Err(format!("wrong argument count for '{op}'"));
                    }
                    return Ok(());
                }
                _ => return Err(format!("unsupported or unbound module call '{op}'")),
            },
        }
        self.body(items.iter_mut().skip(1))
    }
}
