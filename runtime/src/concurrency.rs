//! Channels and atoms for concurrent dlisp programs.
//!
//! All state lives in GC-allocated blocks so the queued/referenced
//! `DlispValue` pointers are traced by the conservative collector on every
//! path (interpreter tasks and OS-thread spawned tasks alike).
//!
//! Runtime values are traced on registered stacks and through GC objects.
//! The evaluator and queued workers use gc::Root while holding pointers
//! outside those scanned regions.
//! Semantics are identical between interpreted and compiled code:
//! - `(send ch v)` returns `true` if delivered, `false` when closed.
//! - `(recv ch)` blocks until a value is available; returns `nil` once the
//!   channel is closed and drained.
//! - `(try-recv ch)` never blocks: the next value or `nil`.
//! - `(close ch)` is idempotent.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

use crate::constructors::{dlisp_make_bool, dlisp_make_nil};
use crate::gc::dlisp_gc_malloc;
use crate::value::{DlispValue, ValueType};

/// Linked queue node, GC-allocated so `value` stays traced while parked.
#[repr(C)]
struct ChanNode {
    value: *mut DlispValue,
    next: *mut ChanNode,
}

struct ChanState {
    head: *mut ChanNode,
    tail: *mut ChanNode,
    count: i64,
    capacity: Option<i64>,
    closed: bool,
}

/// GC-allocated channel state. The mutex/condvar are only ever touched by
/// Rust FFI code; compiled programs just pass the opaque wrapper around.
#[repr(C)]
pub struct ChanData {
    state: Mutex<ChanState>,
    not_empty: Condvar,
    not_full: Condvar,
    readable: Notify,
    writable: Notify,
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
    new_channel(None)
}

