//! Shared time base and byte conversions for service code.
use crate::errors::{gc_string, raise_message};
use crate::value::{DlispValue, ValueType};
use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
type Ptr = *mut DlispValue;

fn monotonic_ms() -> i64 {
    static BASE: LazyLock<Instant> = LazyLock::new(Instant::now);
    BASE.elapsed().as_millis() as i64
}

pub fn clock(name: &str, arg: Option<i64>) -> Result<i64, &'static str> {
    match (name, arg) {
        ("unix-ms", None) => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .map_err(|_| "time before Unix epoch"),
        ("monotonic-ms", None) => Ok(monotonic_ms()),
        ("deadline-ms", Some(ms)) if ms >= 0 => {
            monotonic_ms().checked_add(ms).ok_or("deadline overflow")
        }
        ("remaining-ms", Some(t)) => Ok(t.saturating_sub(monotonic_ms()).max(0)),
        ("gc-root-count", None) => Ok(crate::gc::root_count() as i64),
        _ => Err("invalid clock arguments"),
    }
}
pub fn decode(bytes: Vec<u8>) -> Result<String, &'static str> {
    if bytes.contains(&0) {
        return Err("utf8-decode: NUL is not supported");
    }
    String::from_utf8(bytes).map_err(|_| "utf8-decode: invalid UTF-8")
}

pub(crate) unsafe fn dispatch(name: &str, args: &[Ptr]) -> Ptr {
    unsafe {
        match (name, args) {
            ("utf8-encode", [v]) if (**v).type_ == ValueType::String => {
                let bytes = std::ffi::CStr::from_ptr((**v).payload.str_val).to_bytes();
                let out = crate::dlisp_make_vector(bytes.len());
                let mut ticks = crate::http_cancel::NativeLoop::default();
                for b in bytes {
                    if let Err(e) = ticks.step() {
                        return raise_message(&e);
                    }
                    crate::dlisp_vector_push(out, crate::dlisp_make_int(*b as i64));
                }
                out
            }
            ("utf8-encode", _) => raise_message("utf8-encode requires a string"),
            ("utf8-decode", [v]) if (**v).type_ == ValueType::Vector => {
                let vec = &*(**v).payload.vector_val;
                let mut bytes = Vec::with_capacity(vec.len);
                let mut ticks = crate::http_cancel::NativeLoop::default();
                for i in 0..vec.len {
                    if let Err(e) = ticks.step() {
                        return raise_message(&e);
                    }
                    let x = &*vec.data.get(i);
                    if x.type_ != ValueType::Int || !(0..=255).contains(&x.payload.int_val) {
                        return raise_message("utf8-decode requires a byte vector");
                    }
                    bytes.push(x.payload.int_val as u8);
                }
                match decode(bytes) {
                    Ok(s) => gc_string(&s),
                    Err(e) => raise_message(e),
                }
            }
            ("utf8-decode", _) => raise_message("utf8-decode requires a byte vector"),
            _ => {
                let arg = match args {
                    [] => None,
                    [v] if (**v).type_ == ValueType::Int => Some((**v).payload.int_val),
                    _ => return raise_message("invalid clock arguments"),
                };
                match clock(name, arg) {
                    Ok(n) => crate::dlisp_make_int(n),
                    Err(e) => raise_message(e),
                }
            }
        }
    }
}
