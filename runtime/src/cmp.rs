use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::CStr;

use crate::constructors::dlisp_make_bool;
use crate::errors::raise_message;
use crate::lists::list_cell;
use crate::maps::{map_entries, map_lookup};
use crate::value::{DlispValue, ValueType};

/// Ordinary numeric comparisons across both evaluators. Map keys keep their
/// separate, type-sensitive equality.
#[derive(Clone, Copy, Debug)]
pub enum Number {
    Integer(i64),
    Float(f64),
}

impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        self.partial_cmp(other) == Some(Ordering::Equal)
    }
}

impl PartialOrd for Number {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        match (*self, *other) {
            (Self::Integer(a), Self::Integer(b)) => Some(a.cmp(&b)),
            (Self::Float(a), Self::Float(b)) => a.partial_cmp(&b),
            (Self::Integer(i), Self::Float(f)) => compare_integer_float(i, f),
            (Self::Float(f), Self::Integer(i)) => {
                compare_integer_float(i, f).map(Ordering::reverse)
            }
        }
    }
}

pub(crate) fn compare_integer_float(i: i64, f: f64) -> Option<Ordering> {
    if f.is_nan() {
        return None;
    }
    // Truncate toward zero in a wider type. Even if the cast saturates
    // (including infinities), its endpoints are outside the i64 range.
    match i128::from(i).cmp(&(f as i128)) {
        Ordering::Equal => 0.0_f64.partial_cmp(&f.fract()),
        order => Some(order),
    }
}

/// A singleton passes through unchanged. Once a comparison is needed,
/// reject unordered pairs instead of silently keeping the first operand.
pub fn prefer_candidate(name: &str, candidate: Number, current: Number) -> Result<bool, String> {
    match candidate.partial_cmp(&current) {
        Some(Ordering::Greater) => Ok(name == "max"),
        Some(Ordering::Less) => Ok(name == "min"),
        Some(Ordering::Equal) => Ok(false),
        None => Err(format!("{name} cannot order NaN")),
    }
}

pub(crate) unsafe fn numbers(a: *mut DlispValue, b: *mut DlispValue) -> Option<(Number, Number)> {
    let number = |value: *mut DlispValue| unsafe {
        let value = value.as_ref()?;
        match value.type_ {
            ValueType::Int => Some(Number::Integer(value.payload.int_val)),
            ValueType::Float => Some(Number::Float(value.payload.float_val)),
            _ => None,
        }
    };
    Some((number(a)?, number(b)?))
}

unsafe fn compare_numbers(
    a: *mut DlispValue,
    b: *mut DlispValue,
    test: fn(Number, Number) -> bool,
) -> *mut DlispValue {
    match unsafe { numbers(a, b) } {
        Some((a, b)) => dlisp_make_bool(test(a, b)),
        None => raise_message("Arguments must be numbers"),
    }
}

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
                ValueType::List
                    | ValueType::Vector
                    | ValueType::Map
                    | ValueType::Set
                    | ValueType::Error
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
                    x == y
                }
            }
            (ValueType::Int, ValueType::Float) if !strict => {
                Number::Integer((*a).payload.int_val) == Number::Float((*b).payload.float_val)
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
                        .all(|i| compare_values(x.data.get(i), y.data.get(i), strict, compared))
            }
            (ValueType::Map, ValueType::Map) | (ValueType::Set, ValueType::Set) => {
                let x = (*a).payload.map_val;
                let y = (*b).payload.map_val;
                if x.is_null() || y.is_null() {
                    return x == y;
                }
                (*x).len == (*y).len
                    && map_entries(x).all(|(key, value)| {
                        map_lookup(y, key).is_some_and(|other| {
                            types.0 == ValueType::Set
                                || compare_values(value, other, strict, compared)
                        })
                    })
            }
            (ValueType::Channel, ValueType::Channel)
            | (ValueType::Task, ValueType::Task)
            | (ValueType::Ref, ValueType::Ref)
            | (ValueType::Atom, ValueType::Atom) => (*a).opaque_ptr() == (*b).opaque_ptr(),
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
    unsafe { compare_numbers(a, b, |x, y| x > y) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `a` and `b` point to valid `DlispValue` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_lt(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe { compare_numbers(a, b, |x, y| x < y) }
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
    unsafe { compare_numbers(a, b, |x, y| x >= y) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `a` and `b` point to valid `DlispValue` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_lte(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe { compare_numbers(a, b, |x, y| x <= y) }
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

#[cfg(test)]
mod tests {
    use super::Number::{Float, Integer};

    #[test]
    fn mixed_order_is_symmetric_at_numeric_boundaries() {
        let ordered = [
            Float(f64::NEG_INFINITY),
            Integer(i64::MIN),
            Integer(i64::MIN + 1),
            Float(-0.5),
            Float(-f64::from_bits(1)),
            Integer(0),
            Float(f64::from_bits(1)),
            Float(0.5),
            Float(9_007_199_254_740_992.0),
            Integer(9_007_199_254_740_993),
            Integer(i64::MAX),
            Float(9_223_372_036_854_775_808.0),
            Float(f64::INFINITY),
        ];
        for (i, a) in ordered.iter().enumerate() {
            for (j, b) in ordered.iter().enumerate() {
                assert_eq!(a.partial_cmp(b), Some(i.cmp(&j)), "{a:?} vs {b:?}");
                assert_eq!(a == b, i == j, "{a:?} vs {b:?}");
            }
            assert_eq!(a.partial_cmp(&Float(f64::NAN)), None);
            assert_eq!(Float(f64::NAN).partial_cmp(a), None);
        }
    }
}
