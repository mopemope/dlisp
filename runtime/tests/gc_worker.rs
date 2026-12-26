// A separate process ensures the first worker initializes Boehm.
use std::sync::atomic::{AtomicBool, Ordering};

unsafe extern "C" {
    fn GC_thread_is_registered() -> std::ffi::c_int;
}

static RELEASED: AtomicBool = AtomicBool::new(false);
struct Probe;

impl Drop for Probe {
    fn drop(&mut self) {
        RELEASED.store(unsafe { GC_thread_is_registered() } == 0, Ordering::SeqCst);
    }
}

thread_local! {
    static PROBE: Probe = const { Probe };
}

#[test]
fn short_lived_initializer_releases_gc_registration() {
    std::thread::spawn(|| {
        // Rust drops TLS in reverse initialization order on this thread.
        PROBE.with(|_| {});
        dlisp_runtime::gc::dlisp_gc_init();
        assert_ne!(unsafe { GC_thread_is_registered() }, 0);
    })
    .join()
    .unwrap();
    assert!(RELEASED.load(Ordering::SeqCst));
    dlisp_runtime::gc::dlisp_gc_malloc(32);
    assert_ne!(unsafe { GC_thread_is_registered() }, 0);
}
