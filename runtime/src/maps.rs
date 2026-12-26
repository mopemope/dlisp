use crate::http_cancel::{NativeLoop, native_try};
use std::ffi::CStr;
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::cmp::values_eq;
use crate::constructors::{
    dlisp_make_bool, dlisp_make_cons, dlisp_make_empty_list, dlisp_make_nil,
};
use crate::errors::raise_message;
use crate::gc::dlisp_gc_malloc;
use crate::lists::{list_cell, list_to_vec, vector_to_vec};
use crate::value::{DlispValue, MapData, ValuePayload, ValueType};
use crate::vectors::vector_element;

type Entry = (*mut DlispValue, *mut DlispValue);

/// # Safety
/// The runtime allocator must be initialized on a registered thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_make_map() -> *mut DlispValue {
    unsafe {
        let map_val = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        let map_data = dlisp_gc_malloc(std::mem::size_of::<MapData>()) as *mut MapData;
        *map_data = MapData {
            len: 0,
            cap: 8,
            elements: crate::pages::Pages::new(),
        };
        *map_val = DlispValue {
            type_: ValueType::Map,
            payload: ValuePayload { map_val: map_data },
        };
        map_val
    }
}

// A bounded structural prefix keeps hashing cheap for deeply shared keys.
const KEY_HASH_DEPTH: usize = 12;

unsafe fn key_hash(val: *mut DlispValue, depth: usize) -> u64 {
    if val.is_null() {
        return 0;
    }
    unsafe {
        let mut hasher = DefaultHasher::new();
        let ty = (*val).type_;
        (ty as u32).hash(&mut hasher);
        if depth == 0 {
            return hasher.finish();
        }
        let next = depth - 1;
        match ty {
            ValueType::Int => (*val).payload.int_val.hash(&mut hasher),
            ValueType::Float => (*val).payload.float_val.to_bits().hash(&mut hasher),
            ValueType::Bool => (*val).payload.bool_val.hash(&mut hasher),
            ValueType::String | ValueType::Symbol | ValueType::Keyword => {
                CStr::from_ptr((*val).payload.str_val).hash(&mut hasher);
            }
            ValueType::List => {
                let mut tail = val;
                while let Some((item, rest)) = list_cell(tail) {
                    key_hash(item, next).hash(&mut hasher);
                    tail = rest;
                }
            }
            ValueType::Vector => {
                let data = (*val).payload.vector_val;
                if !data.is_null() {
                    for i in 0..(*data).len {
                        key_hash((*data).data.get(i), next).hash(&mut hasher);
                    }
                }
            }
            ValueType::Map | ValueType::Set => {
                let data = (*val).payload.map_val;
                // Sum entry hashes so equal maps hash alike regardless of insertion order.
                let mut hash = 0u64;
                for (key, value) in map_entries(data) {
                    let mut entry = DefaultHasher::new();
                    key_hash(key, next).hash(&mut entry);
                    key_hash(value, next).hash(&mut entry);
                    hash = hash.wrapping_add(entry.finish());
                }
                hash.hash(&mut hasher);
            }
            ValueType::Error => key_hash((*val).opaque_ptr().cast(), next).hash(&mut hasher),
            ValueType::Task | ValueType::Ref | ValueType::Atom | ValueType::Channel => {
                (*val).opaque_ptr().hash(&mut hasher)
            }
            ValueType::Closure => (*(*val).payload.closure_val).key().hash(&mut hasher),
            ValueType::NativePtr => val.hash(&mut hasher),
            ValueType::Nil => {}
        }
        hasher.finish()
    }
}

/// # Safety
/// Keep the map alive for the lifetime of the iterator.
pub unsafe fn map_entries(data: *const MapData) -> impl Iterator<Item = Entry> {
    let cap = if data.is_null() {
        0
    } else {
        unsafe { (*data).cap }
    };
    (0..cap).filter_map(move |index| unsafe { (*data).elements.get(index) })
}

// Maps keep at least half their slots empty, so a probe always finds a slot.
unsafe fn entry_slot(data: *const MapData, key: *mut DlispValue) -> usize {
    unsafe {
        let cap = (*data).cap;
        let mut index = key_hash(key, KEY_HASH_DEPTH) as usize % cap;
        loop {
            match (*data).elements.get(index) {
                Some((existing, _)) if !values_eq(existing, key, true) => {
                    index = (index + 1) % cap;
                }
                _ => return index,
            }
        }
    }
}

pub(crate) unsafe fn map_lookup(
    data: *const MapData,
    key: *mut DlispValue,
) -> Option<*mut DlispValue> {
    if data.is_null() || unsafe { (*data).len == 0 } {
        return None;
    }
    unsafe {
        (*data)
            .elements
            .get(entry_slot(data, key))
            .map(|(_, value)| value)
    }
}

