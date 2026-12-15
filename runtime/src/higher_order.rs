use crate::cmp::dlisp_is_truthy;
use crate::errors::raise_message;
use crate::lists::{build_list, list_to_vec, vector_to_vec};
use crate::print::format_lisp_value;
use crate::value::{DlispValue, ValueType};
use crate::vectors::{dlisp_make_vector, dlisp_vector_push};
use crate::{dlisp_make_empty_list, dlisp_make_nil, dlisp_vector_to_list};

/// Returns true when `ptr` is the thread's throw sentinel: a callback
/// raised a catchable throw, so the helper must return that pointer
/// immediately instead of integrating it into its result.
///
/// # Safety
/// Only compares addresses; `ptr` need not be dereferenceable.
#[inline]
fn is_throw_sentinel(ptr: *mut DlispValue) -> bool {
    !ptr.is_null() && ptr == crate::dlisp_throw_sentinel()
}

/// Signature of a compiled closure taking 1 Lisp argument.
/// The first argument is the environment pointer.
type ClosureFunc1 =
    unsafe extern "C" fn(env: *mut DlispValue, arg1: *mut DlispValue) -> *mut DlispValue;

/// Signature of a compiled closure taking 2 Lisp arguments.
type ClosureFunc2 = unsafe extern "C" fn(
    env: *mut DlispValue,
    arg1: *mut DlispValue,
    arg2: *mut DlispValue,
) -> *mut DlispValue;

/// Collects the elements of a list, vector, or nil into a Vec.
/// Returns `None` when `val` is not a collection.
///
/// # Safety
/// Dereferences raw pointers; caller must pass valid `DlispValue` pointers.
unsafe fn collection_to_elems(val: *mut DlispValue) -> Option<Vec<*mut DlispValue>> {
    unsafe {
        if val.is_null() || (*val).type_ == ValueType::Nil {
            return Some(Vec::new());
        }
        match (*val).type_ {
            ValueType::List => list_to_vec(val),
            ValueType::Vector => Some(vector_to_vec(val)),
            _ => None,
        }
    }
}

/// # Safety
/// `coll` must point to a valid runtime value.
unsafe fn invalid_collection(name: &str, coll: *mut DlispValue) -> *mut DlispValue {
    let position = if name == "reduce" { "third" } else { "second" };
    raise_message(&format!(
        "{name} expects a list or vector as the {position} argument, got: {}",
        unsafe { format_lisp_value(coll) }
    ))
}

/// Builds the result container matching the input shape:
/// vectors stay vectors and lists stay lists.
///
/// # Safety
/// Dereferences raw pointers returned by GC allocation helpers.
unsafe fn build_collection(is_vector: bool, elems: &[*mut DlispValue]) -> *mut DlispValue {
    unsafe {
        if is_vector {
            let rv = dlisp_make_vector(elems.len());
            for e in elems {
                dlisp_vector_push(rv, *e);
            }
            rv
        } else {
            build_list(elems)
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// Each argument must be null or point to a valid runtime value. A closure
/// used as `func` must use the unary callback ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_map(
    func: *mut DlispValue,
    coll: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        if coll.is_null() || (*coll).type_ == ValueType::Nil {
            return dlisp_make_nil();
        }

        let Some(elems) = collection_to_elems(coll) else {
            return invalid_collection("map", coll);
        };

        let is_vector = (*coll).type_ == ValueType::Vector;
        if elems.is_empty() {
            return if is_vector {
                dlisp_make_vector(0)
            } else {
                dlisp_make_empty_list()
            };
        }

        let Some(function) = func
            .as_ref()
            .filter(|func| func.type_ == ValueType::Closure)
        else {
            return raise_message("Value is not a function");
        };
        let closure = &*function.payload.closure_val;
        let func_ptr: ClosureFunc1 = std::mem::transmute(closure.func_ptr);
        let env_ptr = closure.env;

        // A callback can trigger collection, so store each result in a GC-owned vector.
        let mapped = dlisp_make_vector(elems.len());
        for item in elems {
            let out = func_ptr(env_ptr, item);
            if is_throw_sentinel(out) {
                return out; // propagate the callback's throw
            }
            dlisp_vector_push(mapped, out);
        }
        // The input collection owns the values copied into the temporary Rust Vec.
        std::hint::black_box(coll);
        std::hint::black_box(func);

        if is_vector {
            mapped
        } else {
            let list = dlisp_vector_to_list(mapped);
            // The vector must remain a root while constructing the list.
            std::hint::black_box(mapped);
            list
        }
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `func` is a valid `DlispValue` pointing to a closure,
/// and `coll` is null or points to a valid `DlispValue`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_filter(
    func: *mut DlispValue,
    coll: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let Some(elems) = collection_to_elems(coll) else {
            return invalid_collection("filter", coll);
        };

        if func.is_null() || (*func).type_ != ValueType::Closure {
            return dlisp_make_nil();
        }

        if coll.is_null() || (*coll).type_ == ValueType::Nil {
            return dlisp_make_nil();
        }

        let closure = (*func).payload.closure_val;
        let func_ptr: ClosureFunc1 = std::mem::transmute((*closure).func_ptr);
        let env_ptr = (*closure).env;

        let is_vector = (*coll).type_ == ValueType::Vector;

        let mut kept: Vec<*mut DlispValue> = Vec::with_capacity(elems.len());
        for item in elems {
            let condition = func_ptr(env_ptr, item);
            if is_throw_sentinel(condition) {
                return condition; // propagate the callback's throw
            }
            if !condition.is_null() && dlisp_is_truthy(condition) != 0 {
                kept.push(item);
            }
        }

        build_collection(is_vector, &kept)
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `func` is a valid `DlispValue` pointing to a closure,
/// `init` is a valid `DlispValue`, and `coll` is null or points to a valid `DlispValue`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_reduce(
    func: *mut DlispValue,
    init: *mut DlispValue,
    coll: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let Some(elems) = collection_to_elems(coll) else {
            return invalid_collection("reduce", coll);
        };

        if func.is_null() || (*func).type_ != ValueType::Closure {
            return init; // Better than nil if func is invalid
        }

        let closure = &*(*func).payload.closure_val;
        // JSON's callback entry accepts one argument. Use its checked list
        // entry for the binary application, if the collection has an item.
        if crate::json::JsonFunction::from_closure(closure).is_some() {
            return match elems.first() {
                Some(&item) => crate::dlisp_call_closure(func, build_list(&[init, item]), 2),
                None => init,
            };
        }
        let func_ptr: ClosureFunc2 = std::mem::transmute(closure.func_ptr);
        let env_ptr = closure.env;

        let mut acc = init;
        for item in elems {
            acc = func_ptr(env_ptr, acc, item);
            if is_throw_sentinel(acc) {
                return acc; // propagate; stop feeding the sentinel onward
            }
        }

        acc
    }
}

/// Returns the first truthy result of applying `func` to each element,
/// or nil when every result is falsy (matching the interpreter `some`).
///
/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_some(
    func: *mut DlispValue,
    coll: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let Some(elems) = collection_to_elems(coll) else {
            return invalid_collection("some", coll);
        };

        if func.is_null() || (*func).type_ != ValueType::Closure {
            return dlisp_make_nil();
        }

        let closure = (*func).payload.closure_val;
        let func_ptr: ClosureFunc1 = std::mem::transmute((*closure).func_ptr);
        let env_ptr = (*closure).env;

        for item in elems {
            let val = func_ptr(env_ptr, item);
            if is_throw_sentinel(val) {
                return val; // propagate before any truthiness test
            }
            if !val.is_null() && dlisp_is_truthy(val) != 0 {
                return val;
            }
        }

        dlisp_make_nil()
    }
}

