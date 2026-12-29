//! Temporary edges for cycles passing through both Rust and the traced heap.
//! A pending evaluator value is represented in a shared word by a private
//! native marker. The extra word following it is invisible to generated code.
use super::{Root, WeakLink, dlisp_gc_malloc};
use crate::value::{DlispValue, ValueType};
use std::ffi::c_void;
use std::sync::Arc;

unsafe extern "C" {
    fn GC_gcollect();
    fn GC_base(ptr: *mut c_void) -> *mut c_void;
    fn GC_call_with_alloc_lock(
        f: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        data: *mut c_void,
    ) -> *mut c_void;
}

#[repr(C)]
struct Marker {
    value: DlispValue,
    edges: *mut c_void,
}

#[derive(Debug)]
pub struct TraceMarker(WeakLink);

impl TraceMarker {
    // Evaluator-only values must be distinguishable from real Lisp nil
    // when a saved callback reads the cell without an evaluator preflight.
    pub const TAG: ValueType = ValueType::NativePtr;

    pub fn allocate() -> (Self, Root) {
        let ptr = dlisp_gc_malloc(size_of::<Marker>()).cast::<Marker>();
        if ptr.is_null() {
            std::alloc::handle_alloc_error(std::alloc::Layout::new::<Marker>());
        }
        unsafe {
            ptr.write(Marker {
                value: DlispValue::new_opaque(Self::TAG, std::ptr::null_mut()),
                edges: std::ptr::null_mut(),
            });
            let root = Root::new(ptr.cast());
            (Self(WeakLink::new(&root)), root)
        }
    }

    pub fn alive(&self) -> bool {
        self.0.is_alive()
    }

    // Use the allocation lock for the entire access through the weak link.
    // The array is scanned, so an external GC alias of the marker keeps the
    // complete evaluator-side graph alive during the trial.
    fn attach(&self, edges: *mut c_void) {
        unsafe extern "C" fn set(data: *mut c_void) -> *mut c_void {
            unsafe {
                let (link, edges) = *data.cast::<(*mut *mut c_void, *mut c_void)>();
                let marker = (*link).cast::<Marker>();
                if !marker.is_null() {
                    (*marker).edges = edges;
                }
            }
            std::ptr::null_mut()
        }
        let mut args = (self.0.link, edges);
        unsafe { GC_call_with_alloc_lock(set, std::ptr::from_mut(&mut args).cast()) };
    }
}

impl Root {
    /// Identity of the Rust pin. Multiple pins can refer to one GC object.
    pub fn pin_id(&self) -> usize {
        self._slot.0
    }

    pub fn pin_owners(&self) -> usize {
        Arc::strong_count(&self._slot)
    }
}

#[inline(never)]
fn attach(marker: &TraceMarker, edges: &[&Root]) {
    if edges.is_empty() {
        return;
    }
    let layout = std::alloc::Layout::array::<*mut DlispValue>(edges.len()).unwrap();
    let array = dlisp_gc_malloc(layout.size()).cast::<*mut DlispValue>();
    if array.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    for (i, edge) in edges.iter().enumerate() {
        unsafe { array.add(i).write(edge.ptr()) };
    }
    marker.attach(array.cast());
}

/// Make internal pins conditional on the markers that reach them. The
/// collector itself accounts for all other GC references (including globals,
/// raw closures inside collections, and aliases held by other threads).
///
/// # Safety
/// Each pin must be exclusively owned by the supplied candidate graph.
/// Targets must be GC allocation bases. The caller must discard inaccessible
/// candidates before any of their pins can be used again.
pub unsafe fn trace_cycles(owners: &[(&TraceMarker, Vec<&Root>)], pins: &[&Root]) {
    if pins.is_empty() || owners.iter().any(|(m, _)| m.0.link.is_null()) {
        return;
    }
    if pins.iter().any(|root| {
        let ptr = root.ptr().cast();
        unsafe { GC_base(ptr) != ptr }
    }) {
        return;
    }
    let trial: Vec<_> = pins
        .iter()
        .map(|root| {
            let link = unsafe { WeakLink::new(root) };
            (root.pin_id() as *mut *mut c_void, link)
        })
        .collect();
    if trial.iter().any(|(_, link)| link.link.is_null()) {
        return;
    }
    for (marker, edges) in owners {
        attach(marker, edges);
    }
    // No allocation, user code or unwinding between suspension and restore.
    // Keep a disappearing link per pin. Even if collections race with the
    // trial, only an object still alive under the GC lock can be promoted.
    unsafe extern "C" fn restore(data: *mut c_void) -> *mut c_void {
        unsafe {
            let trial = &*data.cast::<Vec<(*mut *mut c_void, WeakLink)>>();
            for (pin, weak) in trial {
                pin.write(*weak.link);
            }
        }
        std::ptr::null_mut()
    }
    unsafe {
        for (pin, _) in &trial {
            pin.write(std::ptr::null_mut());
        }
        GC_gcollect();
        GC_call_with_alloc_lock(restore, std::ptr::from_ref(&trial).cast_mut().cast());
    }
    for (marker, _) in owners {
        marker.attach(std::ptr::null_mut());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_in_the_gc_heap_keeps_conditional_edges_alive() {
        let (marker, nil) = TraceMarker::allocate();
        let keeper = unsafe {
            let holder =
                super::dlisp_gc_malloc(size_of::<*mut DlispValue>()).cast::<*mut DlispValue>();
            holder.write(nil.ptr());
            Root::new(holder.cast())
        };
        drop(nil);
        let child = unsafe { Root::new(crate::dlisp_make_int(42)) };
        for _ in 0..3 {
            unsafe { trace_cycles(&[(&marker, vec![&child])], &[&child]) };
            assert!(marker.alive());
            assert_eq!(unsafe { (*child.ptr()).payload.int_val }, 42);
        }
        drop(keeper);
    }
}
