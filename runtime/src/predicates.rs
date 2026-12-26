use crate::constructors::dlisp_make_bool;
use crate::errors::gc_string;
use crate::value::{DlispValue, ValueType};

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_nil_p(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { dlisp_make_bool(!val.is_null() && (*val).type_ == ValueType::Nil) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_list_p(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        dlisp_make_bool(
            !val.is_null() && ((*val).type_ == ValueType::List || (*val).type_ == ValueType::Nil),
        )
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_number_p(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        dlisp_make_bool(
            !val.is_null() && ((*val).type_ == ValueType::Int || (*val).type_ == ValueType::Float),
        )
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_string_p(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { dlisp_make_bool(!val.is_null() && (*val).type_ == ValueType::String) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_symbol_p(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { dlisp_make_bool(!val.is_null() && (*val).type_ == ValueType::Symbol) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_keyword_p(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { dlisp_make_bool(!val.is_null() && (*val).type_ == ValueType::Keyword) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_vector_p(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { dlisp_make_bool(!val.is_null() && (*val).type_ == ValueType::Vector) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_map_p(val: *mut DlispValue) -> *mut DlispValue {
    unsafe { dlisp_make_bool(!val.is_null() && (*val).type_ == ValueType::Map) }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_is_empty(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if val.is_null() || (*val).type_ == ValueType::Nil {
            return dlisp_make_bool(true);
        }
        let is_empty = match (*val).type_ {
            ValueType::List => (*val).payload.list_val.is_null(),
            ValueType::Vector => {
                let vec_data = (*val).payload.vector_val;
                vec_data.is_null() || (*vec_data).len == 0
            }
            ValueType::Map | ValueType::Set => {
                let map_data = (*val).payload.map_val;
                map_data.is_null() || (*map_data).len == 0
            }
            ValueType::String => *(*val).payload.str_val == 0,
            _ => {
                return crate::errors::raise_message("empty? requires a collection or string");
            }
        };
        dlisp_make_bool(is_empty)
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_type_of(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let name = if val.is_null() {
            "nil"
        } else {
            match (*val).type_ {
                ValueType::Int => "integer",
                ValueType::Float => "float",
                ValueType::Bool => "boolean",
                ValueType::Nil => "nil",
                ValueType::String => "string",
                ValueType::Symbol => "symbol",
                ValueType::Keyword => "keyword",
                ValueType::List => "cons",
                ValueType::Vector => "vector",
                ValueType::Map => "map",
                ValueType::Set => "set",
                ValueType::Closure => {
                    if (*val)
                        .payload
                        .closure_val
                        .as_ref()
                        .and_then(crate::builtin_values::name)
                        .is_some()
                    {
                        "function"
                    } else {
                        "closure"
                    }
                }
                ValueType::Channel => "channel",
                ValueType::Atom => "atom",
                ValueType::Task => "task",
                ValueType::Ref => "ref",
                ValueType::NativePtr => "native_ptr",
                ValueType::Error => "error",
            }
        };
        gc_string(name)
    }
}
