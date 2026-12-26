//! Channels and atoms for concurrent dlisp programs.
//!
//! All state lives in GC-allocated blocks so the queued/referenced
//! `DlispValue` pointers are traced by the conservative collector on every
//! path (interpreter tasks and OS-thread spawned tasks alike).
//!
//! Handles handed to the interpreter are raw addresses, and interpreter
//! environments are invisible to Boehm. Every channel/atom wrapper is
//! therefore also pinned in a process-lifetime registry (itself GC
//! allocated) so a collection triggered elsewhere can never reclaim an
//! object the interpreter still references. Sync primitives are created in
//! bounded numbers by real programs; pinning them is deliberate.
//!
//! Semantics are identical between interpreted and compiled code:
//! - `(send ch v)` returns `true` if delivered, `false` when closed.
//! - `(recv ch)` blocks until a value is available; returns `nil` once the
//!   channel is closed and drained.
//! - `(try-recv ch)` never blocks: the next value or `nil`.
//! - `(close ch)` is idempotent.

use std::sync::{Condvar, Mutex, OnceLock};

use crate::constructors::{dlisp_make_bool, dlisp_make_nil};
use crate::gc::dlisp_gc_malloc;
use crate::value::{DlispValue, ValueType};

/// Process-lifetime registry of channel/atom wrappers.
///
/// The item array is GC allocated, so every stored pointer is traced for as
/// long as the registry array itself is reachable from the static root.
struct HandleRegistry {
    items: *mut *mut DlispValue,
    len: usize,
    cap: usize,
}

unsafe impl Send for HandleRegistry {}

fn registry() -> &'static Mutex<HandleRegistry> {
    static REGISTRY: OnceLock<Mutex<HandleRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        Mutex::new(HandleRegistry {
            items: std::ptr::null_mut(),
            len: 0,
            cap: 0,
        })
    })
}

/// Pins a freshly created channel/atom wrapper so the collector keeps it
/// alive even when only non-scanned memory (interpreter environments, tokio
/// task state) holds its address.
pub(crate) fn pin_handle(wrapper: *mut DlispValue) {
    debug_assert!(!wrapper.is_null());
    let mut reg = registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    unsafe {
        if reg.len == reg.cap {
            let new_cap = if reg.cap == 0 { 16 } else { reg.cap * 2 };
            let new_items = dlisp_gc_malloc(new_cap * std::mem::size_of::<*mut DlispValue>())
                as *mut *mut DlispValue;
            if !reg.items.is_null() {
                std::ptr::copy_nonoverlapping(reg.items, new_items, reg.len);
            }
            reg.items = new_items;
            reg.cap = new_cap;
        }
        *reg.items.add(reg.len) = wrapper;
        reg.len += 1;
    }
}

/// Linked queue node, GC-allocated so `value` stays traced while parked.
#[repr(C)]
struct ChanNode {
    value: *mut DlispValue,
    next: *mut ChanNode,
}

struct ChanState {
    head: *mut ChanNode,
    tail: *mut ChanNode,
    closed: bool,
}

/// GC-allocated channel state. The mutex/condvar are only ever touched by
/// Rust FFI code; compiled programs just pass the opaque wrapper around.
#[repr(C)]
pub struct ChanData {
    state: Mutex<ChanState>,
    not_empty: Condvar,
}

#[repr(C)]
pub struct AtomData {
    value: Mutex<CellState>,
}

struct CellState {
    stored: *mut DlispValue,
    version: i64,
}

fn chan_data(chan: *mut DlispValue) -> Option<&'static ChanData> {
    if chan.is_null() {
        return None;
    }
    let val = unsafe { &*chan };
    if val.type_ != ValueType::Channel {
        return None;
    }
    let data = val.opaque_ptr() as *const ChanData;
    if data.is_null() {
        return None;
    }
    Some(unsafe { &*data })
}

