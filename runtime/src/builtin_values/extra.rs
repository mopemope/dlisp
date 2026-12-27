//! Adapters whose arity or value representation differs from the direct FFI.
use super::Ptr;
pub use super::next_symbol_id;
use crate::errors::{gc_string, raise_message};
use crate::http_cancel::native_try;
use crate::print::format_lisp_value;
use crate::value::ValueType::{
    Atom, Bool, Channel, Closure, Error, Float, Int, List, Nil, String as Text, Symbol, Vector,
};
use crate::{dlisp_make_float, dlisp_make_int, dlisp_make_nil, dlisp_throw_sentinel};
use std::io::Write;

/// Keep the full i64 exponent, including its parity and i64::MIN magnitude.
pub fn pow_integer_exponent(mut base: f64, exponent: i64) -> f64 {
    if let Ok(exponent) = i32::try_from(exponent) {
        return base.powi(exponent);
    }
    if exponent < 0 {
        base = base.recip();
    }
    let mut exponent = exponent.unsigned_abs();
    let mut result = 1.0;
    while exponent != 0 {
        if exponent & 1 != 0 {
            result *= base;
        }
        exponent >>= 1;
        if exponent != 0 {
            base *= base;
        }
    }
    result
}

pub fn interpolate(
    fmt: &str,
    count: usize,
    mut argument: impl FnMut(usize) -> String,
) -> Result<String, String> {
    let mut result = String::new();
    let mut arg_idx = 0;
    let chars: Vec<char> = fmt.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        if chars[i] == '{' {
            if i + 1 < len && chars[i + 1] == '{' {
                // Escaped `{{` → literal `{`
                result.push('{');
                i += 2;
            } else if i + 1 < len && chars[i + 1] == '}' {
                // `{}` → substitute next argument
                if arg_idx >= count {
                    return Err(format!(
                        "format: not enough arguments for placeholder #{} (have {} args)",
                        arg_idx + 1,
                        count
                    ));
                }
                result.push_str(&argument(arg_idx));
                arg_idx += 1;
                i += 2;
            } else {
                // Unmatched `{` — just output it literally
                result.push('{');
                i += 1;
            }
        } else if chars[i] == '}' {
            if i + 1 < len && chars[i + 1] == '}' {
                // Escaped `}}` → literal `}`
                result.push('}');
                i += 2;
            } else {
                // Unmatched `}` — just output it literally
                result.push('}');
                i += 1;
            }
        } else {
            result.push(chars[i]);
            i += 1;
        }
    }

    Ok(result)
}

unsafe fn power(base: Ptr, exponent: Ptr) -> Ptr {
    unsafe {
        let Some(b) = number(base) else {
            return raise_message("pow requires numbers");
        };
        match (*exponent).type_ {
            Int => {
                let e = (*exponent).payload.int_val;
                if (*base).type_ == Int && e >= 0 {
                    let Ok(n) = u32::try_from(e) else {
                        return raise_message(&format!("pow: exponent {e} is too large"));
                    };
                    if let Some(i) = (*base).payload.int_val.checked_pow(n) {
                        return dlisp_make_int(i);
                    }
                }
                dlisp_make_float(pow_integer_exponent(b, e))
            }
            Float => dlisp_make_float(b.powf((*exponent).payload.float_val)),
            _ => raise_message("pow requires numbers"),
        }
    }
}

unsafe fn number(v: Ptr) -> Option<f64> {
    unsafe {
        match (*v).type_ {
            Int => Some((*v).payload.int_val as f64),
            Float => Some((*v).payload.float_val),
            _ => None,
        }
    }
}

unsafe fn sorted(coll: Ptr) -> Ptr {
    unsafe {
        if (*coll).type_ == Nil {
            return dlisp_make_nil();
        }
        let Some(items) = native_try!(crate::lists::collect_sequence(coll)) else {
            return raise_message("sort requires a list or vector");
        };
        use crate::higher_order::{SortKey, sort_values};
        let items = native_try!(sort_values(
            items,
            |&v| match (*v).type_ {
                Int => Some(SortKey::Integer((*v).payload.int_val)),
                Float => Some(SortKey::Float((*v).payload.float_val)),
                _ => None,
            },
            |&v| format_lisp_value(v)
        ));
        crate::higher_order::build_collection((*coll).type_ == Vector, &items)
    }
}

unsafe fn pairs(mut map: Ptr, args: &[Ptr]) -> Ptr {
    unsafe {
        for pair in args.as_chunks::<2>().0 {
            map = crate::dlisp_map_assoc(map, pair[0], pair[1]);
            if map == dlisp_throw_sentinel() {
                break;
            }
        }
        map
    }
}

