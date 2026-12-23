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
            let (head, args) = items.split_first_mut().unwrap();
            let Value::Symbol(op) = head else {
                return Err("module calls require a named function".into());
            };
            match op.as_str() {
                "quote" => return Ok(()),
                "let" | "let*" => {
                    let Some((Value::List(pairs), body)) = args.split_first_mut() else {
                        return Err("expected module let bindings".into());
                    };
                    let mut scope = locals.clone();
                    for pair in pairs {
                        let Value::List(parts) = pair else {
                            return Err("invalid module let binding".into());
                        };
                        let [target, value] = parts.as_mut_slice() else {
                            return Err("expected (name value)".into());
                        };
                        expression(value, names, if op == "let" { locals } else { &scope })?;
                        scope.insert(local_name(target)?.to_owned());
                    }
                    for item in body {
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