fn atom_data(atom: *mut DlispValue) -> Option<&'static AtomData> {
    if atom.is_null() {
        return None;
    }
    let val = unsafe { &*atom };
    if !matches!(val.type_, ValueType::Atom | ValueType::Ref) {
        return None;
    }
    let data = val.opaque_ptr() as *const AtomData;
    if data.is_null() {
        return None;
    }
    Some(unsafe { &*data })
}

fn wrap(type_: ValueType, state: *mut std::ffi::c_void) -> *mut DlispValue {
    unsafe {
        let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()) as *mut DlispValue;
        *ptr = DlispValue::new_opaque(type_, state);
        ptr
    }
}

/// # Safety
/// Allocates a fresh unbounded channel. Never fails.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_chan_new() -> *mut DlispValue {
    unsafe {
        let data = dlisp_gc_malloc(std::mem::size_of::<ChanData>()) as *mut ChanData;
        *data = ChanData {
            state: Mutex::new(ChanState {
                head: std::ptr::null_mut(),
                tail: std::ptr::null_mut(),
                closed: false,
            }),
            not_empty: Condvar::new(),
        };
        let wrapper = wrap(ValueType::Channel, data as *mut std::ffi::c_void);
        pin_handle(wrapper);
        wrapper
    }
}

/// # Safety
/// `chan` must be a channel `DlispValue` (or null, which yields `false`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_chan_send(
    chan: *mut DlispValue,
    val: *mut DlispValue,
) -> *mut DlispValue {
    let Some(data) = chan_data(chan) else {
        return dlisp_make_bool(false);
    };
    let mut state = match data.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if state.closed {
        return dlisp_make_bool(false);
    }
    unsafe {
        let node = dlisp_gc_malloc(std::mem::size_of::<ChanNode>()) as *mut ChanNode;
        *node = ChanNode {
            value: val,
            next: std::ptr::null_mut(),
        };
        if state.tail.is_null() {
            state.head = node;
        } else {
            (*state.tail).next = node;
        }
        state.tail = node;
    }
    drop(state);
    data.not_empty.notify_one();
    dlisp_make_bool(true)
}

/// Non-blocking receive. Returns the next value, or nil when the queue is
/// empty (whether open or closed).
///
/// # Safety
/// `chan` must be a channel `DlispValue` (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_chan_try_recv(chan: *mut DlispValue) -> *mut DlispValue {
    let Some(data) = chan_data(chan) else {
        return dlisp_make_nil();
    };
    let mut state = match data.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let value = pop_locked(&mut state);
    if value.is_null() {
        dlisp_make_nil()
    } else {
        value
    }
}
/// Blocking receive. A closed and drained channel also returns nil.
///
/// # Safety
/// `chan` must be a channel `DlispValue` (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_chan_recv(chan: *mut DlispValue) -> *mut DlispValue {
    if let Some(request) = crate::http_cancel::current() {
        loop {
            if request.cancelled() {
                return crate::errors::raise_message(crate::http_cancel::CANCELLED);
            }
            if let Some((value, _)) = unsafe {
                poll_inner(
                    chan,
                    crate::http_cancel::STEP.as_millis() as i64,
                    Some(&request),
                )
            } {
                return value;
            }
        }
    }
    unsafe { dlisp_chan_poll(chan, -1, std::ptr::null_mut()) }
}

/// Returns the message and closed flag from a single lock acquisition.
/// Only a timeout on an open, empty channel returns `None`. A delivered nil
/// and a closed, drained channel both return `Some` with a nil value.
/// Negative timeouts wait indefinitely, zero polls without waiting.
///
/// # Safety
/// `chan` must point to a channel value or be null.
pub unsafe fn poll_channel(
    chan: *mut DlispValue,
    timeout_ms: i64,
) -> Option<(*mut DlispValue, bool)> {
    unsafe { poll_inner(chan, timeout_ms, None) }
}

/// Like poll_channel, but cancellation wins before dequeuing a message.
/// # Safety
/// The channel must be null or a valid runtime channel.
pub unsafe fn poll_recv(chan: *mut DlispValue, timeout_ms: i64) -> Option<(*mut DlispValue, bool)> {
    unsafe { poll_inner(chan, timeout_ms, crate::http_cancel::current().as_deref()) }
}

