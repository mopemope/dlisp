use std::ffi::{c_char, c_void};
use std::sync::OnceLock;

use crate::gc::{dlisp_gc_malloc, shared_scalar};
use crate::value::{ClosureData, DlispValue, ListData, ValueType};

/// Integers are immutable. Loop constants may share their storage.
#[unsafe(no_mangle)]
pub extern "C" fn dlisp_make_int(val: i64) -> *mut DlispValue {
    static SMALL: [OnceLock<usize>; 3] = [const { OnceLock::new() }; 3];
    if (-1..=1).contains(&val) {
        return shared_scalar(&SMALL[(val + 1) as usize], DlispValue::new_int(val));
    }
    unsafe {
        let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        *ptr = DlispValue::new_int(val);
        ptr
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `s` points to a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_make_string(s: *mut c_char) -> *mut DlispValue {
    unsafe {
        let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        *ptr = DlispValue::new_string(s);
        ptr
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `s` points to a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_make_keyword(s: *mut c_char) -> *mut DlispValue {
    unsafe {
        let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        *ptr = DlispValue::new_keyword(s);
        ptr
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `s` points to a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_make_symbol(s: *mut c_char) -> *mut DlispValue {
    unsafe {
        let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        *ptr = DlispValue::new_symbol(s);
        ptr
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_make_closure(
    env: *mut DlispValue,
    func_ptr: *const std::ffi::c_void,
) -> *mut DlispValue {
    unsafe {
        allocate_closure(ClosureData {
            env,
            func_ptr,
            key_form: 0,
            key_scope: std::ptr::null(),
            apply_ptr: std::ptr::null(),
            fixed_arity: 0,
            has_rest: false,
        })
    }
}

/// Creates a compiled closure with its entry points and Lisp arity.
///
/// # Safety
/// Both function pointers must use their respective compiled call signatures.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_make_compiled_closure(
    env: *mut DlispValue,
    func_ptr: *const c_void,
    key_form: u64,
    key_scope: *const c_void,
    apply_ptr: *const c_void,
    fixed_arity: i64,
    has_rest: bool,
) -> *mut DlispValue {
    unsafe {
        allocate_closure(ClosureData {
            env,
            func_ptr,
            key_form,
            key_scope,
            apply_ptr,
            fixed_arity,
            has_rest,
        })
    }
}

unsafe fn allocate_closure(data: ClosureData) -> *mut DlispValue {
    unsafe {
        let closure = dlisp_gc_malloc(std::mem::size_of::<ClosureData>()).cast::<ClosureData>();
        *closure = data;
        let value = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()).cast::<DlispValue>();
        *value = DlispValue {
            type_: ValueType::Closure,
            payload: crate::value::ValuePayload {
                closure_val: closure,
            },
        };
        value
    }
}

/// Calls a compiled closure after checking the count of supplied Lisp arguments.
///
/// # Safety
/// `value` must be null or a valid runtime value. `args` must be a proper
/// list of the supplied arguments, with exactly `count` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_call_closure(
    value: *mut DlispValue,
    args: *mut DlispValue,
    count: i64,
) -> *mut DlispValue {
    use crate::errors::raise_message;
    unsafe {
        let Some(value) = value.as_ref().filter(|v| v.type_ == ValueType::Closure) else {
            return raise_message("Value is not a function");
        };
        let closure = &*value.payload.closure_val;
        let fixed = closure.fixed_arity;
        if closure.has_rest && count < fixed {
            return raise_message(&format!(
                "Function expects at least {fixed} arguments, got {count}"
            ));
        }
        if !closure.has_rest && count != fixed {
            return raise_message(&format!("Function expects {fixed} arguments, got {count}"));
        }
        if closure.apply_ptr.is_null() {
            return raise_message("Value is not a function");
        }
        let apply: unsafe extern "C" fn(*mut DlispValue, *mut DlispValue) -> *mut DlispValue =
            std::mem::transmute(closure.apply_ptr);
        apply(closure.env, args)
    }
}

/// Creates an empty list distinct from nil.
#[unsafe(no_mangle)]
pub extern "C" fn dlisp_make_empty_list() -> *mut DlispValue {
    unsafe {
        let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        *ptr = DlispValue {
            type_: ValueType::List,
            payload: crate::value::ValuePayload {
                list_val: std::ptr::null_mut(),
            },
        };
        ptr
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `car` and `cdr` point to valid `DlispValue` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_make_cons(
    car: *mut DlispValue,
    cdr: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let list_data_ptr = dlisp_gc_malloc(std::mem::size_of::<ListData>()) as *mut ListData;
        *list_data_ptr = ListData { car, cdr };

        let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        (*ptr).type_ = ValueType::List;
        (*ptr).payload.list_val = list_data_ptr;
        ptr
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `car` and `cdr` point to valid `DlispValue` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_cons(car: *mut DlispValue, cdr: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if cdr.is_null() {
            return dlisp_make_cons(car, dlisp_make_nil());
        }

        match (*cdr).type_ {
            ValueType::List if (*cdr).payload.list_val.is_null() => {
                dlisp_make_cons(car, dlisp_make_nil())
            }
            ValueType::List | ValueType::Nil => dlisp_make_cons(car, cdr),
            _ => {
                let tail = dlisp_make_cons(cdr, dlisp_make_nil());
                dlisp_make_cons(car, tail)
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dlisp_make_float(val: f64) -> *mut DlispValue {
    unsafe {
        let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        *ptr = DlispValue::new_float(val);
        ptr
    }
}

/// The two immutable Boolean values are shared across calls and threads.
#[unsafe(no_mangle)]
pub extern "C" fn dlisp_make_bool(val: bool) -> *mut DlispValue {
    static TRUE: OnceLock<usize> = OnceLock::new();
    static FALSE: OnceLock<usize> = OnceLock::new();
    shared_scalar(if val { &TRUE } else { &FALSE }, DlispValue::new_bool(val))
}

#[unsafe(no_mangle)]
pub extern "C" fn dlisp_make_nil() -> *mut DlispValue {
    unsafe {
        let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        *ptr = DlispValue::new_nil();
        ptr
    }
}

// Rust ABI adapter for Option fallbacks on toolchains where extern "C"
// function items do not implement FnOnce.
pub(crate) fn nil_value() -> *mut DlispValue {
    dlisp_make_nil()
}
