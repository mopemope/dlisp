use crate::ast::Value;
use dlisp_runtime::http_cancel::NativeLoop;
use dlisp_runtime::text::{self, Output};
use futures::future::LocalBoxFuture;

fn invoke(name: &str, args: &[Value]) -> Result<Value, String> {
    let mut ticks = NativeLoop::default();
    let mut strings = Vec::with_capacity(args.len());
    for arg in args {
        ticks.step()?;
        strings.push(match arg {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        });
    }
    Ok(match text::call(name, &strings)? {
        Output::Missing => Value::Nil,
        Output::Bool(b) => Value::Bool(b),
        Output::Text(s) => Value::String(s),
        Output::Parts(parts) => {
            let mut values = Vec::with_capacity(parts.len());
            for part in parts {
                ticks.step()?;
                values.push(Value::String(part.to_owned()));
            }
            Value::List(values.into())
        }
    })
}

macro_rules! builtin {
    ($func:ident, $name:literal) => {
        pub(super) fn $func(args: &[Value]) -> LocalBoxFuture<'static, Result<Value, String>> {
            Box::pin(std::future::ready(invoke($name, args)))
        }
    };
}

builtin!(string_lines, "string-lines");
builtin!(string_split_whitespace, "string-split-whitespace");
builtin!(string_split_once, "string-split-once");
builtin!(string_strip_prefix, "string-strip-prefix");
builtin!(string_strip_suffix, "string-strip-suffix");
builtin!(path_join, "path-join");
builtin!(path_parent, "path-parent");
builtin!(path_name, "path-name");
builtin!(path_stem, "path-stem");
builtin!(path_extension, "path-extension");
builtin!(path_absolute_p, "path-absolute?");
