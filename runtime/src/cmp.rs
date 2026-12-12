use std::collections::HashSet;
use std::ffi::CStr;

use crate::constructors::dlisp_make_bool;
use crate::lists::list_cell;
use crate::maps::{map_entries, map_lookup};
use crate::value::{DlispValue, ValueType};

/// Strict comparison uses the interpreter's map-key rules recursively.
pub(crate) unsafe fn values_eq(a: *mut DlispValue, b: *mut DlispValue, strict: bool) -> bool {
    unsafe { compare_values(a, b, strict, &mut HashSet::new()) }
}

unsafe fn compare_values(
    a: *mut DlispValue,
    b: *mut DlispValue,
    strict: bool,
    compared: &mut HashSet<(*mut DlispValue, *mut DlispValue)>,
) -> bool {
    unsafe {
        if (strict && a == b) || a.is_null() || b.is_null() {
            return a == b;
        }
        let types = ((*a).type_, (*b).type_);
        // Strict comparisons short-circuit on the first unequal child.
        // A repeated pair in the same walk has already been matched.
        if strict
            && types.0 == types.1
            && matches!(
                types.0,
                ValueType::List | ValueType::Vector | ValueType::Map | ValueType::Error
            )
            && !compared.insert((a, b))
        {
            return true;
        }
        match types {
            (ValueType::Int, ValueType::Int) => (*a).payload.int_val == (*b).payload.int_val,
            (ValueType::Float, ValueType::Float) => {
                let x = (*a).payload.float_val;
                let y = (*b).payload.float_val;
                if strict {
                    x.to_bits() == y.to_bits()
                } else {
                    (x - y).abs() < f64::EPSILON
                }
            }
            (ValueType::Int, ValueType::Float) if !strict => {
                ((*a).payload.int_val as f64 - (*b).payload.float_val).abs() < f64::EPSILON
            }
            (ValueType::Float, ValueType::Int) if !strict => compare_values(b, a, false, compared),
            (ValueType::Bool, ValueType::Bool) => (*a).payload.bool_val == (*b).payload.bool_val,
            (ValueType::Nil, ValueType::Nil) => true,
            (ValueType::Symbol, ValueType::Symbol)
            | (ValueType::Keyword, ValueType::Keyword)
            | (ValueType::String, ValueType::String) => {
                CStr::from_ptr((*a).payload.str_val) == CStr::from_ptr((*b).payload.str_val)
            }
            (ValueType::List, ValueType::List) => {
                let (mut left, mut right) = (a, b);
                loop {
                    match (list_cell(left), list_cell(right)) {
                        (Some((x, xs)), Some((y, ys)))
                            if compare_values(x, y, strict, compared) =>
                        {
                            left = xs;
                            right = ys;
                        }
                        (None, None) => return true,
                        _ => return false,
                    }
                }
            }
            (ValueType::Vector, ValueType::Vector) => {
                let (Some(x), Some(y)) = (
                    (*a).payload.vector_val.as_ref(),
                    (*b).payload.vector_val.as_ref(),
                ) else {
                    return (*a).payload.vector_val == (*b).payload.vector_val;
                };
                x.len == y.len
                    && (0..x.len)
                        .all(|i| compare_values(*x.data.add(i), *y.data.add(i), strict, compared))
            }
            (ValueType::Map, ValueType::Map) => {
                let x = (*a).payload.map_val;
                let y = (*b).payload.map_val;
                if x.is_null() || y.is_null() {
                    return x == y;
                }
                (*x).len == (*y).len
                    && map_entries(x).all(|(key, value)| {
                        map_lookup(y, key)
                            .is_some_and(|other| compare_values(value, other, strict, compared))
                    })
            }
            (ValueType::Channel, ValueType::Channel) | (ValueType::Atom, ValueType::Atom) => {
                (*a).opaque_ptr() == (*b).opaque_ptr()
            }
            (ValueType::Error, ValueType::Error) if strict => compare_values(
                (*a).opaque_ptr().cast(),
                (*b).opaque_ptr().cast(),
                true,
                compared,
            ),
            (ValueType::Closure, ValueType::Closure) if strict => {
                (*(*a).payload.closure_val).key() == (*(*b).payload.closure_val).key()
            }
            (ValueType::NativePtr, ValueType::NativePtr) if strict => a == b,
            _ => false,
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `a` and `b` point to valid `DlispValue` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_gt(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let result = match ((*a).type_, (*b).type_) {
            (ValueType::Int, ValueType::Int) => (*a).payload.int_val > (*b).payload.int_val,
            (ValueType::Float, ValueType::Float) => (*a).payload.float_val > (*b).payload.float_val,
            (ValueType::Int, ValueType::Float) => {
                ((*a).payload.int_val as f64) > (*b).payload.float_val
            }
            (ValueType::Float, ValueType::Int) => {
                (*a).payload.float_val > ((*b).payload.int_val as f64)
            }
            _ => {
                eprintln!("Type Error: > requires numbers");
                std::process::abort();
            }
        };

        if result {
            dlisp_make_bool(true)
        } else {
            dlisp_make_bool(false)
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `a` and `b` point to valid `DlispValue` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_lt(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let result = match ((*a).type_, (*b).type_) {
            (ValueType::Int, ValueType::Int) => (*a).payload.int_val < (*b).payload.int_val,
            (ValueType::Float, ValueType::Float) => (*a).payload.float_val < (*b).payload.float_val,
            (ValueType::Int, ValueType::Float) => {
                ((*a).payload.int_val as f64) < (*b).payload.float_val
            }
            (ValueType::Float, ValueType::Int) => {
                (*a).payload.float_val < ((*b).payload.int_val as f64)
            }
            _ => {
                eprintln!("Type Error: < requires numbers");
                std::process::abort();
            }
        };

        if result {
            dlisp_make_bool(true)
        } else {
            dlisp_make_bool(false)
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `a` and `b` point to valid `DlispValue` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_eq(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    dlisp_make_bool(unsafe { values_eq(a, b, false) })
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `a` and `b` point to valid `DlispValue` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_gte(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let result = match ((*a).type_, (*b).type_) {
            (ValueType::Int, ValueType::Int) => (*a).payload.int_val >= (*b).payload.int_val,
            (ValueType::Float, ValueType::Float) => {
                (*a).payload.float_val >= (*b).payload.float_val
            }
            (ValueType::Int, ValueType::Float) => {
                ((*a).payload.int_val as f64) >= (*b).payload.float_val
            }
            (ValueType::Float, ValueType::Int) => {
                (*a).payload.float_val >= ((*b).payload.int_val as f64)
            }
            _ => {
                eprintln!("Type Error: >= requires numbers");
                std::process::abort();
            }
        };

        if result {
            dlisp_make_bool(true)
        } else {
            dlisp_make_bool(false)
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `a` and `b` point to valid `DlispValue` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_lte(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let result = match ((*a).type_, (*b).type_) {
            (ValueType::Int, ValueType::Int) => (*a).payload.int_val <= (*b).payload.int_val,
            (ValueType::Float, ValueType::Float) => {
                (*a).payload.float_val <= (*b).payload.float_val
            }
            (ValueType::Int, ValueType::Float) => {
                ((*a).payload.int_val as f64) <= (*b).payload.float_val
            }
            (ValueType::Float, ValueType::Int) => {
                (*a).payload.float_val <= ((*b).payload.int_val as f64)
            }
            _ => {
                eprintln!("Type Error: <= requires numbers");
                std::process::abort();
            }
        };

        if result {
            dlisp_make_bool(true)
        } else {
            dlisp_make_bool(false)
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `a` and `b` point to valid `DlispValue` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_neq(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let eq = dlisp_eq(a, b);
        let is_eq = dlisp_is_truthy(eq) != 0;
        dlisp_make_bool(!is_eq)
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `val` points to a valid `DlispValue` struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_is_truthy(val: *mut DlispValue) -> i32 {
    // Safety: val is checked for null. Dereferencing raw pointer.
    if val.is_null() {
        return 0;
    }
    unsafe {
        if (*val).type_ == ValueType::Nil {
            return 0;
        }
        if (*val).type_ == ValueType::Bool {
            return if (*val).payload.bool_val { 1 } else { 0 };
        }
        if (*val).type_ == ValueType::Int {
            // Historical/Compatibility: 0 is falsey?
            // Strict Lisp: only nil is false (and maybe false).
            // Let's keep 0 as falsey for now if we relied on it, but ideally we move to Bool/Nil.
            // For backwards compat with Phase 2 implementation where 0 was false.
            if (*val).payload.int_val == 0 {
                return 0;
            }
        }
        1
    }
}