unsafe fn poll_inner(
    chan: *mut DlispValue,
    timeout_ms: i64,
    request: Option<&crate::http_cancel::Request>,
) -> Option<(*mut DlispValue, bool)> {
    let Some(data) = chan_data(chan) else {
        return Some((dlisp_make_nil(), false));
    };
    let deadline = (timeout_ms >= 0)
        .then(|| std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64));
    let mut state = match data.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    loop {
        // Value presence and closed flag are read under one lock hold: no
        // concurrent send can be dropped in favour of a later close.
        if !state.head.is_null() || state.closed {
            if request.is_some_and(|r| r.cancelled()) {
                // Pass the wakeup on to another receiver.
                data.not_empty.notify_one();
                return None;
            }
            let closed = state.closed;
            let value = pop_locked(&mut state);
            drop(state);
            let value = if value.is_null() {
                dlisp_make_nil()
            } else {
                value
            };
            return Some((value, closed));
        }
        // Open and empty: wait for progress or deadline expiry.
        state = match deadline {
            None => match data.not_empty.wait(state) {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            },
            Some(deadline) => {
                let now = std::time::Instant::now();
                if now >= deadline {
                    return None;
                }
                let remaining = deadline.saturating_duration_since(now);
                let (guard, _) = match data.not_empty.wait_timeout(state, remaining) {
                    Ok(result) => result,
                    Err(poisoned) => poisoned.into_inner(),
                };
                guard
            }
        };
    }
}

/// Atomic poll: pops the next value if present and reports the closed flag
/// under one lock acquisition. `timeout_ms` < 0 blocks until a value or
/// close, 0 returns immediately, > 0 waits at most that long.
///
/// # Safety
/// `chan` must be a channel `DlispValue` (or null); `out_closed` must point
/// to writable memory (or be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_chan_poll(
    chan: *mut DlispValue,
    timeout_ms: i64,
    out_closed: *mut i64,
) -> *mut DlispValue {
    let (value, closed) =
        unsafe { poll_channel(chan, timeout_ms) }.unwrap_or_else(|| (dlisp_make_nil(), false));
    if !out_closed.is_null() {
        unsafe { *out_closed = closed as i64 };
    }
    value
}

fn pop_locked(state: &mut ChanState) -> *mut DlispValue {
    if state.head.is_null() {
        return std::ptr::null_mut();
    }
    unsafe {
        let node = state.head;
        let value = (*node).value;
        state.head = (*node).next;
        if state.head.is_null() {
            state.tail = std::ptr::null_mut();
        }
        // Nodes are GC memory: dropping the reference lets the collector
        // reclaim them once unreachable.
        value
    }
}

/// # Safety
/// `chan` must be a channel `DlispValue` (or null). Idempotent.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_chan_close(chan: *mut DlispValue) -> *mut DlispValue {
    let Some(data) = chan_data(chan) else {
        return dlisp_make_nil();
    };
    let mut state = match data.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    state.closed = true;
    drop(state);
    data.not_empty.notify_all();
    dlisp_make_nil()
}

/// # Safety
/// `val` may be any `DlispValue`; it becomes the atom's initial contents.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_atom_new(val: *mut DlispValue) -> *mut DlispValue {
    new_cell(ValueType::Atom, val)
}

fn new_cell(kind: ValueType, val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        let data = dlisp_gc_malloc(std::mem::size_of::<AtomData>()) as *mut AtomData;
        *data = AtomData {
            value: Mutex::new(CellState {
                stored: val,
                version: 0,
            }),
        };
        let wrapper = wrap(kind, data as *mut std::ffi::c_void);
        pin_handle(wrapper);
        wrapper
    }
}

/// # Safety
/// `atom` must be an atom `DlispValue` (or null, which yields nil).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_atom_deref(atom: *mut DlispValue) -> *mut DlispValue {
    let Some(data) = atom_data(atom) else {
        return dlisp_make_nil();
    };
    let value = match data.value.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    value.stored
}

