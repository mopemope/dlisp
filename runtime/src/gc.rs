mod cycles;
pub use cycles::{TraceMarker, trace_cycles};
use std::ffi::{c_int, c_void};

// Boehm GC bindings (Manual FFI)
#[link(name = "gc")]
unsafe extern "C" {
    pub fn GC_init();
    pub fn GC_malloc(size: usize) -> *mut c_void;
    pub fn GC_call_with_stack_base(
        func: extern "C" fn(*mut c_void, arg: *mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> *mut c_void;
    fn GC_is_init_called() -> c_int;
    fn GC_thread_is_registered() -> c_int;
    pub fn GC_allow_register_threads();
    pub fn GC_get_stack_base(stack_base: *mut GC_stack_base) -> c_int;
    pub fn GC_register_my_thread(stack_base: *const GC_stack_base) -> c_int;
    pub fn GC_unregister_my_thread() -> c_int;
}

/// Minimal mirror of Boehm's `struct GC_stack_base`; `mem_base` is its first
/// member on every supported platform.
#[repr(C)]
pub struct GC_stack_base {
    pub mem_base: *mut c_void,
}

static GC_INIT_ONCE: std::sync::Once = std::sync::Once::new();

// Rust test workers and embedding threads may enter the allocator without
// passing through the compiled task launcher. Keep their stacks visible
// across calls, including while a returned value is still in use.
struct Registration;

impl Drop for Registration {
    fn drop(&mut self) {
        unsafe { GC_unregister_my_thread() };
    }
}

thread_local! {
    static REGISTRATION: Option<Registration> = unsafe {
        let mut initialized_here = false;
        GC_INIT_ONCE.call_once(|| {
            initialized_here = GC_is_init_called() == 0;
            GC_init();
            GC_allow_register_threads();
        });
        if GC_thread_is_registered() != 0 {
            // Boehm lets the initializing thread unregister once. It may
            // be a short-lived worker. Leave host registrations alone.
            initialized_here.then(|| Registration)
        } else {
            let mut base = GC_stack_base { mem_base: std::ptr::null_mut() };
            assert_eq!(GC_get_stack_base(&mut base), 0, "cannot locate GC stack base");
            assert_eq!(GC_register_my_thread(&base), 0, "cannot register GC thread");
            Some(Registration)
        }
    };
}

/// Initialize Boehm once and register each calling thread until it exits.
#[unsafe(no_mangle)]
pub extern "C" fn dlisp_gc_init() {
    REGISTRATION.with(|_| {});
}

/// Allocate memory using Boehm GC.
/// The allocated memory will be automatically garbage collected when unreachable.
#[unsafe(no_mangle)]
pub extern "C" fn dlisp_gc_malloc(size: usize) -> *mut c_void {
    // AOT binaries can allocate before any explicit `dlisp_gc_init` call
    // (e.g. when the first collection is triggered by a large allocation).
    // Lazy init keeps the collector on the registered main thread.
    // Idempotent: backed by `GC_INIT_ONCE`.
    dlisp_gc_init();
    unsafe { GC_malloc(size) }
}

/// Copy UTF-8 text into a NUL-terminated buffer owned by the collector.
/// Interior NULs cannot round-trip through the runtime's C string ABI.
pub fn gc_c_string(text: &str) -> Option<*mut std::ffi::c_char> {
    if text.as_bytes().contains(&0) {
        return None;
    }
    let bytes = dlisp_gc_malloc(text.len() + 1).cast::<u8>();
    if bytes.is_null() {
        std::alloc::handle_alloc_error(std::alloc::Layout::array::<u8>(text.len() + 1).unwrap());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), bytes, text.len());
        *bytes.add(text.len()) = 0;
    }
    Some(bytes.cast())
}