unsafe fn handle_call(name: &str, args: &[Ptr]) -> Ptr {
    unsafe {
        let (kind, ty, arity) = match name {
            "send" => (Channel, "a channel", 2),
            "reset!" => (Atom, "an atom", 2),
            "deref" => (Atom, "an atom", 1),
            _ => (Channel, "a channel", 1),
        };
        if args.len() != arity {
            let noun = if kind == Channel { "channel" } else { "atom" };
            let tail = if arity == 2 { "arguments" } else { "argument" };
            let extra = if arity == 2 { " value" } else { "" };
            return raise_message(&format!(
                "{name} requires exactly {arity} {tail} ({noun}{extra})"
            ));
        }
        let value = args[0];
        if (*value).type_ != kind
            && !(name == "deref" && (*value).type_ == crate::value::ValueType::Ref)
        {
            let actual = match (*value).type_ {
                List => "list".to_string(),
                Error | Closure => "value".to_string(),
                _ => format_lisp_value(crate::dlisp_type_of(value)),
            };
            return raise_message(&format!("{name} requires {ty} as argument 1, got {actual}"));
        }
        match name {
            "send" => crate::dlisp_chan_send(value, args[1]),
            "recv" => crate::dlisp_chan_recv(value),
            "try-recv" => crate::dlisp_chan_try_recv(value),
            "close" => crate::dlisp_chan_close(value),
            "deref" => crate::dlisp_atom_deref(value),
            "reset!" => crate::dlisp_atom_reset(value, args[1]),
            _ => unreachable!(),
        }
    }
}