/// # Safety
/// `atom` must be an atom `DlispValue` (or null, which yields nil).
/// Returns the stored value (`val`) on success.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_atom_reset(
    atom: *mut DlispValue,
    val: *mut DlispValue,
) -> *mut DlispValue {
    let Some(data) = atom_data(atom) else {
        return dlisp_make_nil();
    };
    if unsafe { (*atom).type_ } == ValueType::Ref {
        return crate::errors::raise_message("reset! requires an atom as argument 1, got ref");
    }
    let mut slot = match data.value.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    slot.stored = val;
    slot.version = slot.version.wrapping_add(1);
    val
}

/// # Safety
/// `x` may be any `DlispValue`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_channel_p(x: *mut DlispValue) -> *mut DlispValue {
    dlisp_make_bool(!x.is_null() && unsafe { (*x).type_ } == ValueType::Channel)
}

/// # Safety
/// `x` may be any `DlispValue`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_atom_p(x: *mut DlispValue) -> *mut DlispValue {
    dlisp_make_bool(!x.is_null() && unsafe { (*x).type_ } == ValueType::Atom)
}

tokio::task_local! {
    static IN_TRANSACTION: ();
}

/// Install the guard only while the interpreter polls this task. A suspended
/// evaluator must never inhibit another transaction on the same OS thread.
pub async fn in_transaction<F: std::future::Future>(f: F) -> F::Output {
    IN_TRANSACTION.scope((), f).await
}

/// # Safety
/// Same evaluated argument list as dlisp_apply.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_txn_apply(args: *mut DlispValue) -> *mut DlispValue {
    IN_TRANSACTION.sync_scope((), || unsafe { crate::dlisp_apply(args) })
}

type Ptr = *mut DlispValue;

