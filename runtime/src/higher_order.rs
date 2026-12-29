use crate::cmp::dlisp_is_truthy;
use crate::errors::raise_message;
use crate::http_cancel::{NativeLoop, native_try};
use crate::lists::{build_list, collect_sequence};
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

/// Validate a callback only when an element is actually visited. The fast
/// typed entry is valid for an exact fixed arity. Otherwise the list entry
/// checks the argument count and assembles any rest parameter.
///
/// # Safety
/// Values must be valid runtime pointers. Legacy closures without an apply
/// entry must use the unary or binary ABI expected by their caller.
pub(crate) unsafe fn call_callback(
    func: *mut DlispValue,
    args: &[*mut DlispValue],
) -> *mut DlispValue {
    unsafe {
        let Some(function) = func.as_ref().filter(|f| f.type_ == ValueType::Closure) else {
            return raise_message("Value is not a function");
        };
        let closure = &*function.payload.closure_val;
        let count = args.len() as i64;
        if !closure.apply_ptr.is_null() && (closure.has_rest || closure.fixed_arity != count) {
            return crate::dlisp_call_closure(func, build_list(args), count);
        }
        match *args {
            [item] => {
                let callback: ClosureFunc1 = std::mem::transmute(closure.func_ptr);
                callback(closure.env, item)
            }
            [a, b] => {
                let callback: ClosureFunc2 = std::mem::transmute(closure.func_ptr);
                callback(closure.env, a, b)
            }
            _ => unreachable!("collection callback arity"),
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
pub(crate) unsafe fn build_collection(
    is_vector: bool,
    elems: &[*mut DlispValue],
) -> *mut DlispValue {
    unsafe {
        if is_vector {
            let rv = dlisp_make_vector(elems.len());
            let mut ticks = NativeLoop::default();
            for e in elems {
                native_try!(ticks.step());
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
    unsafe { map_items(func, coll, false) }
}

/// # Safety
/// Both arguments must be null or valid runtime values. Legacy callbacks
/// must use the binary ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_map_indexed(
    func: *mut DlispValue,
    coll: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { map_items(func, coll, true) }
}

unsafe fn map_items(
    func: *mut DlispValue,
    coll: *mut DlispValue,
    indexed: bool,
) -> *mut DlispValue {
    unsafe {
        if coll.is_null() || (*coll).type_ == ValueType::Nil {
            return dlisp_make_nil();
        }

        let Some(elems) = native_try!(collect_sequence(coll)) else {
            return invalid_collection(if indexed { "map-indexed" } else { "map" }, coll);
        };

        let is_vector = (*coll).type_ == ValueType::Vector;
        if elems.is_empty() {
            return if is_vector {
                dlisp_make_vector(0)
            } else {
                dlisp_make_empty_list()
            };
        }

        // Only this builder owns the GC-scanned pages during callbacks.
        // Publish once so filling the result never copies a shared path.
        let len = elems.len();
        let mut pages = crate::pages::PageBuilder::new();
        let mut ticks = NativeLoop::default();
        for (index, item) in elems.into_iter().enumerate() {
            native_try!(ticks.step());
            let out = if indexed {
                call_callback(func, &[crate::dlisp_make_int(index as i64), item])
            } else {
                call_callback(func, &[item])
            };
            if is_throw_sentinel(out) {
                return out; // propagate the callback's throw
            }
            pages.set(index, out);
        }
        let mapped = dlisp_make_vector(len);
        let data = (*mapped).payload.vector_val;
        (*data).data = pages.finish();
        (*data).len = len;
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
/// Both arguments must be null or valid runtime values. Legacy callbacks
/// must use the unary ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_filter(
    func: *mut DlispValue,
    coll: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let Some(elems) = native_try!(collect_sequence(coll)) else {
            return invalid_collection("filter", coll);
        };

        if coll.is_null() || (*coll).type_ == ValueType::Nil {
            return dlisp_make_nil();
        }

        let is_vector = (*coll).type_ == ValueType::Vector;

        let mut kept: Vec<*mut DlispValue> = Vec::with_capacity(elems.len());
        let mut ticks = NativeLoop::default();
        for item in elems {
            native_try!(ticks.step());
            let condition = call_callback(func, &[item]);
            if is_throw_sentinel(condition) {
                return condition; // propagate the callback's throw
            }
            if !condition.is_null() && dlisp_is_truthy(condition) != 0 {
                kept.push(item);
            }
        }

        let result = build_collection(is_vector, &kept);
        std::hint::black_box(coll);
        result
    }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// Arguments must be null or valid runtime values. Legacy callbacks must use the binary ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_reduce(
    func: *mut DlispValue,
    init: *mut DlispValue,
    coll: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let Some(elems) = native_try!(collect_sequence(coll)) else {
            return invalid_collection("reduce", coll);
        };

        if elems.is_empty() {
            return init;
        }
        let builtin_add = func.as_ref().is_some_and(|f| {
            f.type_ == ValueType::Closure
                && f.payload
                    .closure_val
                    .as_ref()
                    .is_some_and(crate::builtin_values::is_builtin_add)
        });
        let mut acc = init;
        let mut ticks = NativeLoop::default();
        for item in elems {
            native_try!(ticks.step());
            // First-class + folds from integer zero. Only an integer
            // accumulator can skip that step without changing signed zero.
            acc = if builtin_add && acc.as_ref().is_some_and(|a| a.type_ == ValueType::Int) {
                crate::dlisp_add(acc, item)
            } else {
                call_callback(func, &[acc, item])
            };
            if is_throw_sentinel(acc) {
                return acc; // propagate; stop feeding the sentinel onward
            }
        }

        std::hint::black_box(coll);
        acc
    }
}

#[derive(Clone, Copy)]
enum Predicate {
    Some,
    Every,
    Find,
}

unsafe fn search(
    func: *mut DlispValue,
    coll: *mut DlispValue,
    predicate: Predicate,
) -> *mut DlispValue {
    unsafe {
        let result = if coll.as_ref().is_some_and(|v| v.type_ == ValueType::Vector) {
            // Copy the persistent root, not the elements. A callback may append
            // to this same vector or trigger collection during the search.
            let data = (*coll).payload.vector_val.as_ref().copied();
            native_try!(crate::http_cancel::check_input(
                data.as_ref().map_or(0, |v| v.len)
            ));
            let items = data.iter().flat_map(|v| (0..v.len).map(|i| v.data.get(i)));
            let result = search_items(func, items, predicate);
            std::hint::black_box(data);
            result
        } else {
            // Validate a whole list before invoking any callback.
            let Some(items) = native_try!(collect_sequence(coll)) else {
                let name = match predicate {
                    Predicate::Some => "some",
                    Predicate::Every => "every",
                    Predicate::Find => "find",
                };
                return invalid_collection(name, coll);
            };
            search_items(func, items, predicate)
        };
        std::hint::black_box((func, coll));
        result
    }
}

unsafe fn search_items(
    func: *mut DlispValue,
    items: impl IntoIterator<Item = *mut DlispValue>,
    predicate: Predicate,
) -> *mut DlispValue {
    unsafe {
        let mut ticks = NativeLoop::default();
        for item in items {
            native_try!(ticks.step());
            let val = call_callback(func, &[item]);
            if is_throw_sentinel(val) {
                return val;
            }
            let truthy = !val.is_null() && dlisp_is_truthy(val) != 0;
            match predicate {
                Predicate::Some if truthy => return val,
                Predicate::Every if !truthy => return crate::dlisp_make_bool(false),
                Predicate::Find if truthy => return item,
                _ => {}
            }
        }
        match predicate {
            Predicate::Every => crate::dlisp_make_bool(true),
            _ => dlisp_make_nil(),
        }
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
    unsafe { search(func, coll, Predicate::Some) }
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
    unsafe { search(func, coll, Predicate::Every) }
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
    unsafe { search(func, coll, Predicate::Find) }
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
        let Some(elems) = native_try!(collect_sequence(coll)) else {
            return invalid_collection("for-each", coll);
        };

        let mut ticks = NativeLoop::default();
        for item in elems {
            native_try!(ticks.step());
            let out = call_callback(func, &[item]);
            if is_throw_sentinel(out) {
                return out; // propagate the callback's throw
            }
        }

        std::hint::black_box(coll);
        dlisp_make_nil()
    }
}

/// # Safety
/// `args` is a proper list of evaluated values, including the callable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_apply(args: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let values = native_try!(collect_sequence(args)).unwrap_or_default();
        let [function, prefix @ .., tail] = values.as_slice() else {
            return raise_message(
                "apply requires at least 2 arguments (function and a list of arguments)",
            );
        };
        let Some(spread) = native_try!(collect_sequence(*tail)) else {
            return raise_message("apply requires the last argument to be a list or vector");
        };
        let mut items = dlisp_make_nil();
        let mut ticks = NativeLoop::default();
        for value in prefix.iter().chain(&spread).rev() {
            native_try!(ticks.step());
            items = crate::dlisp_make_cons(*value, items);
        }
        std::hint::black_box(args);
        crate::dlisp_call_closure(*function, items, (prefix.len() + spread.len()) as i64)
    }
}

/// Both evaluators decorate each item once, then use the same stable ordering.
pub enum SortKey {
    Integer(i64),
    Float(f64),
    Text(String),
}

pub const SORT_KEY_ERROR: &str =
    "sort-by requires all keys to be numbers or all keys to be strings";

/// Pick a single ordering for the whole input. Switching to display
/// order per pair would allow cycles such as 2 < 11 < "15" < 2.
pub fn sort_values<T>(
    items: Vec<T>,
    numeric: impl Fn(&T) -> Option<SortKey>,
    display: impl Fn(&T) -> String,
) -> Result<Vec<T>, &'static str> {
    if items.iter().all(|v| numeric(v).is_some()) {
        let mut keyed: Vec<_> = items
            .into_iter()
            .map(|v| (numeric(&v).unwrap(), v))
            .collect();
        sort_keyed(&mut keyed).map_err(|_| "sort cannot order NaN")?;
        Ok(keyed.into_iter().map(|(_, v)| v).collect())
    } else {
        let mut items = items;
        items.sort_by_cached_key(display);
        Ok(items)
    }
}

pub fn sort_keyed<T>(items: &mut [(SortKey, T)]) -> Result<(), &'static str> {
    use crate::cmp::compare_integer_float;
    use SortKey::{Float, Integer, Text};
    let text = matches!(items.first(), Some((Text(_), _)));
    if items
        .iter()
        .any(|(key, _)| matches!(key, Text(_)) != text || matches!(key,Float(x) if x.is_nan()))
    {
        return Err(SORT_KEY_ERROR);
    }
    items.sort_by(|(a, _), (b, _)| match (a, b) {
        (Text(x), Text(y)) => x.cmp(y),
        (Integer(x), Integer(y)) => x.cmp(y),
        (Float(x), Float(y)) => x.partial_cmp(y).unwrap(),
        (Integer(x), Float(y)) => compare_integer_float(*x, *y).unwrap(),
        (Float(x), Integer(y)) => compare_integer_float(*y, *x).unwrap().reverse(),
        _ => unreachable!(),
    });
    Ok(())
}