fn new_channel(capacity: Option<i64>) -> Ptr {
    unsafe {
        let data = dlisp_gc_malloc(std::mem::size_of::<ChanData>()) as *mut ChanData;
        *data = ChanData {
            state: Mutex::new(ChanState {
                head: std::ptr::null_mut(),
                tail: std::ptr::null_mut(),
                count: 0,
                capacity,
                closed: false,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            readable: Notify::new(),
            writable: Notify::new(),
        };
        wrap(ValueType::Channel, data as *mut std::ffi::c_void)
    }
}

/// # Safety
/// `chan` must be a channel `DlispValue` (or null, which yields `false`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_chan_send(
    chan: *mut DlispValue,
    val: *mut DlispValue,
) -> *mut DlispValue {
    if chan.is_null() {
        return dlisp_make_bool(false);
    }
    unsafe { channel_op("send", &[chan, val]) }
}

// A select snapshots the generation before scanning. A send or close on
// any channel between the scan and the wait will prevent a lost wakeup.
// Never hold this lock while acquiring a channel lock.
static GENERATION: Mutex<u64> = Mutex::new(0);
static SELECT_READY: Condvar = Condvar::new();
static ASYNC_SELECT: Notify = Notify::const_new();
static SELECTORS: AtomicUsize = AtomicUsize::new(0);

struct Subscription;
impl Subscription {
    fn start() -> Self {
        SELECTORS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}
impl Drop for Subscription {
    fn drop(&mut self) {
        SELECTORS.fetch_sub(1, Ordering::SeqCst);
    }
}

fn wake_selectors() {
    // Ordinary channel traffic needs no shared lock in the absence of select.
    if SELECTORS.load(Ordering::SeqCst) == 0 {
        return;
    }
    let mut generation = GENERATION.lock().unwrap_or_else(|p| p.into_inner());
    *generation = generation.wrapping_add(1);
    drop(generation);
    SELECT_READY.notify_all();
    ASYNC_SELECT.notify_waiters();
}

fn send_once(
    data: &ChanData,
    val: Ptr,
    wait: Duration,
    deadline: Option<Instant>,
) -> Result<Option<bool>, String> {
    let mut state = data.state.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(capacity) = state.capacity {
        crate::http_cancel::check()?;
        if state.count == capacity && !state.closed && !wait.is_zero() {
            (state, _) = data
                .not_full
                .wait_timeout_while(state, wait, |s| !s.closed && s.count == capacity)
                .unwrap_or_else(|p| p.into_inner());
            if let Err(err) = crate::http_cancel::check() {
                data.not_full.notify_one();
                return Err(err);
            }
        }
        if !state.closed && state.count == capacity {
            return Ok(None);
        }
    }
    if expired(deadline) {
        data.not_full.notify_one();
        return Ok(None);
    }
    if state.closed {
        return Ok(Some(false));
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
    state.count += 1;
    drop(state);
    data.not_empty.notify_one();
    data.readable.notify_waiters();
    wake_selectors();
    Ok(Some(true))
}

fn status(text: &'static std::ffi::CStr) -> Ptr {
    unsafe { crate::dlisp_make_keyword(text.as_ptr().cast_mut()) }
}

fn read_result(index: Option<usize>, message: Option<Ptr>) -> Ptr {
    let kind = status(if message.is_some() {
        c"value"
    } else {
        c"closed"
    });
    let value = message.unwrap_or_else(crate::constructors::nil_value);
    unsafe {
        match index {
            Some(i) => crate::higher_order::build_collection(
                true,
                &[kind, crate::dlisp_make_int(i as i64), value],
            ),
            None => crate::higher_order::build_collection(true, &[kind, value]),
        }
    }
}

fn timeout_result(name: &str) -> Ptr {
    if name == "try-send" {
        return status(c"full");
    }
    let timeout = status(c"timeout");
    let nil = dlisp_make_nil();
    unsafe {
        match name {
            "select" => crate::higher_order::build_collection(true, &[timeout, nil, nil]),
            "recv-timeout" => crate::higher_order::build_collection(true, &[timeout, nil]),
            _ => timeout,
        }
    }
}

fn integer(value: Ptr) -> Option<i64> {
    unsafe {
        (!value.is_null() && (*value).type_ == ValueType::Int).then(|| (*value).payload.int_val)
    }
}

fn handle_error(name: &str, value: Ptr) -> String {
    let actual = match unsafe { value.as_ref() }.map(|v| v.type_) {
        Some(ValueType::Bool) => "boolean".to_string(),
        Some(ValueType::Error | ValueType::Closure) => "value".to_string(),
        _ => unsafe { crate::print::format_lisp_value(crate::dlisp_type_of(value)) },
    };
    let kind = if matches!(name, "reset!" | "deref") {
        "an atom"
    } else {
        "a channel"
    };
    format!("{name} requires {kind} as argument 1, got {actual}")
}

fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

fn select_once(
    vector: Ptr,
    wait: Duration,
    deadline: Option<Instant>,
) -> Result<Option<Ptr>, String> {
    const INVALID: &str = "select requires a non-empty vector of channels";
    if vector.is_null() || unsafe { (*vector).type_ } != ValueType::Vector {
        return Err(INVALID.into());
    }
    // Validate every entry before destructively receiving from any of them.
    let mut channels = Vec::new();
    unsafe {
        crate::lists::visit_sequence(
            vector,
            &mut crate::http_cancel::NativeLoop::default(),
            |ch, _| {
                channels.push(chan_data(ch).ok_or(INVALID)?);
                Ok(())
            },
        )?;
    }
    if channels.is_empty() {
        return Err(INVALID.into());
    }
    let request = crate::http_cancel::current();
    let scan = || -> Result<Option<Ptr>, String> {
        let mut ticks = crate::http_cancel::NativeLoop::default();
        for (i, &data) in channels.iter().enumerate() {
            ticks.step()?;
            if expired(deadline) {
                return Ok(None);
            }
            if let Some((value, _)) =
                receive(data, Some(Duration::ZERO), request.as_deref(), deadline)
            {
                return Ok(Some(read_result(Some(i), value)));
            }
        }
        Ok(None)
    };
    if wait.is_zero() {
        return scan();
    }
    // Subscribe before scanning. A sender either sees the subscription or
    // completed its state change before our acquisition of the channel lock.
    let _subscription = Subscription::start();
    let generation = *GENERATION.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(value) = scan()? {
        return Ok(Some(value));
    }
    let guard = GENERATION.lock().unwrap_or_else(|p| p.into_inner());
    let wait = deadline.map_or(wait, |d| {
        wait.min(d.saturating_duration_since(Instant::now()))
    });
    drop(
        SELECT_READY
            .wait_timeout_while(guard, wait, |g| *g == generation)
            .unwrap_or_else(|p| p.into_inner()),
    );
    crate::http_cancel::check()?;
    scan()
}

/// Perform at most one wait, yielding None when the caller should retry.
/// Reuse the original start time after yielding to a local task.
///
/// # Safety
/// The caller must keep all evaluated arguments live through the call.
pub unsafe fn poll_channel_op(
    name: &str,
    args: &[Ptr],
    started: Option<Instant>,
    cooperative: bool,
) -> Result<Option<Ptr>, String> {
    let timeout = match (name, args) {
        ("chan", []) => return Ok(Some(new_channel(None))),
        ("chan", [cap]) => {
            let cap = integer(*cap)
                .filter(|&n| n > 0)
                .ok_or("chan requires a positive integer capacity")?;
            return Ok(Some(new_channel(Some(cap))));
        }
        ("chan", _) => return Err("chan requires zero or one argument".into()),
        ("chan-count" | "recv", [_]) | ("send", [_, _]) => None,
        ("try-send", [_, _]) => Some(Duration::ZERO),
        ("send-timeout", [_, _, ms]) | ("recv-timeout" | "select", [_, ms]) => {
            let ms = integer(*ms)
                .filter(|&n| n >= 0)
                .ok_or_else(|| format!("{name} requires a non-negative integer timeout"))?;
            Some(Duration::from_millis(ms as u64))
        }
        ("send" | "try-send", _) => {
            return Err(format!(
                "{name} requires exactly 2 arguments (channel value)"
            ));
        }
        ("chan-count", _) => return Err("chan-count requires exactly 1 argument (channel)".into()),
        ("send-timeout", _) => {
            return Err("send-timeout requires exactly 3 arguments (channel value ms)".into());
        }
        ("recv-timeout", _) => {
            return Err("recv-timeout requires exactly 2 arguments (channel ms)".into());
        }
        ("select", _) => return Err("select requires exactly 2 arguments (channels ms)".into()),
        _ => return Err(format!("unknown channel operation: {name}")),
    };
    let begin = started.unwrap_or_else(Instant::now);
    let step = if cooperative {
        Duration::ZERO
    } else {
        crate::http_cancel::STEP
    };
    if name != "send" && name != "chan-count" {
        crate::http_cancel::check()?;
    }
    let remaining = || timeout.map(|d| d.saturating_sub(begin.elapsed()));
    if started.is_some() && remaining() == Some(Duration::ZERO) {
        return Ok(Some(timeout_result(name)));
    }
    // Zero means one nonblocking attempt, even on a large channel set.
    let deadline = timeout
        .filter(|d| !d.is_zero())
        .and_then(|d| begin.checked_add(d));
    let wait = remaining().unwrap_or(step).min(step);
    let first = args[0];
    let result = if name == "select" {
        select_once(first, wait, deadline)?
    } else {
        let data = chan_data(first).ok_or_else(|| handle_error(name, first))?;
        match name {
            "chan-count" => {
                let count = data.state.lock().unwrap_or_else(|p| p.into_inner()).count;
                Some(crate::dlisp_make_int(count))
            }
            "recv" => receive(
                data,
                Some(wait),
                crate::http_cancel::current().as_deref(),
                None,
            )
            .map(|(value, _)| value.unwrap_or_else(crate::constructors::nil_value)),
            "recv-timeout" => receive(
                data,
                Some(wait),
                crate::http_cancel::current().as_deref(),
                deadline,
            )
            .map(|(value, _)| read_result(None, value)),
            _ => send_once(data, args[1], wait, deadline)?.map(|sent| {
                if name == "send" {
                    dlisp_make_bool(sent)
                } else {
                    status(if sent { c"sent" } else { c"closed" })
                }
            }),
        }
    };
    if result.is_none() {
        crate::http_cancel::check()?;
        if remaining() == Some(Duration::ZERO) {
            return Ok(Some(timeout_result(name)));
        }
    }
    Ok(result)
}

/// Wait for channel readiness without blocking the local executor.
///
/// # Safety
/// Keep all arguments rooted until the future completes or is dropped.
pub async unsafe fn channel_op_async(name: &str, args: &[Ptr]) -> Result<Ptr, String> {
    let begin = Instant::now();
    // Validate and take the uncontended path before registering. This is
    // also the only attempt for zero timeouts and nonblocking operations.
    if let Some(value) = unsafe { poll_channel_op(name, args, None, true)? } {
        return Ok(value);
    }
    let _subscription = (name == "select").then(Subscription::start);
    let change = match name {
        "select" => &ASYNC_SELECT,
        "recv" | "recv-timeout" => &chan_data(args[0]).unwrap().readable,
        "send" | "send-timeout" => &chan_data(args[0]).unwrap().writable,
        _ => unreachable!("only blocking operations can return pending"),
    };
    let timeout = match name {
        "send" | "recv" => None,
        _ => Some(Duration::from_millis(
            integer(*args.last().unwrap()).unwrap() as u64,
        )),
    };
    wait_until_ready(change, begin, timeout, || unsafe {
        poll_channel_op(name, args, Some(begin), true)
    })
    .await
}

async fn wait_until_ready(
    change: &Notify,
    begin: Instant,
    timeout: Option<Duration>,
    mut attempt: impl FnMut() -> Result<Option<Ptr>, String>,
) -> Result<Ptr, String> {
    let mut retried = false;
    loop {
        // notify_waiters records changes even before the first poll of
        // Notified. A concurrent send, receive or close cannot be lost.
        let notified = change.notified();
        if let Some(value) = attempt()? {
            return Ok(value);
        }
        let remaining = timeout.map(|t| t.saturating_sub(begin.elapsed()));
        crate::http_cancel::wait_for_change(notified, remaining).await?;
        // Unrelated sends can notify a select during every scan. Even a
        // succession of immediately ready notifications must let local
        // producers run. The first wake still gets an immediate retry.
        if retried {
            tokio::task::yield_now().await;
        }
        retried = true;
    }
}

/// Blocking dispatch for compiled code.
///
/// # Safety
/// All arguments must be live runtime values for the duration of the call.
pub unsafe fn channel_op(name: &str, args: &[Ptr]) -> Ptr {
    let begin = Instant::now();
    let mut started = None;
    loop {
        match unsafe { poll_channel_op(name, args, started, false) } {
            Ok(Some(result)) => return result,
            Ok(None) => started = Some(begin),
            Err(err) => return crate::errors::raise_message(&err),
        }
    }
}

/// Non-blocking receive. Returns the next value, or nil when the queue is
/// empty (whether open or closed).
///
/// # Safety
/// `chan` must be a channel `DlispValue` (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_chan_try_recv(chan: *mut DlispValue) -> *mut DlispValue {
    if !chan.is_null() && chan_data(chan).is_none() {
        return crate::errors::raise_message(&handle_error("try-recv", chan));
    }
    unsafe { dlisp_chan_poll(chan, 0, std::ptr::null_mut()) }
}

/// Blocking receive. A closed and drained channel also returns nil.
///
/// # Safety
/// `chan` must be a channel `DlispValue` (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_chan_recv(chan: *mut DlispValue) -> *mut DlispValue {
    if !chan.is_null() && chan_data(chan).is_none() {
        return crate::errors::raise_message(&handle_error("recv", chan));
    }
    if let Some(request) = crate::http_cancel::current() {
        loop {
            if let Err(error) = crate::http_cancel::check() {
                return crate::errors::raise_message(&error);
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
    let wait = (timeout_ms >= 0).then(|| Duration::from_millis(timeout_ms as u64));
    receive(data, wait, request, None)
        .map(|(value, closed)| (value.unwrap_or_else(crate::constructors::nil_value), closed))
}

// A drained channel has no message. A queued nil is a real message even
// when close has already been called. Preserve both facts under one lock.
fn receive(
    data: &ChanData,
    wait: Option<Duration>,
    request: Option<&crate::http_cancel::Request>,
    deadline: Option<Instant>,
) -> Option<(Option<Ptr>, bool)> {
    let mut state = data.state.lock().unwrap_or_else(|p| p.into_inner());
    let empty = |s: &mut ChanState| !s.closed && s.head.is_null();
    if empty(&mut state) {
        state = match wait {
            None => data
                .not_empty
                .wait_while(state, empty)
                .unwrap_or_else(|p| p.into_inner()),
            Some(duration) if duration.is_zero() => return None,
            Some(duration) => {
                data.not_empty
                    .wait_timeout_while(state, duration, empty)
                    .unwrap_or_else(|p| p.into_inner())
                    .0
            }
        };
        if empty(&mut state) {
            return None;
        }
    }
    if request.is_some_and(|r| r.cancelled()) || expired(deadline) {
        data.not_empty.notify_one();
        return None;
    }
    let closed = state.closed;
    if state.head.is_null() {
        return Some((None, closed));
    }
    let value = pop_locked(&mut state);
    let bounded = state.capacity.is_some();
    drop(state);
    if bounded {
        data.not_full.notify_one();
        data.writable.notify_waiters();
    }
    Some((Some(value), closed))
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
        state.count -= 1;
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
    if !chan.is_null() && chan_data(chan).is_none() {
        return crate::errors::raise_message(&handle_error("close", chan));
    }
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
    data.not_full.notify_all();
    data.readable.notify_waiters();
    data.writable.notify_waiters();
    wake_selectors();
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
        wrap(kind, data as *mut std::ffi::c_void)
    }
}

/// # Safety
/// `atom` must be null (which yields nil) or point to a live runtime value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_atom_deref(atom: *mut DlispValue) -> *mut DlispValue {
    if atom.is_null() {
        return dlisp_make_nil();
    }
    let Some(data) = atom_data(atom) else {
        return crate::errors::raise_message(&handle_error("deref", atom));
    };
    let value = match data.value.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    value.stored
}

/// # Safety
/// `atom` must be null (which yields nil) or point to a live runtime value.
/// Returns the stored value (`val`) on success.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_atom_reset(
    atom: *mut DlispValue,
    val: *mut DlispValue,
) -> *mut DlispValue {
    if atom.is_null() {
        return dlisp_make_nil();
    }
    let Some(data) = atom_data(atom) else {
        return crate::errors::raise_message(&handle_error("reset!", atom));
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

    #[tokio::test]
    async fn unrelated_notifications_cannot_monopolize_the_executor() {
        // Simulate an unrelated channel changing during every select scan.
        let signal = Notify::new();
        let mut scans = 0;
        let mut wait = std::pin::pin!(wait_until_ready(&signal, Instant::now(), None, || {
            scans += 1;
            signal.notify_waiters();
            Ok((scans == 32).then_some(std::ptr::null_mut()))
        }));
        assert!(futures::poll!(wait.as_mut()).is_pending());
        wait.await.unwrap();
    }

    #[test]
    fn expired_select_does_not_consume_a_late_value() {
        unsafe {
            crate::gc::dlisp_gc_init();
            let ch = dlisp_chan_new();
            let channels = crate::higher_order::build_collection(true, &[ch]);
            let deadline = Instant::now();
            let value = dlisp_make_int(42);
            dlisp_chan_send(ch, value);
            assert_eq!(
                select_once(channels, Duration::ZERO, Some(deadline)),
                Ok(None)
            );
            assert_eq!(poll_channel(ch, 0), Some((value, false)));
        }
    }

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
    fn cancellation_preserves_capacity_and_messages_across_waits() {
        use crate::http_cancel::{self, Request, Source};
        let (sender, lifetime) = tokio::sync::watch::channel(crate::http_server::Server::new());
        let request = Request::new(Source::Stream(lifetime));
        unsafe {
            crate::gc::dlisp_gc_init();
            let ch = new_channel(Some(1));
            let value = dlisp_make_int(42);
            let timeout = dlisp_make_int(1000);
            let channels = crate::higher_order::build_collection(true, &[ch]);
            http_cancel::enter(-101, -101, request);
            let start = Instant::now();
            assert_eq!(
                poll_channel_op("select", &[channels, timeout], None, true),
                Ok(None)
            );
            dlisp_chan_send(ch, value);
            assert_eq!(poll_channel_op("send", &[ch, value], None, true), Ok(None));
            drop(sender);
            assert!(poll_channel_op("select", &[channels, timeout], Some(start), true).is_err());
            assert!(poll_channel_op("recv-timeout", &[ch, timeout], Some(start), true).is_err());
            assert_eq!(poll_channel(ch, 0), Some((value, false)));
            assert!(poll_channel_op("send", &[ch, value], Some(start), true).is_err());
            assert_eq!(poll_channel(ch, 0), None);
            http_cancel::leave(-101);
        }
    }

    #[test]
    fn atom_roundtrip() {
        unsafe {
            crate::gc::dlisp_gc_init();
            let a = dlisp_atom_new(dlisp_make_int(7));
            let null = std::ptr::null_mut();
            assert_eq!((*dlisp_atom_deref(null)).type_, ValueType::Nil);
            assert_eq!((*dlisp_atom_reset(null, a)).type_, ValueType::Nil);
            assert_eq!((*a).type_, ValueType::Atom);
            let cur = dlisp_atom_deref(a);
            assert_eq!((*cur).payload.int_val, 7);
            let stored = dlisp_atom_reset(a, dlisp_make_int(9));
            assert_eq!((*stored).payload.int_val, 9);
            assert_eq!((*dlisp_atom_deref(a)).payload.int_val, 9);
        }
    }
}