// Only called on a fresh, unpublished map. Shared maps are never mutated.
pub(crate) unsafe fn insert(data: *mut MapData, key: *mut DlispValue, value: *mut DlispValue) {
    unsafe {
        let mut slot = entry_slot(data, key);
        if (*data).elements.get(slot).is_none() {
            if (*data).len == (*data).cap / 2 {
                let old = *data;
                let cap = old.cap * 2;
                (*data).elements = crate::pages::Pages::new();
                (*data).cap = cap;
                for (old_key, old_value) in map_entries(&old) {
                    let index = entry_slot(data, old_key);
                    (*data).elements.set(index, Some((old_key, old_value)));
                }
                slot = entry_slot(data, key);
            }
            (*data).len += 1;
        }
        (*data).elements.set(slot, Some((key, value)));
    }
}

/// # Safety
/// Each argument must be null or point to a valid runtime value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_map_assoc(
    map_val: *mut DlispValue,
    key: *mut DlispValue,
    val: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let old = match map_val.as_ref().map(|value| value.type_) {
            Some(ValueType::Map) => (*map_val).payload.map_val,
            None | Some(ValueType::Nil) => std::ptr::null_mut(),
            _ => return raise_message("assoc first arg must be a map or nil"),
        };

        let result = dlisp_make_map();
        let data = (*result).payload.map_val;
        if !old.is_null() {
            *data = *old;
        }
        insert(data, key, val);
        result
    }
}

/// # Safety
/// Each argument must be null or point to a valid runtime value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_map_get(
    map_val: *mut DlispValue,
    key: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        if map_val.is_null() || (*map_val).type_ != ValueType::Map {
            return dlisp_make_nil();
        }
        map_lookup((*map_val).payload.map_val, key).unwrap_or_else(crate::constructors::nil_value)
    }
}

unsafe fn map_items(map: *mut DlispValue, keys: bool) -> *mut DlispValue {
    unsafe {
        let data = match map.as_ref().map(|value| value.type_) {
            Some(ValueType::Map) => (*map).payload.map_val,
            None | Some(ValueType::Nil) => return dlisp_make_empty_list(),
            _ => {
                return raise_message(if keys {
                    "keys requires a map argument"
                } else {
                    "vals requires a map argument"
                });
            }
        };
        let mut result = dlisp_make_nil();
        for (key, value) in map_entries(data) {
            result = dlisp_make_cons(if keys { key } else { value }, result);
        }
        if (*result).type_ == ValueType::Nil {
            dlisp_make_empty_list()
        } else {
            result
        }
    }
}

/// Returns the map keys in iteration order.
///
/// # Safety
/// `map` must be null or point to a valid runtime value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_keys(map: *mut DlispValue) -> *mut DlispValue {
    unsafe { map_items(map, true) }
}

/// # Safety
/// `args` must be null or a valid list of runtime values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_vals(args: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let values = list_to_vec(args).unwrap_or_default();
        let [map] = values[..] else {
            return raise_message("vals requires 1 argument");
        };
        map_items(map, false)
    }
}

/// # Safety
/// `args` must be null or a valid list of runtime values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_contains(args: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let values = list_to_vec(args).unwrap_or_default();
        let [collection, key] = values[..] else {
            return raise_message("contains? requires 2 arguments");
        };
        let present = match collection.as_ref().map(|value| value.type_) {
            Some(ValueType::Map | ValueType::Set) => {
                map_lookup((*collection).payload.map_val, key).is_some()
            }
            Some(ValueType::Vector) if !key.is_null() && (*key).type_ == ValueType::Int => {
                vector_element(collection, (*key).payload.int_val).is_some()
            }
            _ => false,
        };
        dlisp_make_bool(present)
    }
}

// Reinsert the rest of the probe cluster to keep lookups valid after deletion.
pub(crate) unsafe fn remove(data: *mut MapData, key: *mut DlispValue) {
    unsafe {
        let mut slot = entry_slot(data, key);
        if (*data).elements.get(slot).is_none() {
            return;
        }
        (*data).elements.set(slot, None);
        (*data).len -= 1;
        slot = (slot + 1) % (*data).cap;
        while let Some((k, v)) = (*data).elements.get(slot) {
            (*data).elements.set(slot, None);
            (*data).len -= 1;
            insert(data, k, v);
            slot = (slot + 1) % (*data).cap;
        }
    }
}

