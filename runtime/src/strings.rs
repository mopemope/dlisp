use std::ffi::CStr;

use crate::constructors::dlisp_make_int;
use crate::errors::{gc_string, raise_message};
use crate::value::{DlispValue, ValueType};

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_str(val: *mut DlispValue) -> *mut DlispValue {
    gc_string(&unsafe { crate::print::format_lisp_value(val) })
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_length(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if val.is_null() || (*val).type_ != ValueType::String {
            return raise_message("string-length requires a string argument");
        }
        let c_str = CStr::from_ptr((*val).payload.str_val);
        let s = c_str.to_string_lossy();
        let len = s.chars().count() as i64;
        dlisp_make_int(len)
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_substring(
    s_val: *mut DlispValue,
    start_val: *mut DlispValue,
    end_val: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        if s_val.is_null() || (*s_val).type_ != ValueType::String {
            return raise_message("substring first argument must be a string");
        }
        if start_val.is_null() || (*start_val).type_ != ValueType::Int {
            return raise_message("substring start must be an integer");
        }
        let Ok(start) = usize::try_from((*start_val).payload.int_val) else {
            return raise_message("substring start must be non-negative");
        };
        if end_val.is_null() || (*end_val).type_ != ValueType::Int {
            return raise_message("substring end must be an integer");
        }
        let Ok(end) = usize::try_from((*end_val).payload.int_val) else {
            return raise_message("substring end must be non-negative");
        };
        let s = CStr::from_ptr((*s_val).payload.str_val).to_string_lossy();
        let chars: Vec<char> = s.chars().collect();
        if start > end || end > chars.len() {
            return raise_message(&format!(
                "substring index out of bounds: start={start}, end={end}, length={}",
                chars.len()
            ));
        }

        let sub: String = chars[start..end].iter().collect();
        gc_string(&sub)
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_append(
    a: *mut DlispValue,
    b: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        if a.is_null()
            || b.is_null()
            || (*a).type_ != ValueType::String
            || (*b).type_ != ValueType::String
        {
            return raise_message("string-append requires string arguments");
        }
        let s1 = CStr::from_ptr((*a).payload.str_val).to_string_lossy();
        let s2 = CStr::from_ptr((*b).payload.str_val).to_string_lossy();
        let combined = format!("{}{}", s1, s2);
        gc_string(&combined)
    }
}

// --- Compiled string helpers (used by JIT/AOT codegen) ---

use crate::constructors::{dlisp_make_bool, dlisp_make_float, dlisp_make_nil};

unsafe fn string_arg(val: *mut DlispValue) -> Option<String> {
    unsafe {
        if val.is_null() || (*val).type_ != ValueType::String {
            return None;
        }
        Some(
            CStr::from_ptr((*val).payload.str_val)
                .to_string_lossy()
                .into_owned(),
        )
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_split(
    s_val: *mut DlispValue,
    sep_val: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let Some(s) = string_arg(s_val) else {
            return raise_message("string-split first arg must be a string");
        };
        let Some(sep) = string_arg(sep_val) else {
            return raise_message("string-split second arg must be a string");
        };
        // A Rust Vec cannot root GC values. Keep only borrowed slices there
        // and link each new string into the traced list before allocating more.
        // Split left-to-right to preserve overlapping delimiter semantics.
        let mut ticks = crate::http_cancel::NativeLoop::default();
        let mut parts = Vec::new();
        for part in s.split(&sep) {
            crate::http_cancel::native_try!(ticks.step());
            parts.push(part);
        }
        let mut list = crate::dlisp_make_nil();
        for part in parts.into_iter().rev() {
            crate::http_cancel::native_try!(ticks.step());
            list = crate::dlisp_make_cons(gc_string(part), list);
        }
        list
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_replace(
    s_val: *mut DlispValue,
    from_val: *mut DlispValue,
    to_val: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let Some(s) = string_arg(s_val) else {
            return raise_message("string-replace first arg must be a string");
        };
        let Some(from) = string_arg(from_val) else {
            return raise_message("string-replace second arg must be a string");
        };
        let Some(to) = string_arg(to_val) else {
            return raise_message("string-replace third arg must be a string");
        };
        gc_string(&crate::http_cancel::native_try!(replace(&s, &from, &to)))
    }
}

pub fn replace(text: &str, from: &str, to: &str) -> Result<String, String> {
    if crate::http_cancel::current().is_none() {
        return Ok(text.replace(from, to));
    }
    let mut ticks = crate::http_cancel::NativeLoop::default();
    let mut result = String::new();
    let mut start = 0;
    for (offset, matched) in text.match_indices(from) {
        ticks.step()?;
        result.push_str(&text[start..offset]);
        result.push_str(to);
        start = offset + matched.len();
    }
    result.push_str(&text[start..]);
    Ok(result)
}

unsafe fn case_string(val: *mut DlispValue, op: &str, upper: bool) -> *mut DlispValue {
    unsafe {
        let Some(s) = string_arg(val) else {
            return raise_message(&format!("{op} requires a string argument"));
        };
        gc_string(&if upper {
            s.to_uppercase()
        } else {
            s.to_lowercase()
        })
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_upper(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { case_string(val, "string-upper", true) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_lower(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { case_string(val, "string-lower", false) }
}

unsafe fn trim_impl(val: *mut DlispValue, op: &str, side: u8) -> *mut DlispValue {
    unsafe {
        let Some(s) = string_arg(val) else {
            return raise_message(&format!("{op} requires a string argument"));
        };
        let trimmed = match side {
            0 => s.trim().to_string(),
            1 => s.trim_start().to_string(),
            _ => s.trim_end().to_string(),
        };
        gc_string(&trimmed)
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_trim(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { trim_impl(val, "string-trim", 0) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_trim_left(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { trim_impl(val, "string-trim-left", 1) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_trim_right(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { trim_impl(val, "string-trim-right", 2) }
}

unsafe fn binary_string_pred(
    a: *mut DlispValue,
    b: *mut DlispValue,
    op: &str,
    f: impl Fn(&str, &str) -> bool,
) -> *mut DlispValue {
    unsafe {
        let Some(s1) = string_arg(a) else {
            return raise_message(&format!("{op} first arg must be a string"));
        };
        let Some(s2) = string_arg(b) else {
            return raise_message(&format!("{op} second arg must be a string"));
        };
        dlisp_make_bool(f(&s1, &s2))
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_starts_with(
    a: *mut DlispValue,
    b: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { binary_string_pred(a, b, "string-starts-with?", |s, p| s.starts_with(p)) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_ends_with(
    a: *mut DlispValue,
    b: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { binary_string_pred(a, b, "string-ends-with?", |s, p| s.ends_with(p)) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_contains(
    a: *mut DlispValue,
    b: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { binary_string_pred(a, b, "string-contains?", |s, p| s.contains(p)) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_index_of(
    a: *mut DlispValue,
    b: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let Some(s) = string_arg(a) else {
            return raise_message("string-index-of first arg must be a string");
        };
        let Some(sub) = string_arg(b) else {
            return raise_message("string-index-of second arg must be a string");
        };
        match s.find(&sub) {
            Some(idx) => dlisp_make_int(idx as i64),
            None => dlisp_make_nil(),
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_to_number(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let Some(s) = string_arg(val) else {
            return raise_message("string->number requires a string argument");
        };
        if let Ok(i) = s.parse::<i64>() {
            dlisp_make_int(i)
        } else if let Ok(f) = s.parse::<f64>() {
            dlisp_make_float(f)
        } else {
            dlisp_make_nil()
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_number_to_string(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if val.is_null() {
            return raise_message("number->string requires a number argument");
        }
        match (*val).type_ {
            ValueType::Int => gc_string(&(*val).payload.int_val.to_string()),
            ValueType::Float => gc_string(&(*val).payload.float_val.to_string()),
            _ => raise_message("number->string requires a number argument"),
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_char_at(
    s_val: *mut DlispValue,
    idx_val: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let Some(s) = string_arg(s_val) else {
            return raise_message("char-at first arg must be a string");
        };
        if idx_val.is_null() || (*idx_val).type_ != ValueType::Int {
            return raise_message("char-at second arg must be an integer");
        }
        let i = (*idx_val).payload.int_val;
        if i < 0 {
            return raise_message("char-at index must be non-negative");
        }
        let chars: Vec<char> = s.chars().collect();
        let idx = i as usize;
        if idx < chars.len() {
            gc_string(&chars[idx].to_string())
        } else {
            dlisp_make_nil()
        }
    }
}
