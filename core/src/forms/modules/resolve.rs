//! Resolve only the closed subset whose free names we can identify statically.
//! Do not expand against the importing program's macro environment.
use super::{Binding, Bindings, HashMap, HashSet, Value, local_name};

pub(super) struct Names<'a> {
    pub bindings: &'a Bindings,
    pub aliases: &'a HashMap<String, usize>,
    pub position: usize,
}

impl Names<'_> {
    fn lookup(&self, name: &str) -> Result<Option<&Binding>, String> {
        if let Some((alias, _)) = name.split_once('/')
            && let Some(start) = self.aliases.get(alias)
            && self.position < *start
        {
            return Err(format!("'{name}' used before import"));
        }
        Ok(self.bindings.get(name))
    }
}

pub(super) fn expression(
    expr: &mut Value,
    names: &Names<'_>,
    locals: &HashSet<String>,
) -> Result<(), String> {
    match expr {
        Value::Symbol(s) if !locals.contains(s) => {
            *expr = match names.lookup(s)? {
                Some(Binding::Constant(v)) => v.clone(),
                Some(Binding::Function(internal, _)) => Value::Symbol(internal.clone()),
                None => return Err(format!("unbound module name '{s}'")),
            }
        }
        Value::List(items) if !items.is_empty() => {
            let mut args = items.iter_mut();
            let head = args.next().unwrap();
            let Value::Symbol(op) = head else {
                return Err("module calls require a named function".into());
            };
            match op.as_str() {
                "quote" => return Ok(()),
                "let" | "let*" => {
                    let Some(Value::List(pairs)) = args.next() else {
                        return Err("expected module let bindings".into());
                    };
                    let mut scope = locals.clone();
                    for pair in pairs {
                        let Value::List(parts) = pair else {
                            return Err("invalid module let binding".into());
                        };
                        if parts.len() != 2 {
                            return Err("expected (name value)".into());
                        };
                        let mut fields = parts.iter_mut();
                        let target = fields.next().unwrap();
                        let value = fields.next().unwrap();
                        expression(value, names, if op == "let" { locals } else { &scope })?;
                        scope.insert(local_name(target)?.to_owned());
                    }
                    for item in args {
                        expression(item, names, &scope)?;
                    }
                    return Ok(());
                }
                "if" | "progn" | "do" | "and" | "or" | "when" | "unless" | "throw" => {}
                _ if locals.contains(op) => {
                    return Err(format!("unsupported dynamic module call '{op}'"));
                }
                _ if crate::codegen::COMPILED_BUILTINS.contains(&op.as_str()) => {}
                _ => match names.lookup(op)? {
                    Some(Binding::Function(internal, params)) => {
                        if params.len() != args.len() {
                            return Err(format!("wrong argument count for '{op}'"));
                        }
                        *op = internal.clone();
                    }
                    _ => return Err(format!("unsupported or unbound module call '{op}'")),
                },
            }
            for arg in args {
                expression(arg, names, locals)?;
            }
        }
        Value::Vector(items) => {
            for item in items {
                expression(item, names, locals)?;
            }
        }
        Value::MapLiteral(pairs) => {
            for (k, v) in pairs {
                expression(k, names, locals)?;
                expression(v, names, locals)?;
            }
        }
        _ => {}
    }
    Ok(())
}
