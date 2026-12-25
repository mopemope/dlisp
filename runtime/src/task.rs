use std::ffi::c_void;

use tokio::runtime::Runtime;

use crate::constructors::dlisp_make_int;
use crate::gc::{
    GC_call_with_stack_base, GC_get_stack_base, GC_register_my_thread, GC_stack_base,
    GC_unregister_my_thread, dlisp_gc_init,
};
use crate::value::{DlispValue, ValueType};

const GC_SUCCESS: i32 = 0;

/// Runs `f` on a GC-registered thread.
///
/// Compiled programs allocate from worker threads (tokio blocking pool);
/// Boehm aborts with "Collecting from unknown thread" if such a thread
/// triggers a collection without being registered. Registration is
/// per-thread and must be undone before the pooled thread exits.
pub fn with_gc_registered<T>(f: impl FnOnce() -> T) -> T {
    dlisp_gc_init();
    unsafe {
        let mut stack_base = GC_stack_base {
            mem_base: std::ptr::null_mut(),
        };
        let registered = GC_get_stack_base(&mut stack_base) == GC_SUCCESS
            && GC_register_my_thread(&stack_base) == GC_SUCCESS;
        let out = f();
        if registered {
            GC_unregister_my_thread();
        }
        out
    }
}

// Wrapper callbacks for GC_call_with_stack_base

extern "C" fn run_user_main_wrapper(_sb: *mut c_void, arg: *mut c_void) -> *mut c_void {
    unsafe {
        // arg is user_main_ptr cast to void*
        // transmute back to fn
        let user_main_ptr: extern "C" fn(*mut c_void) -> i64 = std::mem::transmute(arg);
        user_main_ptr(std::ptr::null_mut());
        // An uncaught `throw` escaping the user main returns the sentinel
        // and leaves the thrown value pending. Report it and fail the
        // process so compiled programs surface errors like the interpreter
        // does (which prints "Error in main:" and exits 1).
        if crate::errors::dlisp_thrown_pending() != 0 {
            let location = crate::errors::take_location();
            let thrown = crate::errors::dlisp_take_thrown();
            let message = crate::print::format_lisp_value(thrown);
            if std::env::var_os("DLISP_DIAGNOSTICS").is_some_and(|v| v == "json") {
                let site = location.as_ref();
                eprintln!(
                    "{}",
                    serde_json::json!({"version":1,"file":site.map(|s|&s.file),"diagnostics":[{
                        "code":"runtime_error","phase":"aot","message":message,
                        "line":site.map(|s|s.line),"column":site.map(|s|s.column),
                        "byte_start":site.map(|s|s.start),"byte_end":site.map(|s|s.end)
                    }]})
                );
            } else if let Some(site) = location {
                let file = crate::errors::escape_controls(&site.file, false);
                let message = crate::errors::escape_controls(&message, false);
                eprintln!(
                    "{file}:{}:{}: Error in main: {message}",
                    site.line, site.column
                );
            } else {
                eprintln!("Error in main: {message}");
            }
            std::process::exit(1);
        }
        std::ptr::null_mut()
    }
}

extern "C" fn run_closure_wrapper(_sb: *mut c_void, arg: *mut c_void) -> *mut c_void {
    unsafe {
        let closure_ptr = arg as *mut Closure;
        let closure = &*closure_ptr;
        (closure.func)(closure.env);
        // An uncaught `throw` inside a spawned task returns the sentinel and
        // leaves the thrown value pending on this pooled thread's
        // thread-local state. Clear it so later tasks on the same thread
        // never observe a stale pending error.
        let thrown = crate::errors::dlisp_take_thrown();
        if !thrown.is_null() {
            eprintln!("Uncaught throw in spawned task");
        }
        std::ptr::null_mut()
    }
}

