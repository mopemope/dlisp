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