/// Returns true when `func` yields a truthy result for every element
/// (vacuously true for empty collections), matching the interpreter `every`.
///
/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_every(
    func: *mut DlispValue,
    coll: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        use crate::constructors::dlisp_make_bool;

        let Some(elems) = collection_to_elems(coll) else {
            return invalid_collection("every", coll);
        };

        if func.is_null() || (*func).type_ != ValueType::Closure {
            return dlisp_make_bool(true);
        }

        let closure = (*func).payload.closure_val;
        let func_ptr: ClosureFunc1 = std::mem::transmute((*closure).func_ptr);
        let env_ptr = (*closure).env;

        for item in elems {
            let val = func_ptr(env_ptr, item);
            if is_throw_sentinel(val) {
                return val; // propagate before any truthiness test
            }
            if val.is_null() || dlisp_is_truthy(val) == 0 {
                return dlisp_make_bool(false);
            }
        }

        dlisp_make_bool(true)
    }
}

/// Returns the first element for which `func` produces a truthy result,
/// or nil (matching the interpreter `find`).
///
/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_find(
    func: *mut DlispValue,
    coll: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let Some(elems) = collection_to_elems(coll) else {
            return invalid_collection("find", coll);
        };

        if func.is_null() || (*func).type_ != ValueType::Closure {
            return dlisp_make_nil();
        }

        let closure = (*func).payload.closure_val;
        let func_ptr: ClosureFunc1 = std::mem::transmute((*closure).func_ptr);
        let env_ptr = (*closure).env;

        for item in elems {
            let val = func_ptr(env_ptr, item);
            if is_throw_sentinel(val) {
                return val; // propagate before any truthiness test
            }
            if !val.is_null() && dlisp_is_truthy(val) != 0 {
                return item;
            }
        }

        dlisp_make_nil()
    }
}

/// Applies `func` to every element for side effects and returns nil
/// (matching the interpreter `for-each`).
///
/// # Safety
/// This function is unsafe because it dereferences raw pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_for_each(
    func: *mut DlispValue,
    coll: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let Some(elems) = collection_to_elems(coll) else {
            return invalid_collection("for-each", coll);
        };

        if func.is_null() || (*func).type_ != ValueType::Closure {
            return dlisp_make_nil();
        }

        let closure = (*func).payload.closure_val;
        let func_ptr: ClosureFunc1 = std::mem::transmute((*closure).func_ptr);
        let env_ptr = (*closure).env;

        for item in elems {
            let out = func_ptr(env_ptr, item);
            if is_throw_sentinel(out) {
                return out; // propagate the callback's throw
            }
        }

        dlisp_make_nil()
    }
}