/// # Safety
/// This function is unsafe because it executes an arbitrary function pointer.
/// The caller must ensure that `user_main_ptr` is a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_main(user_main_ptr: extern "C" fn(*mut c_void) -> i64) {
    crate::sys::init_script_args(std::env::args_os().skip(1));
    // Initialize GC
    dlisp_gc_init();

    let rt = Runtime::new().unwrap();
    rt.block_on(async {
        // Run the user's main function
        // Pass NULL as env
        let handle = tokio::task::spawn_blocking(move || {
            with_gc_registered(|| unsafe {
                GC_call_with_stack_base(run_user_main_wrapper, user_main_ptr as *mut c_void);
            });
        });

        handle.await.unwrap();
    });
}

#[repr(C)]
pub struct Closure {
    pub func: extern "C" fn(*mut c_void) -> i64,
    pub env: *mut c_void,
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `closure_ptr` points to a valid closure `DlispValue`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_spawn(closure_ptr: *mut DlispValue) {
    if closure_ptr.is_null() {
        eprintln!("Type Error: spawn requires a closure");
        std::process::abort();
    }

    let closure_data_ptr = unsafe {
        if (*closure_ptr).type_ != ValueType::Closure {
            eprintln!("Type Error: spawn requires a closure");
            std::process::abort();
        }

        let inner = (*closure_ptr).payload.closure_val;
        if inner.is_null() {
            eprintln!("Runtime Error: closure data is null");
            std::process::abort();
        }

        inner
    };
    let closure_data = unsafe { &*closure_data_ptr };

    // Pin the closure wrapper and its data block for process lifetime:
    // between this call and the blocking thread's first GC registration,
    // only non-scanned memory (tokio task state holding the addresses as
    // usize values) mentions them, so the collector could reclaim them in
    // that window. Same trade-off as channel/atom pinning: closures spawned
    // in unbounded loops grow the registry.
    crate::concurrency::pin_handle(closure_ptr);
    // The registry only needs the address rooted; the closure record is a
    // GC block of its own shape, so cast it to the registry's element type.
    crate::concurrency::pin_handle(closure_data_ptr.cast::<DlispValue>());

    let (func_ptr_val, env_ptr_val) = if crate::builtin_values::name(closure_data).is_some() {
        (
            call_spawned_builtin as *const () as usize,
            closure_ptr as usize,
        )
    } else {
        (closure_data.func_ptr as usize, closure_data.env as usize)
    };

    tokio::task::spawn_blocking(crate::http_cancel::spawned_worker(move || {
        let func: extern "C" fn(*mut c_void) -> i64 = unsafe { std::mem::transmute(func_ptr_val) };
        let env = env_ptr_val as *mut c_void;

        // Construct a temporary closure on stack to pass to wrapper
        let local_closure = Closure { func, env };
        let local_closure_ptr = &local_closure as *const _ as *mut c_void;

        with_gc_registered(|| unsafe {
            let _res = GC_call_with_stack_base(run_closure_wrapper, local_closure_ptr);
        });
    }));
}

extern "C" fn call_spawned_builtin(closure: *mut c_void) -> i64 {
    unsafe { crate::dlisp_call_closure(closure.cast(), std::ptr::null_mut(), 0) as i64 }
}

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `val` points to a valid `DlispValue` struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_sleep(val: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if (*val).type_ != ValueType::Int {
            eprintln!("Type Error: sleep requires integer");
            std::process::abort();
        }
        let ms = (*val).payload.int_val as u64;
        let delay = std::time::Duration::from_millis(ms);
        if let Some(request) = crate::http_cancel::current() {
            if request.wait(delay) {
                return crate::errors::raise_message(crate::http_cancel::CANCELLED);
            }
        } else {
            std::thread::sleep(delay);
        }
        dlisp_make_int(0) // return nil
    }
}

/// Invoke the current main binding only for user functions, as in the CLI.
///
/// # Safety
/// `value` must be null or point to a valid runtime value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_call_user_main(value: *mut DlispValue) -> *mut DlispValue {
    unsafe {
        if let Some(v) = value.as_ref()
            && v.type_ == ValueType::Closure
            && let Some(closure) = v.payload.closure_val.as_ref()
            && crate::builtin_values::name(closure).is_none()
        {
            return crate::dlisp_call_closure(value, crate::dlisp_make_nil(), 0);
        }
        crate::dlisp_make_nil()
    }
}