// Values come from the evaluated argument list, kept alive by the adapter.
pub(super) unsafe fn dispatch(name: &str, args: &[Ptr]) -> Ptr {
    unsafe {
        match (name, args) {
            ("pmap", _) => crate::jobs::parallel::map(args),
            (
                "task" | "task-timeout" | "await" | "join" | "cancel" | "task-status" | "task?",
                _,
            ) => crate::jobs::dispatch(name, args),
            (
                "utf8-encode" | "utf8-decode" | "unix-ms" | "monotonic-ms" | "deadline-ms"
                | "remaining-ms" | "gc-root-count",
                _,
            ) => crate::services::dispatch(name, args),
            ("db-open" | "db-close" | "db-execute" | "db-query" | "db-transaction", _) => {
                crate::db::dispatch(name, args)
            }
            ("http-fetch", _) => crate::client::fetch(args),
            (
                "chan" | "try-send" | "send-timeout" | "recv-timeout" | "select" | "chan-count",
                _,
            ) => crate::concurrency::channel_op(name, args),
            ("error-value", [v]) if (**v).type_ == Error => crate::dlisp_error_value(*v),
            ("error-value", [_]) => raise_message("error-value requires an Error type"),
            ("send" | "recv" | "try-recv" | "close" | "deref" | "reset!", _) => {
                handle_call(name, args)
            }
            ("not", [x]) => crate::dlisp_make_bool(crate::dlisp_is_truthy(*x) == 0),
            ("car" | "cdr", [x]) => {
                if !matches!((**x).type_, List | Nil) {
                    return raise_message(&format!("{name} requires a list argument"));
                }
                if name == "car" {
                    crate::dlisp_car(*x)
                } else {
                    crate::dlisp_cdr(*x)
                }
            }
            ("/", [first, rest @ ..]) if !rest.is_empty() => {
                let mut acc = *first;
                for &x in rest {
                    acc = crate::dlisp_div(acc, x);
                    if acc == dlisp_throw_sentinel() {
                        break;
                    }
                }
                acc
            }
            ("/", _) => raise_message("/ requires at least 2 arguments"),
            ("abs", [v]) => match (**v).type_ {
                Int => match (**v).payload.int_val.checked_abs() {
                    Some(i) => dlisp_make_int(i),
                    None => raise_message("Integer overflow"),
                },
                Float => dlisp_make_float((**v).payload.float_val.abs()),
                _ => raise_message("abs requires a number"),
            },
            ("pow", [b, e]) => power(*b, *e),
            ("pow", _) => raise_message("pow requires exactly 2 arguments (base exp)"),
            ("min" | "max", [first, rest @ ..]) => {
                let mut result = *first;
                for &x in rest {
                    let Some((candidate, current)) = crate::cmp::numbers(x, result) else {
                        return raise_message(&format!("Arguments to {name} must be numbers"));
                    };
                    match crate::cmp::prefer_candidate(name, candidate, current) {
                        Ok(true) => result = x,
                        Ok(false) => (),
                        Err(error) => return raise_message(&error),
                    }
                }
                result
            }
            ("min" | "max", _) => raise_message(&format!("{name} requires at least 1 argument")),
            ("sort", [v]) => sorted(*v),
            ("get", [coll, k]) => crate::dlisp_get(*coll, *k, dlisp_make_nil()),
            ("get", [coll, k, d]) => crate::dlisp_get(*coll, *k, *d),
            ("get", _) => raise_message("get requires 2 or 3 arguments"),
            ("ref" | "ref?" | "txn-snapshot" | "txn-commit!", _) => {
                crate::concurrency::transaction(name, args).unwrap_or_else(raise_message)
            }
            ("hash-set", xs) => crate::maps::update_set(std::ptr::null_mut(), xs, false),
            ("set", [x]) if (**x).type_ == crate::value::ValueType::Set => *x,
            ("set", [x]) => match native_try!(crate::lists::collect_sequence(*x)) {
                Some(xs) => crate::maps::update_set(std::ptr::null_mut(), &xs, false),
                None if (**x).type_ == Nil => {
                    crate::maps::update_set(std::ptr::null_mut(), &[], false)
                }
                _ => raise_message("set requires a list, vector, set or nil"),
            },
            ("set?", [x]) => crate::dlisp_make_bool((**x).type_ == crate::value::ValueType::Set),
            ("set-items", [x]) if (**x).type_ == crate::value::ValueType::Set => {
                let xs: Vec<_> = crate::maps::map_entries((**x).payload.map_val)
                    .map(|(k, _)| k)
                    .collect();
                crate::higher_order::build_collection(true, &xs)
            }
            ("disj", [x, xs @ ..]) if (**x).type_ == crate::value::ValueType::Set => {
                crate::maps::update_set(*x, xs, true)
            }
            ("disj" | "set-items", _) => raise_message(&format!("{name} requires a set")),
            ("set" | "set?", _) => raise_message(&format!("{name} requires exactly 1 argument")),
            ("hash-map", xs) if xs.len().is_multiple_of(2) => pairs(crate::dlisp_make_map(), xs),
            ("hash-map", _) => raise_message("hash-map requires an even number of arguments"),
            ("assoc", [m, xs @ ..]) if !xs.is_empty() && xs.len().is_multiple_of(2) => {
                pairs(*m, xs)
            }
            ("assoc", _) => {
                raise_message("assoc requires a map and even number of key/value pairs")
            }
            ("conj", [coll, xs @ ..]) if !xs.is_empty() => {
                if !matches!(
                    (**coll).type_,
                    List | Nil | Vector | crate::value::ValueType::Set
                ) {
                    return raise_message(&format!(
                        "conj: expected collection, got {}",
                        format_lisp_value(*coll)
                    ));
                }
                xs.iter().fold(*coll, |c, &x| crate::dlisp_conj(c, x))
            }
            ("conj", _) => raise_message("conj requires at least 2 arguments"),
            ("last" | "butlast", [v]) => {
                if !matches!((**v).type_, List | Nil | Vector) {
                    return raise_message(&format!("{name} requires a list or vector argument"));
                }
                if name == "last" {
                    crate::dlisp_last(*v)
                } else {
                    crate::dlisp_butlast(*v)
                }
            }
            ("take", [n, v]) => crate::dlisp_take(*n, *v),
            ("drop", [n, v]) => crate::dlisp_drop(*n, *v),
            ("take" | "drop", _) => raise_message(&format!("{name} requires exactly 2 arguments")),
            ("type-of", [v]) => match (**v).type_ {
                List => gc_string("list"),
                Bool => gc_string("bool"),
                Closure => gc_string("function"),
                _ => crate::dlisp_type_of(*v),
            },
            ("string-append", xs) => {
                let mut text = std::string::String::new();
                for &x in xs {
                    if (*x).type_ != Text {
                        return raise_message("string-append requires string arguments");
                    }
                    text.push_str(&format_lisp_value(x));
                }
                gc_string(&text)
            }
            ("substring", [s, a, b]) => crate::dlisp_substring(*s, *a, *b),
            ("substring", _) => raise_message("substring requires exactly 3 arguments"),
            ("format", [fmt, xs @ ..]) => {
                if (**fmt).type_ != Text {
                    return raise_message("format first argument must be a string");
                }
                gc_string(&native_try!(interpolate(
                    &format_lisp_value(*fmt),
                    xs.len(),
                    |i| format_lisp_value(xs[i])
                )))
            }
            ("format", _) => raise_message("format requires at least 1 argument (format string)"),
            ("gensym", xs) => {
                let prefix = match xs {
                    [] => "G__".to_string(),
                    [p] if matches!((**p).type_, Text | Symbol) => format_lisp_value(*p),
                    [p] => {
                        return raise_message(&format!(
                            "gensym prefix must be a string or symbol, got: {}",
                            format_lisp_value(*p)
                        ));
                    }
                    _ => return raise_message("gensym expects 0 or 1 arguments"),
                };
                let bytes = crate::gc::gc_c_string(&format!("{prefix}{}", next_symbol_id()))
                    .expect("NUL-free prefix");
                crate::dlisp_make_symbol(bytes)
            }
            ("print" | "println" | "print-str" | "eprintln", xs) => {
                let text = xs
                    .iter()
                    .map(|&x| format_lisp_value(x))
                    .collect::<Vec<_>>()
                    .join(" ");
                if name == "eprintln" {
                    let _ = writeln!(std::io::stderr().lock(), "{text}");
                } else {
                    let mut out = std::io::stdout().lock();
                    let _ = write!(out, "{text}{}", if name == "print-str" { "" } else { "\n" });
                    let _ = out.flush();
                }
                dlisp_make_nil()
            }
            ("getenv" | "set-cwd", [x]) => {
                if (**x).type_ != Text {
                    return raise_message(&format!("{name} argument must be a string"));
                }
                if name == "getenv" {
                    crate::sys::dlisp_getenv(*x)
                } else {
                    match std::env::set_current_dir(format_lisp_value(*x)) {
                        Ok(()) => crate::dlisp_make_bool(true),
                        Err(e) => raise_message(&format!("set-cwd error: {e}")),
                    }
                }
            }
            ("setenv", [k, v]) => {
                if (**k).type_ != Text {
                    return raise_message("setenv first argument must be a string");
                }
                if (**v).type_ != Text {
                    return raise_message("setenv second argument must be a string");
                }
                let key = format_lisp_value(*k);
                if key.is_empty() || key.contains('=') {
                    return raise_message("invalid environment variable name");
                }
                crate::sys::dlisp_setenv(*k, *v)
            }
            ("setenv", _) => raise_message("setenv requires exactly 2 arguments (name value)"),
            ("sleep", [n]) => {
                if (**n).type_ != Int {
                    return raise_message("sleep argument must be an integer");
                }
                if (**n).payload.int_val < 0 {
                    return raise_message("sleep duration cannot be negative");
                }
                let result = crate::dlisp_sleep(*n);
                if result == dlisp_throw_sentinel() {
                    result
                } else {
                    dlisp_make_nil()
                }
            }
            ("exit", []) => crate::sys::dlisp_exit(dlisp_make_int(0)),
            ("exit", [n]) if (**n).type_ == Int => crate::sys::dlisp_exit(*n),
            ("exit", [_]) => raise_message("exit argument must be an integer"),
            ("exit", _) => raise_message("exit requires 0 or 1 arguments (code)"),
            _ => raise_message(&format!("{name} requires exactly 1 argument")),
        }
    }
}

// The custom adapter keeps the original argument list alive while the text
// operation and GC allocations borrow its strings.
pub(super) unsafe fn text_call(name: &str, args: &[Ptr]) -> Ptr {
    use crate::http_cancel::NativeLoop;
    use crate::text::Output;

    unsafe {
        let mut ticks = NativeLoop::default();
        let mut strings = Vec::with_capacity(args.len());
        for &arg in args {
            native_try!(ticks.step());
            strings.push(arg.as_ref().and_then(|v| {
                if v.type_ == Text {
                    std::ffi::CStr::from_ptr(v.payload.str_val).to_str().ok()
                } else {
                    None
                }
            }));
        }
        match native_try!(crate::text::call(name, &strings)) {
            Output::Missing => dlisp_make_nil(),
            Output::Bool(b) => crate::dlisp_make_bool(b),
            Output::Text(s) => gc_string(&s),
            Output::Parts(parts) if parts.is_empty() => crate::dlisp_make_empty_list(),
            Output::Parts(parts) => {
                let mut list = dlisp_make_nil();
                for part in parts.into_iter().rev() {
                    native_try!(ticks.step());
                    list = crate::dlisp_make_cons(gc_string(part), list);
                }
                list
            }
        }
    }
}
