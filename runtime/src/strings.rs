use std::ffi::CStr;

use crate::constructors::dlisp_make_int;
use crate::errors::{gc_string, raise_message};
use crate::value::{DlispValue, ValueType};

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_str(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if val.is_null() {
            return gc_string("");
        }

        let s = match (*val).type_ {
            ValueType::Int => (*val).payload.int_val.to_string(),
            ValueType::Float => (*val).payload.float_val.to_string(),
            ValueType::Bool => (*val).payload.bool_val.to_string(),
            ValueType::Nil => "nil".to_string(),
            ValueType::String => {
                let c_str = CStr::from_ptr((*val).payload.str_val);
                c_str.to_string_lossy().to_string()
            }
            ValueType::Symbol => {
                let c_str = CStr::from_ptr((*val).payload.str_val);
                c_str.to_string_lossy().to_string()
            }
            ValueType::Keyword => {
                let c_str = CStr::from_ptr((*val).payload.str_val);
                format!(":{}", c_str.to_string_lossy())
            }
            ValueType::List => {
                // Simplified representation for now
                "list".to_string()
            }
            ValueType::Vector => "vector".to_string(),
            ValueType::Map => "map".to_string(),
            _ => "unknown".to_string(),
        };
        gc_string(&s)
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_length(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if (*val).type_ != ValueType::String {
            eprintln!("Type Error: string-length requires string");
            std::process::abort();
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

unsafe fn require_string(val: *mut DlispValue, op: &str, arg_desc: &str) -> String {
    unsafe {
        if val.is_null() || (*val).type_ != ValueType::String {
            eprintln!("Type Error: {} {} must be a string", op, arg_desc);
            std::process::abort();
        }
        CStr::from_ptr((*val).payload.str_val)
            .to_string_lossy()
            .into_owned()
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
        let s = require_string(s_val, "string-split", "first arg");
        let sep = require_string(sep_val, "string-split", "second arg");
        // A Rust Vec cannot root GC values. Keep only borrowed slices there
        // and link each new string into the traced list before allocating more.
        // Split left-to-right to preserve overlapping delimiter semantics.
        let parts: Vec<_> = s.split(&sep).collect();
        let mut list = crate::dlisp_make_nil();
        for part in parts.into_iter().rev() {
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
        let s = require_string(s_val, "string-replace", "first arg");
        let from = require_string(from_val, "string-replace", "second arg");
        let to = require_string(to_val, "string-replace", "third arg");
        gc_string(&s.replace(&from, &to))
    }
}

unsafe fn case_string(val: *mut DlispValue, op: &str, upper: bool) -> *mut DlispValue {
    unsafe {
        let s = if val.is_null() || (*val).type_ != ValueType::String {
            eprintln!("Type Error: {} requires a string argument", op);
            std::process::abort();
        } else {
            CStr::from_ptr((*val).payload.str_val)
                .to_string_lossy()
                .into_owned()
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
        if val.is_null() || (*val).type_ != ValueType::String {
            eprintln!("Type Error: {} requires a string argument", op);
            std::process::abort();
        }
        let s = CStr::from_ptr((*val).payload.str_val)
            .to_string_lossy()
            .into_owned();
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
        let s1 = require_string(a, op, "first arg");
        let s2 = require_string(b, op, "second arg");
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
        let s = require_string(a, "string-index-of", "first arg");
        let sub = require_string(b, "string-index-of", "second arg");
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
        if val.is_null() || (*val).type_ != ValueType::String {
            eprintln!("Type Error: string->number requires a string argument");
            std::process::abort();
        }
        let s = CStr::from_ptr((*val).payload.str_val)
            .to_string_lossy()
            .into_owned();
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
            eprintln!("Type Error: number->string requires a number argument");
            std::process::abort();
        }
        match (*val).type_ {
            ValueType::Int => gc_string(&(*val).payload.int_val.to_string()),
            ValueType::Float => gc_string(&(*val).payload.float_val.to_string()),
            _ => {
                eprintln!("Type Error: number->string requires a number argument");
                std::process::abort();
            }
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
        let s = require_string(s_val, "char-at", "first arg");
        if idx_val.is_null() || (*idx_val).type_ != ValueType::Int {
            eprintln!("Type Error: char-at second arg must be an integer");
            std::process::abort();
        }
        let i = (*idx_val).payload.int_val;
        if i < 0 {
            eprintln!("Type Error: char-at index must be non-negative");
            std::process::abort();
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
