use crate::constructors::{dlisp_make_float, dlisp_make_int};
use crate::errors::raise_message;
use crate::value::{DlispValue, ValueType};

#[derive(Clone, Copy)]
enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

unsafe fn arithmetic(a: *mut DlispValue, b: *mut DlispValue, op: Op) -> *mut DlispValue {
    unsafe {
        if a.is_null() || b.is_null() {
            return raise_message("Arguments must be numbers");
        }
        if (*a).type_ == ValueType::Int && (*b).type_ == ValueType::Int {
            let a = (*a).payload.int_val;
            // Both compiled + and first-class + fold from 0. Keep the first
            // integer, but still add positive zero to floating-point operands.
            if matches!(op, Op::Add) && a == 0 {
                return b;
            }
            let b = (*b).payload.int_val;
            if matches!(op, Op::Div | Op::Mod) && b == 0 {
                return raise_message("Division by zero");
            }
            let result = match op {
                Op::Add => a.checked_add(b),
                Op::Sub => a.checked_sub(b),
                Op::Mul => a.checked_mul(b),
                Op::Div => a.checked_div(b),
                Op::Mod => a.checked_rem(b),
            };
            return match result {
                Some(value) => dlisp_make_int(value),
                None => raise_message("Integer overflow"),
            };
        }
        let number = |value: *mut DlispValue| match (*value).type_ {
            ValueType::Int => Some((*value).payload.int_val as f64),
            ValueType::Float => Some((*value).payload.float_val),
            _ => None,
        };
        let (Some(a), Some(b)) = (number(a), number(b)) else {
            return raise_message("Arguments must be numbers");
        };
        if matches!(op, Op::Div | Op::Mod) && b == 0.0 {
            return raise_message("Division by zero");
        }
        dlisp_make_float(match op {
            Op::Add => a + b,
            Op::Sub => a - b,
            Op::Mul => a * b,
            Op::Div => a / b,
            Op::Mod => a % b,
        })
    }
}

/// # Safety
/// `value` must be null or a valid value pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_require_number(value: *mut DlispValue) -> *mut DlispValue {
    if !value.is_null() && matches!(unsafe { (*value).type_ }, ValueType::Int | ValueType::Float) {
        value
    } else {
        raise_message("Arguments must be numbers")
    }
}

/// Validate the count once before compiled dotimes enters its comparison loop.
///
/// # Safety
/// `value` must be null or a valid value pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_require_dotimes_count(value: *mut DlispValue) -> *mut DlispValue {
    if value.is_null() || unsafe { (*value).type_ } != ValueType::Int {
        return raise_message("dotimes count must be an integer");
    }
    if unsafe { (*value).payload.int_val } < 0 {
        return raise_message("dotimes count must be non-negative");
    }
    value
}

/// # Safety
/// Both arguments must be null or valid value pointers. The result may
/// share the immutable second operand, which must outlive its use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_add(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe { arithmetic(a, b, Op::Add) }
}

/// # Safety
/// Both arguments must be null or valid value pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_sub(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe { arithmetic(a, b, Op::Sub) }
}

/// # Safety
/// Both arguments must be null or valid value pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_mul(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe { arithmetic(a, b, Op::Mul) }
}

/// # Safety
/// Both arguments must be null or valid value pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_div(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe { arithmetic(a, b, Op::Div) }
}

/// # Safety
/// Both arguments must be null or valid value pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_mod(a: *mut DlispValue, b: *mut DlispValue) -> *mut DlispValue {
    unsafe { arithmetic(a, b, Op::Mod) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dlisp_make_bool;

    #[test]
    fn common_scalars_and_leading_integer_zero_do_not_need_new_boxes() {
        crate::task::with_gc_registered(|| unsafe {
            for n in [-1, 0, 1] {
                let p = dlisp_make_int(n);
                assert_eq!(p, dlisp_make_int(n));
                assert_eq!((*p).payload.int_val, n);
            }
            for b in [false, true] {
                let p = dlisp_make_bool(b);
                assert_eq!(p, dlisp_make_bool(b));
                assert_eq!((*p).payload.bool_val, b);
            }
            let zero = dlisp_make_int(0);
            let large = dlisp_make_int(i64::MAX);
            assert_eq!(dlisp_add(zero, large), large);
            let float = dlisp_add(zero, dlisp_make_float(-0.0));
            assert_eq!((*float).type_, ValueType::Float);
            assert_eq!((*float).payload.float_val.to_bits(), 0.0f64.to_bits());
        })
    }
}