/// # Safety
/// All arguments must be live runtime values. No user code runs while cells
/// are locked. Sorting by identity gives all transactions the same lock order.
pub unsafe fn transaction(name: &str, args: &[Ptr]) -> Result<Ptr, &'static str> {
    unsafe {
        if matches!(name, "txn-snapshot" | "txn-commit!") && IN_TRANSACTION.try_with(|_| ()).is_ok()
        {
            return Err("nested transactions are not supported");
        }
        let (handles, commit) = match (name, args) {
            ("ref", [v]) => return Ok(new_cell(ValueType::Ref, *v)),
            ("ref?", [v]) => return Ok(dlisp_make_bool((**v).type_ == ValueType::Ref)),
            ("ref" | "ref?", _) => return Err("ref and ref? require exactly 1 argument"),
            ("txn-snapshot", [handles]) => (*handles, None),
            ("txn-commit!", [handles, versions, values]) => (*handles, Some((*versions, *values))),
            _ => return Err("expected transaction handles and optionally versions and values"),
        };
        let vector = |v: Ptr| {
            if (*v).type_ == ValueType::Vector {
                Ok(crate::lists::vector_to_vec(v))
            } else {
                Err("transaction requires vectors")
            }
        };
        let refs = vector(handles)?;
        if refs.is_empty() {
            return Err("transaction requires at least one cell");
        }
        let mut cells = Vec::with_capacity(refs.len());
        for (i, &r) in refs.iter().enumerate() {
            if (*r).type_ != ValueType::Ref && !(refs.len() == 1 && (*r).type_ == ValueType::Atom) {
                return Err("transaction requires refs or a single atom");
            }
            cells.push((i, atom_data(r).ok_or("invalid cell")?));
        }
        cells.sort_unstable_by_key(|(_, cell)| *cell as *const AtomData);
        if cells.windows(2).any(|w| std::ptr::eq(w[0].1, w[1].1)) {
            return Err("duplicate transaction cell");
        }
        let updates = if let Some((versions, values)) = commit {
            let versions = vector(versions)?;
            let values = vector(values)?;
            if versions.len() != cells.len()
                || values.len() != cells.len()
                || versions.iter().any(|v| (**v).type_ != ValueType::Int)
            {
                return Err("transaction versions and values must match the cell count");
            }
            Some((versions, values))
        } else {
            None
        };
        let mut locks: Vec<_> = cells
            .iter()
            .map(|(i, cell)| (*i, cell.value.lock().unwrap_or_else(|p| p.into_inner())))
            .collect();
        if let Some((versions, values)) = updates {
            let valid = locks
                .iter()
                .all(|(i, slot)| (*versions[*i]).payload.int_val == slot.version);
            if valid {
                for (i, slot) in &mut locks {
                    slot.stored = values[*i];
                    slot.version = slot.version.wrapping_add(1);
                }
            }
            drop(locks);
            return Ok(dlisp_make_bool(valid));
        }
        // Keep the locks until the snapshot is GC-rooted. A concurrent writer
        // could otherwise drop the last reference to one of the old values.
        locks.sort_unstable_by_key(|(i, _)| *i);
        let versions = crate::dlisp_make_vector(locks.len());
        let values = crate::dlisp_make_vector(locks.len());
        for (_, slot) in &locks {
            crate::dlisp_vector_push(versions, crate::dlisp_make_int(slot.version));
            crate::dlisp_vector_push(values, slot.stored);
        }
        drop(locks);
        Ok(crate::higher_order::build_collection(
            true,
            &[versions, values],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constructors::dlisp_make_int;

    #[test]
    fn channel_roundtrip() {
        unsafe {
            crate::gc::dlisp_gc_init();
            let ch = dlisp_chan_new();
            assert_eq!((*ch).type_, ValueType::Channel);
            let v = dlisp_make_int(42);
            let sent = dlisp_chan_send(ch, v);
            assert!((*sent).payload.bool_val, "send should deliver");
            let got = dlisp_chan_try_recv(ch);
            assert_eq!((*got).type_, ValueType::Int);
            assert_eq!((*got).payload.int_val, 42);
            let empty = dlisp_chan_try_recv(ch);
            assert_eq!((*empty).type_, ValueType::Nil);
        }
    }

    #[test]
    fn poll_distinguishes_timeout_from_nil_and_preserves_the_ffi_closed_flag() {
        unsafe {
            crate::gc::dlisp_gc_init();
            let ch = dlisp_chan_new();
            let mut closed = -1;
            assert!(poll_channel(ch, 0).is_none());
            assert_eq!((*dlisp_chan_poll(ch, 0, &mut closed)).type_, ValueType::Nil);
            assert_eq!(closed, 0);
            let nil = dlisp_make_nil();
            dlisp_chan_send(ch, nil);
            assert_eq!(poll_channel(ch, 0), Some((nil, false)));
            dlisp_chan_send(ch, nil);
            dlisp_chan_close(ch);
            assert_eq!(dlisp_chan_poll(ch, 0, &mut closed), nil);
            assert_eq!(closed, 1);
            assert_eq!((*dlisp_chan_recv(ch)).type_, ValueType::Nil);
        }
    }

    #[test]
    fn cancelled_receiver_leaves_queued_message_for_next_worker() {
        use crate::http_cancel::{Request, Source};
        let (sender, lifetime) = tokio::sync::watch::channel(crate::http_server::Server::new());
        let request = Request::new(Source::Stream(lifetime));
        drop(sender);
        unsafe {
            crate::gc::dlisp_gc_init();
            let ch = dlisp_chan_new();
            let message = dlisp_make_int(42);
            dlisp_chan_send(ch, message);
            assert!(poll_inner(ch, 10, Some(&request)).is_none());
            assert_eq!(poll_channel(ch, 0), Some((message, false)));
        }
    }

    #[test]
    fn atom_roundtrip() {
        unsafe {
            crate::gc::dlisp_gc_init();
            let a = dlisp_atom_new(dlisp_make_int(7));
            assert_eq!((*a).type_, ValueType::Atom);
            let cur = dlisp_atom_deref(a);
            assert_eq!((*cur).payload.int_val, 7);
            let stored = dlisp_atom_reset(a, dlisp_make_int(9));
            assert_eq!((*stored).payload.int_val, 9);
            assert_eq!((*dlisp_atom_deref(a)).payload.int_val, 9);
        }
    }
}
