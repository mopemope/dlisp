pub mod stream;
mod stream_ffi;
use crate::errors::{gc_string, raise_message};
use crate::http_cancel::{CANCELLED, NativeLoop};
use crate::lists::{collect_sequence, list_to_vec};
use crate::maps::{insert, map_entries};
use crate::value::{ClosureData, DlispValue, ValueType};
use crate::{
    dlisp_make_bool, dlisp_make_float, dlisp_make_int, dlisp_make_map, dlisp_make_nil,
    dlisp_make_vector, dlisp_vector_push,
};
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Number, Value};
use std::ffi::{CStr, c_void};
use std::fmt;
use std::ptr;
const MAX_NESTING: usize = 128;

pub fn check_nesting(depth: usize) -> Result<(), String> {
    if depth >= MAX_NESTING {
        return Err(format!("nesting exceeds {MAX_NESTING} levels"));
    }
    Ok(())
}

pub fn check_string(text: &str) -> Result<(), String> {
    if text.contains('\0') {
        return Err("strings and object keys must not contain NUL".into());
    }
    Ok(())
}

pub fn float_number(value: f64) -> Result<Number, String> {
    Number::from_f64(value).ok_or_else(|| "number must be finite".into())
}

fn parse_number(text: &str) -> Result<Number, String> {
    if text.contains(['.', 'e', 'E']) {
        float_number(text.parse::<f64>().map_err(|error| error.to_string())?)
    } else {
        text.parse::<i64>()
            .map(Number::from)
            .map_err(|_| "integer is outside the signed 64-bit range".into())
    }
}

pub fn parse(text: &str) -> Result<Value, String> {
    // Keep number tokens until their DLisp type and range are known. Parsing
    // into serde_json::Value directly can round oversized integers to floats.
    let raw: &RawValue = serde_json::from_str(text).map_err(|error| error.to_string())?;
    parse_value(raw, 0, &mut NativeLoop::default())
}

fn parse_value(raw: &RawValue, depth: usize, ticks: &mut NativeLoop) -> Result<Value, String> {
    ticks.step()?;
    let text = raw.get();
    match text.as_bytes()[0] {
        b'[' => {
            check_nesting(depth)?;
            let items: Vec<&RawValue> =
                serde_json::from_str(text).map_err(|error| error.to_string())?;
            items
                .into_iter()
                .map(|item| parse_value(item, depth + 1, ticks))
                .collect::<Result<_, _>>()
                .map(Value::Array)
        }
        b'{' => {
            check_nesting(depth)?;
            let ObjectEntries(entries) =
                serde_json::from_str(text).map_err(|error| error.to_string())?;
            entries
                .into_iter()
                .map(|(key, item)| {
                    check_string(&key)?;
                    Ok((key, parse_value(item, depth + 1, ticks)?))
                })
                .collect::<Result<_, _>>()
                .map(Value::Object)
        }
        b'"' => {
            let decoded: String = serde_json::from_str(text).map_err(|error| error.to_string())?;
            check_string(&decoded)?;
            Ok(Value::String(decoded))
        }
        b'n' => Ok(Value::Null),
        b't' => Ok(Value::Bool(true)),
        b'f' => Ok(Value::Bool(false)),
        _ => parse_number(text).map(Value::Number),
    }
}

// Keep repeated keys until their values have been validated. Collecting into
// the final map then gives the last occurrence precedence.
struct ObjectEntries<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for ObjectEntries<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor;

        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = ObjectEntries<'de>;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(ObjectEntries(entries))
            }
        }

        deserializer.deserialize_map(ObjectVisitor)
    }
}