/// # Safety
/// `args` must be null or a valid list of runtime values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_dissoc(args: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let Some((map, keys)) = list_cell(args) else {
            return raise_message("dissoc requires at least 1 argument");
        };
        if map.is_null() || (*map).type_ != ValueType::Map {
            return map;
        }

        let result = dlisp_make_map();
        let data = (*result).payload.map_val;
        *data = *(*map).payload.map_val;
        let mut remaining = keys;
        while let Some((requested, rest)) = list_cell(remaining) {
            remove(data, requested);
            remaining = rest;
        }
        result
    }
}

/// # Safety
/// `args` must be null or a valid list of runtime values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_merge(mut args: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let result = dlisp_make_map();
        let data = (*result).payload.map_val;
        while let Some((arg, rest)) = list_cell(args) {
            match arg.as_ref().map(|value| value.type_) {
                Some(ValueType::Map) => {
                    for (key, value) in map_entries((*arg).payload.map_val) {
                        insert(data, key, value);
                    }
                }
                None | Some(ValueType::Nil) => {}
                _ => return raise_message("merge arguments must be maps or nil"),
            }
            args = rest;
        }
        result
    }
}

/// # Safety
/// `args` must be null or a valid list of runtime values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_select_keys(args: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let values = list_to_vec(args).unwrap_or_default();
        let [map, keys] = values[..] else {
            return raise_message("select-keys requires exactly 2 arguments");
        };
        let source = match map.as_ref().map(|value| value.type_) {
            Some(ValueType::Map) => (*map).payload.map_val,
            None | Some(ValueType::Nil) => return dlisp_make_nil(),
            _ => return raise_message("select-keys first argument must be a map or nil"),
        };
        let selected = match keys.as_ref().map(|value| value.type_) {
            Some(ValueType::Vector) => vector_to_vec(keys),
            Some(ValueType::List) => list_to_vec(keys).unwrap_or_default(),
            None | Some(ValueType::Nil) => Vec::new(),
            _ => return raise_message("select-keys second argument must be a list, vector or nil"),
        };
        let result = dlisp_make_map();
        let data = (*result).payload.map_val;
        for key in selected {
            if let Some(value) = map_lookup(source, key) {
                insert(data, key, value);
            }
        }
        // Keep the collection rooting the selected keys live across insert allocations.
        std::hint::black_box(keys);
        result
    }
}

/// Look up the old value before evaluating the extra arguments to update.
///
/// # Safety
/// Both arguments must be null or valid runtime values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_update_get(
    map: *mut DlispValue,
    key: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        if !map.is_null() && !matches!((*map).type_, ValueType::Map | ValueType::Nil) {
            return raise_message("update first argument must be a map or nil");
        }
        dlisp_map_get(map, key)
    }
}

/// # Safety
/// Both arguments must be null or valid runtime values. Legacy callbacks
/// must use the unary ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_map_keys(
    func: *mut DlispValue,
    map: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { transform_map(func, map, true) }
}

/// # Safety
/// Both arguments must be null or valid runtime values. Legacy callbacks
/// must use the unary ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_map_vals(
    func: *mut DlispValue,
    map: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { transform_map(func, map, false) }
}

unsafe fn transform_map(
    func: *mut DlispValue,
    map: *mut DlispValue,
    keys: bool,
) -> *mut DlispValue {
    unsafe {
        let data = match map.as_ref().map(|v| v.type_) {
            None | Some(ValueType::Nil) => return dlisp_make_nil(),
            Some(ValueType::Map) => (*map).payload.map_val,
            _ => {
                let name = if keys { "map-keys" } else { "map-vals" };
                return raise_message(&format!(
                    "{name} expects a map as the second argument, got: {}",
                    crate::print::format_lisp_value(map)
                ));
            }
        };
        let result = dlisp_make_map();
        let mut ticks = NativeLoop::default();
        for (key, val) in map_entries(data) {
            native_try!(ticks.step());
            let arg = if keys { key } else { val };
            let out = crate::higher_order::call_callback(func, &[arg]);
            if out == crate::dlisp_throw_sentinel() {
                return out;
            }
            let (k, v) = if keys { (out, val) } else { (key, out) };
            insert((*result).payload.map_val, k, v);
        }
        // Keep the original keys and values traced across allocating callbacks.
        std::hint::black_box(map);
        result
    }
}

pub(crate) unsafe fn update_set(
    base: *mut DlispValue,
    items: &[*mut DlispValue],
    delete: bool,
) -> *mut DlispValue {
    unsafe {
        let result = dlisp_make_map();
        (*result).type_ = ValueType::Set;
        let data = (*result).payload.map_val;
        if !base.is_null() {
            *data = *(*base).payload.map_val;
        }
        for &key in items {
            if delete {
                remove(data, key)
            } else {
                insert(data, key, key)
            }
        }
        result
    }
}