#[cfg(test)]
mod tests {
    #[test]
    fn shared_scalars_are_gc_bases_on_every_thread() {
        let one = crate::dlisp_make_int(1) as usize;
        std::thread::spawn(move || unsafe {
            unsafe extern "C" {
                fn GC_base(ptr: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
                fn GC_gcollect();
            }
            let value = crate::dlisp_make_int(1);
            assert_eq!(GC_base(value.cast()), value.cast());
            assert_ne!(super::GC_thread_is_registered(), 0);
            assert_eq!(value as usize, one);
            let pin = super::Root::new(value);
            let weak = super::WeakLink::new(&pin);
            drop(pin);
            GC_gcollect();
            assert!(weak.is_alive());
            assert_eq!(crate::dlisp_make_int(1), value);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn allocation_registers_rust_worker_with_gc() {
        super::dlisp_gc_init();
        std::thread::spawn(|| {
            super::dlisp_gc_malloc(32);
            assert_ne!(unsafe { super::GC_thread_is_registered() }, 0);
        })
        .join()
        .unwrap();
    }
}

// A Rust heap object (including a suspended future) is not scanned by
// Boehm. Keep one traced slot alive until the last Rust owner goes away.
use crate::value::DlispValue;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
unsafe extern "C" {
    fn GC_malloc_uncollectable(size: usize) -> *mut c_void;
    fn GC_free(p: *mut c_void);
    fn GC_malloc_atomic_uncollectable(size: usize) -> *mut c_void;
    fn GC_general_register_disappearing_link(link: *mut *mut c_void, obj: *const c_void) -> c_int;
    fn GC_move_disappearing_link(link: *mut *mut c_void, new_link: *mut *mut c_void) -> c_int;
    fn GC_unregister_disappearing_link(link: *mut *mut c_void) -> c_int;
}

/// Publish a process-lifetime, immutable scalar once per slot. Each value
/// has its own GC base address, as required by the runtime's weak links.
pub(crate) fn shared_scalar(
    slot: &'static std::sync::OnceLock<usize>,
    value: DlispValue,
) -> *mut DlispValue {
    // Register the calling thread even when it only sees cached values.
    dlisp_gc_init();
    *slot.get_or_init(|| {
        assert!(matches!(
            value.type_,
            crate::value::ValueType::Int | crate::value::ValueType::Bool
        ));
        let layout = std::alloc::Layout::new::<DlispValue>();
        unsafe {
            let ptr = GC_malloc_atomic_uncollectable(layout.size()).cast::<DlispValue>();
            if ptr.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            ptr.write(value);
            ptr as usize
        }
    }) as *mut DlispValue
}

/// JIT machine code can retain an absolute slot address after its module
/// is gone. Keep the word mapped as long as the code, and let Boehm trace
/// each value written by generated code (including writes during a call).
pub fn jit_global_slot() -> &'static std::sync::atomic::AtomicPtr<DlispValue> {
    use std::sync::atomic::AtomicPtr;
    dlisp_gc_init();
    let layout = std::alloc::Layout::new::<AtomicPtr<DlispValue>>();
    unsafe {
        let ptr = GC_malloc_uncollectable(layout.size()).cast::<AtomicPtr<DlispValue>>();
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        ptr.write(AtomicPtr::new(std::ptr::null_mut()));
        &*ptr
    }
}

static ROOTS: AtomicUsize = AtomicUsize::new(0);
pub fn root_count() -> usize {
    ROOTS.load(Ordering::Relaxed)
}

#[derive(Debug)]
struct Slot(usize);
impl Drop for Slot {
    fn drop(&mut self) {
        dlisp_gc_init();
        unsafe { GC_free(self.0 as *mut c_void) };
        ROOTS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// An owning reference to a traced value. Identity is the value address,
/// not the address of the separately allocated root slot.
#[derive(Debug, Clone)]
pub struct Root {
    address: usize,
    _slot: Arc<Slot>,
}
impl Root {
    /// # Safety
    /// The pointer must refer to a live Boehm object during construction.
    pub unsafe fn new(value: *mut DlispValue) -> Self {
        dlisp_gc_init();
        unsafe {
            let slot =
                GC_malloc_uncollectable(std::mem::size_of::<usize>()).cast::<*mut DlispValue>();
            if slot.is_null() {
                std::alloc::handle_alloc_error(std::alloc::Layout::new::<usize>());
            }
            slot.write(value);
            ROOTS.fetch_add(1, Ordering::Relaxed);
            Self {
                address: value as usize,
                _slot: Arc::new(Slot(slot as usize)),
            }
        }
    }
    pub fn ptr(&self) -> *mut DlispValue {
        assert!(
            !unsafe { *(self._slot.0 as *const *mut DlispValue) }.is_null(),
            "unreachable GC pin"
        );
        self.address as *mut DlispValue
    }
    pub fn address(&self) -> u64 {
        self.address as u64
    }
}
/// Tracks a particular allocation, even if its address is later reused.
/// Never exposes or promotes the pointer after registration.
#[derive(Debug)]
pub struct WeakLink {
    link: *mut *mut c_void,
    _fallback: Option<Root>,
}

impl WeakLink {
    /// # Safety
    /// The root must point to the beginning of a live GC allocation.
    /// Uncollectable targets such as shared scalars remain alive.
    pub unsafe fn new(root: &Root) -> Self {
        dlisp_gc_init();
        let layout = std::alloc::Layout::new::<*mut c_void>();
        // The collector may clear this word, but must not trace its contents.
        unsafe {
            let link = GC_malloc_atomic_uncollectable(layout.size()).cast::<*mut c_void>();
            if link.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            link.write(root.ptr().cast());
            if GC_general_register_disappearing_link(link, root.ptr().cast()) != 0 {
                // Leak detection mode can disable disappearing links. Keep
                // the allocation alive rather than alias a future allocation.
                GC_free(link.cast());
                return Self {
                    link: std::ptr::null_mut(),
                    _fallback: Some(root.clone()),
                };
            }
            Self {
                link,
                _fallback: None,
            }
        }
    }

    pub fn is_alive(&self) -> bool {
        // Boehm documents moving a link to itself as a registration test.
        // This avoids reading the weak pointer concurrently with collection.
        self.link.is_null() || unsafe { GC_move_disappearing_link(self.link, self.link) == 0 }
    }
}

impl Drop for WeakLink {
    fn drop(&mut self) {
        if !self.link.is_null() {
            dlisp_gc_init();
            unsafe {
                GC_unregister_disappearing_link(self.link);
                GC_free(self.link.cast());
            }
        }
    }
}

impl PartialEq for Root {
    fn eq(&self, other: &Self) -> bool {
        self.address == other.address
    }
}
impl Eq for Root {}
impl PartialOrd for Root {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Root {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.address.cmp(&other.address)
    }
}
impl std::hash::Hash for Root {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.address.hash(h)
    }
}