/// # Safety
/// Both values must be valid runtime pointers. The callback takes one argument.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_sort_by(
    func: *mut DlispValue,
    coll: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        if coll.is_null() || (*coll).type_ == ValueType::Nil {
            return dlisp_make_nil();
        }
        let Some(items) = native_try!(collect_sequence(coll)) else {
            return invalid_collection("sort-by", coll);
        };
        let mut keyed = Vec::with_capacity(items.len());
        let mut ticks = NativeLoop::default();
        for item in items {
            native_try!(ticks.step());
            let key = call_callback(func, &[item]);
            if is_throw_sentinel(key) {
                return key;
            }
            let key = match (*key).type_ {
                ValueType::Int => SortKey::Integer((*key).payload.int_val),
                ValueType::Float => SortKey::Float((*key).payload.float_val),
                ValueType::String => SortKey::Text(
                    std::ffi::CStr::from_ptr((*key).payload.str_val)
                        .to_string_lossy()
                        .into_owned(),
                ),
                _ => return raise_message(SORT_KEY_ERROR),
            };
            keyed.push((key, item));
        }
        if let Err(error) = sort_keyed(&mut keyed) {
            return raise_message(error);
        }
        let sorted: Vec<_> = keyed.into_iter().map(|(_, item)| item).collect();
        let result = build_collection((*coll).type_ == ValueType::Vector, &sorted);
        std::hint::black_box(coll);
        result
    }
}