pub fn stringify(value: &Value) -> Result<String, String> {
    serde_json::to_string(value).map_err(|error| error.to_string())
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_reduce_json_lines(
    function: *mut DlispValue,
    init: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { stream_ffi::run(stream::Operation::Reduce, function, init, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_map_json_lines(
    function: *mut DlispValue,
    input: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { stream_ffi::run(stream::Operation::Map, function, input, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_filter_json_lines(
    function: *mut DlispValue,
    input: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { stream_ffi::run(stream::Operation::Filter, function, input, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_generate_json_lines(
    function: *mut DlispValue,
    count: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { stream_ffi::run(stream::Operation::Generate, function, count, path) }
}

/// # Safety
/// `args` must be null or point to a valid argument list on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_json_parse(args: *mut DlispValue) -> *mut DlispValue {
    let args = unsafe { list_to_vec(args) }.unwrap_or_default();
    let [arg] = args[..] else {
        return raise_message("json-parse requires exactly 1 argument");
    };
    unsafe { parse_argument(ptr::null_mut(), arg) }
}

/// # Safety
/// `args` must be null or point to a valid argument list on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_json_stringify(args: *mut DlispValue) -> *mut DlispValue {
    let args = unsafe { list_to_vec(args) }.unwrap_or_default();
    let [arg] = args[..] else {
        return raise_message("json-stringify requires exactly 1 argument");
    };
    unsafe { stringify_argument(ptr::null_mut(), arg) }
}

unsafe extern "C" fn parse_argument(
    _env: *mut DlispValue,
    arg: *mut DlispValue,
) -> *mut DlispValue {
    let Some(arg) = (unsafe { arg.as_ref() }).filter(|arg| arg.type_ == ValueType::String) else {
        return raise_message("json-parse argument must be a string");
    };
    match unsafe { runtime_string(arg) }.and_then(|text| {
        if crate::http_cancel::current().is_none() {
            return parse(text);
        }
        let owned = text.to_owned();
        crate::native::run(move || parse(&owned))
    }) {
        Ok(value) => unsafe {
            into_runtime(value, &mut NativeLoop::default()).unwrap_or_else(|e| raise_message(&e))
        },
        Err(error) if error == CANCELLED => raise_message(CANCELLED),
        Err(error) => raise_message(&format!("json-parse: {error}")),
    }
}

unsafe extern "C" fn stringify_argument(
    _env: *mut DlispValue,
    arg: *mut DlispValue,
) -> *mut DlispValue {
    match unsafe { from_runtime(arg, 0, &mut NativeLoop::default()) }
        .and_then(|value| crate::native::run(move || stringify(&value)))
    {
        Ok(text) => gc_string(&text),
        Err(error) if error == CANCELLED => raise_message(CANCELLED),
        Err(error) => raise_message(&format!("json-stringify: {error}")),
    }
}

unsafe extern "C" fn apply_parse(_env: *mut DlispValue, args: *mut DlispValue) -> *mut DlispValue {
    unsafe { dlisp_json_parse(args) }
}

unsafe extern "C" fn apply_stringify(
    _env: *mut DlispValue,
    args: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { dlisp_json_stringify(args) }
}

#[derive(Clone, Copy)]
pub enum JsonFunction {
    Parse,
    Stringify,
}

impl JsonFunction {
    pub fn from_closure(closure: &ClosureData) -> Option<Self> {
        let code = closure.func_ptr;
        if code == parse_argument as *const c_void {
            Some(Self::Parse)
        } else if code == stringify_argument as *const c_void {
            Some(Self::Stringify)
        } else {
            None
        }
    }

    fn allocate(self) -> *mut DlispValue {
        let (unary_entry, list_entry) = match self {
            Self::Parse => (
                parse_argument as *const c_void,
                apply_parse as *const c_void,
            ),
            Self::Stringify => (
                stringify_argument as *const c_void,
                apply_stringify as *const c_void,
            ),
        };
        // Direct unary callers use the typed entry. The list entry validates
        // the argument count itself so aliases report the original error.
        unsafe {
            crate::dlisp_make_compiled_closure(
                ptr::null_mut(),
                unary_entry,
                0,
                ptr::null(),
                list_entry,
                0,
                true,
            )
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dlisp_json_parse_function() -> *mut DlispValue {
    JsonFunction::Parse.allocate()
}

#[unsafe(no_mangle)]
pub extern "C" fn dlisp_json_stringify_function() -> *mut DlispValue {
    JsonFunction::Stringify.allocate()
}

unsafe fn runtime_string(value: &DlispValue) -> Result<&str, String> {
    unsafe { CStr::from_ptr(value.payload.str_val) }
        .to_str()
        .map_err(|_| "string is not valid UTF-8".into())
}

unsafe fn into_runtime(value: Value, ticks: &mut NativeLoop) -> Result<*mut DlispValue, String> {
    ticks.step()?;
    unsafe {
        Ok(match value {
            Value::Null => dlisp_make_nil(),
            Value::Bool(value) => dlisp_make_bool(value),
            Value::Number(value) => match value.as_i64() {
                Some(value) => dlisp_make_int(value),
                None => dlisp_make_float(value.as_f64().expect("validated JSON float")),
            },
            Value::String(value) => gc_string(&value),
            Value::Array(items) => {
                let vector = dlisp_make_vector(items.len());
                for item in items {
                    dlisp_vector_push(vector, into_runtime(item, ticks)?);
                }
                vector
            }
            Value::Object(entries) => {
                let map = dlisp_make_map();
                for (key, item) in entries {
                    insert(
                        (*map).payload.map_val,
                        gc_string(&key),
                        into_runtime(item, ticks)?,
                    );
                }
                map
            }
        })
    }
}

unsafe fn from_runtime(
    value: *mut DlispValue,
    depth: usize,
    ticks: &mut NativeLoop,
) -> Result<Value, String> {
    ticks.step()?;
    unsafe {
        let Some(value_ref) = value.as_ref() else {
            return Ok(Value::Null);
        };
        match value_ref.type_ {
            ValueType::Nil => Ok(Value::Null),
            ValueType::Bool => Ok(Value::Bool(value_ref.payload.bool_val)),
            ValueType::Int => Ok(value_ref.payload.int_val.into()),
            ValueType::Float => float_number(value_ref.payload.float_val).map(Value::Number),
            ValueType::String => Ok(Value::String(runtime_string(value_ref)?.to_owned())),
            ValueType::Vector => {
                // This also terminates traversal of cyclic FFI collections.
                check_nesting(depth)?;
                collect_sequence(value)?
                    .unwrap_or_default()
                    .into_iter()
                    .map(|item| from_runtime(item, depth + 1, ticks))
                    .collect::<Result<_, _>>()
                    .map(Value::Array)
            }
            ValueType::Map => {
                check_nesting(depth)?;
                map_entries(value_ref.payload.map_val)
                    .map(|(key, item)| {
                        let Some(key) = key.as_ref().filter(|key| key.type_ == ValueType::String)
                        else {
                            return Err("map keys must be strings".into());
                        };
                        Ok((
                            runtime_string(key)?.to_owned(),
                            from_runtime(item, depth + 1, ticks)?,
                        ))
                    })
                    .collect::<Result<_, _>>()
                    .map(Value::Object)
            }
            _ => Err("unsupported value type".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dlisp_gc_init, dlisp_make_cons, dlisp_take_thrown, dlisp_throw_sentinel};

    #[test]
    fn stringify_stops_at_a_cycle_and_accepts_shared_values() {
        dlisp_gc_init();
        unsafe {
            let shared = dlisp_make_vector(0);
            let vector = dlisp_make_vector(2);
            dlisp_vector_push(vector, shared);
            dlisp_vector_push(vector, shared);
            let args = dlisp_make_cons(vector, dlisp_make_nil());
            let result = dlisp_json_stringify(args);
            assert_eq!(runtime_string(&*result).unwrap(), "[[],[]]");

            dlisp_vector_push(shared, vector);
            assert_eq!(dlisp_json_stringify(args), dlisp_throw_sentinel());
            let error = dlisp_take_thrown();
            assert_eq!(
                runtime_string(&*error).unwrap(),
                "json-stringify: nesting exceeds 128 levels"
            );
        }
    }
}
