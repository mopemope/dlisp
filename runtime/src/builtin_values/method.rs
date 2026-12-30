//! Operators captured by a JIT method outlive the interpreter's argument
//! bridge. Keep the target live, but never export a callable read from a
//! mutable handle or store an adapted argument through reset!.
use super::{Ptr, list_cell, raise_message};
use crate::value::{DlispValue, ValueType};
use std::collections::HashSet;
use std::sync::atomic::{AtomicPtr, Ordering};

/// # Safety
/// The slot must be a traced JIT global containing a valid runtime function
/// or null. Its lifetime must cover all uses of the returned closure.
pub unsafe fn operator(slot: &'static AtomicPtr<DlispValue>, swap: bool) -> Ptr {
    let entry = if swap {
        invoke::<true> as super::Entry
    } else {
        invoke::<false>
    };
    unsafe { rest_closure(std::ptr::from_ref(slot).cast_mut().cast(), entry) }
}

/// # Safety
/// The method must be a live compiled closure. Its original apply entry
/// validates arity and packs rest arguments when dispatched.
pub unsafe fn checked(method: Ptr) -> Ptr {
    unsafe { rest_closure(method, dispatch) }
}

unsafe fn rest_closure(env: Ptr, entry: super::Entry) -> Ptr {
    let entry = entry as *const _;
    unsafe { crate::dlisp_make_compiled_closure(env, entry, 0, std::ptr::null(), entry, 0, true) }
}

unsafe extern "C" fn dispatch(method: Ptr, args: Ptr) -> Ptr {
    // SAFETY: checked constructs this rest-list entry with the original method.
    unsafe { call_checked(method, args, false, false) }
}

unsafe extern "C" fn invoke<const SWAP: bool>(env: Ptr, args: Ptr) -> Ptr {
    // SAFETY: operator constructs this entry with a traced global slot.
    unsafe {
        let target = (*env.cast::<AtomicPtr<DlispValue>>()).load(Ordering::Acquire);
        if target.is_null() {
            return raise_message("method binding requires the interpreter");
        }
        call_checked(target, args, true, SWAP)
    }
}

unsafe fn call_checked(target: Ptr, args: Ptr, check_inputs: bool, swap: bool) -> Ptr {
    unsafe {
        let mut count = 0;
        let mut tail = args;
        while let Some((arg, rest)) = list_cell(tail) {
            // swap! may receive a checked, persistent updater such as
            // inc. An arbitrary adapter supplied by a caller cannot pass.
            let updater = swap
                && count == 1
                && arg.as_ref().is_some_and(|v| {
                    v.type_ == ValueType::Closure
                        && (*v.payload.closure_val).func_ptr == invoke::<false> as *const _
                });
            if check_inputs && !updater && !data_only(arg) {
                return raise_message("cannot pass a callback to a compiled method operator");
            }
            count += 1;
            tail = rest;
        }
        let result = crate::dlisp_call_closure(target, args, count);
        let payload = if result == crate::errors::dlisp_throw_sentinel() {
            crate::errors::pending_value()
        } else {
            result
        };
        if !data_only(payload) {
            return raise_message("cannot return a callback from a compiled method");
        }
        result
    }
}

// Inspect the exact value used by the call, never a speculative earlier
// read. Visit shared collection nodes once and avoid recursion on deep lists.
unsafe fn data_only(root: Ptr) -> bool {
    // SAFETY: the caller holds the argument or result on its stack.
    match unsafe { root.as_ref() }.map(|v| v.type_) {
        Some(ValueType::Closure) => return false,
        Some(
            ValueType::List
            | ValueType::Vector
            | ValueType::Map
            | ValueType::Set
            | ValueType::Error,
        ) => {}
        _ => return true,
    }
    // Rust containers are not traced by Boehm. Keep the graph reachable.
    let _root = unsafe { crate::gc::Root::new(root) };
    let mut pending = vec![root];
    let mut seen = HashSet::new();
    while let Some(ptr) = pending.pop() {
        // SAFETY: root is live throughout the walk. Follow immutable edges
        // only, never the contents of another mutable handle.
        unsafe {
            let Some(value) = ptr.as_ref() else { continue };
            match value.type_ {
                ValueType::Closure => return false,
                ValueType::Vector
                | ValueType::Map
                | ValueType::Set
                | ValueType::List
                | ValueType::Error => {}
                _ => continue,
            }
            if !seen.insert(ptr) {
                continue;
            }
            match value.type_ {
                ValueType::List => {
                    if let Some((head, tail)) = list_cell(ptr) {
                        pending.push(tail);
                        pending.push(head);
                    }
                }
                ValueType::Vector => {
                    let vec = &*value.payload.vector_val;
                    pending.extend((0..vec.len).map(|i| vec.data.get(i)));
                }
                ValueType::Map | ValueType::Set => {
                    for (key, val) in crate::maps::map_entries(value.payload.map_val) {
                        pending.extend([key, val]);
                    }
                }
                ValueType::Error => pending.push(value.payload.ptr_val.cast()),
                _ => {}
            }
        }
    }
    true
}
