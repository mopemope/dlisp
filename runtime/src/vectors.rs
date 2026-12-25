use crate::errors::raise_message;
use crate::print::format_lisp_value;
use crate::value::{DlispValue, ValueType, VectorData};
use crate::{dlisp_gc_malloc, dlisp_make_int, dlisp_make_nil};

#[unsafe(no_mangle)]
pub extern "C" fn dlisp_make_vector(capacity: usize) -> *mut DlispValue {
    unsafe {
        let vec_data = dlisp_gc_malloc(std::mem::size_of::<VectorData>()) as *mut VectorData;
        (*vec_data).len = 0;
        (*vec_data).cap = capacity;
        if capacity > 0 {
            let data = dlisp_gc_malloc(capacity * std::mem::size_of::<*mut DlispValue>())
                as *mut *mut DlispValue;
            (*vec_data).data = data;
        } else {
            (*vec_data).data = std::ptr::null_mut();
        }

        let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        *ptr = DlispValue::new_vector(vec_data);
        ptr
    }
}

/// Pushes a value onto the end of a vector.
///
/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `vec` and `val` point to valid `DlispValue` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_vector_push(vec: *mut DlispValue, val: *mut DlispValue) {
    unsafe {
        if vec.is_null() || (*vec).type_ != ValueType::Vector {
            eprintln!("Type Error: vector push requires vector");
            std::process::abort();
        }
        let vec_data = (*vec).payload.vector_val;
        if vec_data.is_null() {
            eprintln!("Internal Error: vector data is null");
            std::process::abort();
        }

        let len = (*vec_data).len;
        let cap = (*vec_data).cap;

        if len >= cap {
            // Reallocate (simple strategy: double capacity)
            let new_cap = if cap == 0 { 4 } else { cap * 2 };
            let new_data = dlisp_gc_malloc(new_cap * std::mem::size_of::<*mut DlispValue>())
                as *mut *mut DlispValue;

            if !(*vec_data).data.is_null() {
                std::ptr::copy_nonoverlapping((*vec_data).data, new_data, len);
            }

            (*vec_data).data = new_data;
            (*vec_data).cap = new_cap;
        }

        let data = (*vec_data).data;
        *data.add(len) = val;
        (*vec_data).len = len + 1;
    }
}

/// Looks up a vector index, preserving the distinction between a missing
/// element and a stored nil.
///
/// # Safety
/// `vector` must point to a valid vector.
pub(crate) unsafe fn vector_element(
    vector: *mut DlispValue,
    index: i64,
) -> Option<*mut DlispValue> {
    let index = usize::try_from(index).ok()?;
    unsafe {
        let data = (*vector).payload.vector_val;
        if data.is_null() || index >= (*data).len {
            return None;
        }
        Some(*(*data).data.add(index))
    }
}

/// Implements `nth` for vectors, lists, and nil. Invalid arguments return
/// the throw sentinel, while out-of-range indices yield nil.
///
/// # Safety
/// Both arguments must be null or point to valid runtime values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_vector_get(
    collection: *mut DlispValue,
    index_value: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        if index_value.is_null() || (*index_value).type_ != ValueType::Int {
            let value = if !index_value.is_null()
                && (*index_value).type_ == ValueType::List
                && (*index_value).payload.list_val.is_null()
            {
                "nil".to_string()
            } else {
                format_lisp_value(index_value)
            };
            return raise_message(&format!("nth: index must be integer, got {value}"));
        }
        let index = (*index_value).payload.int_val;
        if index < 0 {
            return raise_message("nth: index cannot be negative");
        }

        if collection.is_null() {
            return dlisp_make_nil();
        }
        match (*collection).type_ {
            ValueType::Vector => {
                vector_element(collection, index).unwrap_or_else(crate::constructors::nil_value)
            }
            ValueType::List => {
                let mut current = collection;
                let mut remaining = index;
                let mut ticks = crate::http_cancel::NativeLoop::default();
                while !current.is_null() && (*current).type_ == ValueType::List {
                    crate::http_cancel::native_try!(ticks.step());
                    let cell = (*current).payload.list_val;
                    if cell.is_null() {
                        break;
                    }
                    if remaining == 0 {
                        return (*cell).car;
                    }
                    remaining -= 1;
                    current = (*cell).cdr;
                }
                dlisp_make_nil()
            }
            ValueType::Nil => dlisp_make_nil(),
            _ => {
                let value = format_lisp_value(collection);
                raise_message(&format!("nth: expected collection, got {value}"))
            }
        }
    }
}

/// Returns the number of elements in a collection.
///
/// Matches the interpreter `count` builtin: lists are walked cell by cell,
/// vectors and maps use their stored length, strings count Unicode scalars, and nil counts as 0.
///
/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `vec` points to a valid `DlispValue` struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_vector_count(vec: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if vec.is_null() {
            return dlisp_make_int(0);
        }
        match (*vec).type_ {
            ValueType::Vector => {
                let vec_data = (*vec).payload.vector_val;
                if vec_data.is_null() {
                    return dlisp_make_int(0);
                }
                dlisp_make_int((*vec_data).len as i64)
            }
            ValueType::List => {
                let mut len: i64 = 0;
                let mut current = (*vec).payload.list_val;
                let mut ticks = crate::http_cancel::NativeLoop::default();
                while !current.is_null() {
                    crate::http_cancel::native_try!(ticks.step());
                    len += 1;
                    let cdr = (*current).cdr;
                    if cdr.is_null() || (*cdr).type_ != ValueType::List {
                        break;
                    }
                    current = (*cdr).payload.list_val;
                }
                dlisp_make_int(len)
            }
            ValueType::Nil => dlisp_make_int(0),
            ValueType::Map => dlisp_make_int((*(*vec).payload.map_val).len as i64),
            ValueType::String => crate::dlisp_string_length(vec),
            _ => raise_message(&format!(
                "count: expected collection, got {}",
                format_lisp_value(vec)
            )),
        }
    }
}

/// Returns a shallow copy of the vector.
///
/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `vec` points to a valid `DlispValue` struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_vector_copy(vec: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if vec.is_null() || (*vec).type_ != ValueType::Vector {
            eprintln!("Type Error: vector copy requires vector");
            std::process::abort();
        }
        let original_vec_data = (*vec).payload.vector_val;
        if original_vec_data.is_null() {
            return dlisp_make_vector(0); // Copy of an empty vector is an empty vector
        }

        let original_len = (*original_vec_data).len;
        let original_cap = (*original_vec_data).cap;
        let original_data = (*original_vec_data).data;

        let new_vec_data = dlisp_gc_malloc(std::mem::size_of::<VectorData>()) as *mut VectorData;
        (*new_vec_data).len = original_len;
        (*new_vec_data).cap = original_cap; // Keep same capacity for now

        if original_len > 0 {
            let new_data = dlisp_gc_malloc(original_cap * std::mem::size_of::<*mut DlispValue>())
                as *mut *mut DlispValue;
            std::ptr::copy_nonoverlapping(original_data, new_data, original_len);
            (*new_vec_data).data = new_data;
        } else {
            (*new_vec_data).data = std::ptr::null_mut();
        }

        let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        *ptr = DlispValue::new_vector(new_vec_data);
        ptr
    }
}
