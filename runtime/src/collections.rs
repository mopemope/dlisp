use crate::constructors::{dlisp_cons, dlisp_make_nil};
use crate::lists::list_cell;
use crate::maps::map_lookup;
use crate::value::{DlispValue, ValueType};
use crate::vectors::{dlisp_vector_copy, dlisp_vector_push, vector_element};

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_get(
    collection: *mut DlispValue,
    key: *mut DlispValue,
    default: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        if collection.is_null() {
            return default;
        }

        match (*collection).type_ {
            ValueType::Map | ValueType::Set => {
                map_lookup((*collection).payload.map_val, key).unwrap_or(default)
            }
            ValueType::Vector if !key.is_null() && (*key).type_ == ValueType::Int => {
                vector_element(collection, (*key).payload.int_val).unwrap_or(default)
            }
            ValueType::Vector | ValueType::Nil => default,
            ValueType::List if list_cell(collection).is_none() => default,
            _ => dlisp_make_nil(),
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_conj(
    collection: *mut DlispValue,
    item: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        if collection.is_null() || (*collection).type_ == ValueType::Nil {
            return dlisp_cons(item, collection);
        }

        match (*collection).type_ {
            ValueType::List => dlisp_cons(item, collection),
            ValueType::Set => crate::maps::update_set(collection, &[item], false),
            ValueType::Vector => {
                let copied = dlisp_vector_copy(collection);
                dlisp_vector_push(copied, item);
                copied
            }
            _ => crate::errors::raise_message(&format!(
                "conj: expected collection, got {}",
                crate::print::format_lisp_value(collection)
            )),
        }
    }
}
