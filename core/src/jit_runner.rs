use crate::ast::Value;
use crate::builtins::TRACKED_COMPILED_BUILTINS;
use crate::builtins::json;
use dlisp_runtime::gc::gc_c_string;
use dlisp_runtime::value::{DlispValue, MapData, ValueType, VectorData};
use std::ffi::{CStr, c_void};

pub(crate) unsafe fn value_to_runtime(value: &Value) -> Option<*mut DlispValue> {
    unsafe { encode(value, &mut Bridge::default()) }
}

pub(crate) unsafe fn encode_global(
    interpreter: &mut crate::interpreter::Interpreter,
    value: &Value,
) -> Option<*mut DlispValue> {
    unsafe {
        encode(
            value,
            &mut Bridge {
                jit: Some(interpreter),
                global: Some(value),
                ..Default::default()
            },
        )
    }
}

// A compiled macro helper sees ordinary maps. If it forwards the very same
// object, restore its original syntax, even inside a returned list/vector.
// The GC cannot see Rust HashMap storage. Keep a traced chain alive for the
// duration of this call so addresses cannot be recycled (even for duplicates).
#[derive(Default)]
struct Bridge<'a, 'j> {
    jit: Option<&'j mut crate::interpreter::Interpreter>,
    env: Option<&'j crate::environment::Environment>,
    global: Option<&'a Value>,
    temporary: Option<&'a Value>,
    atom_arguments: Vec<&'a Value>,
    other_callable: bool,
    has_cell: bool,
    allow_local: bool,
    registry: bool,
    originals: std::collections::HashMap<*mut DlispValue, &'a Value>,
    roots: *mut DlispValue,
}

#[cfg(test)]
thread_local! { static VECTOR_ITEMS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

unsafe fn encode<'a>(value: &'a Value, syntax: &mut Bridge<'a, '_>) -> Option<*mut DlispValue> {
    if matches!(value, Value::NativeFunc(_) | Value::Compiled(_)) {
        if syntax.temporary.is_some() {
            return None;
        }
        syntax.other_callable = true;
    }
    match value {
        Value::Integer(v) => Some(dlisp_runtime::dlisp_make_int(*v)),
        Value::Float(v) => Some(dlisp_runtime::dlisp_make_float(*v)),
        Value::Bool(v) => Some(dlisp_runtime::dlisp_make_bool(*v)),
        Value::Nil => Some(dlisp_runtime::dlisp_make_nil()),
        Value::String(v) => {
            let c = gc_c_string(v)?;
            Some(unsafe { dlisp_runtime::dlisp_make_string(c) })
        }
        Value::Symbol(v) => {
            let c = gc_c_string(v)?;
            Some(unsafe { dlisp_runtime::dlisp_make_symbol(c) })
        }
        Value::Keyword(v) => {
            let c = gc_c_string(v)?;
            Some(unsafe { dlisp_runtime::dlisp_make_keyword(c) })
        }
        Value::List(items) if items.is_empty() => Some(dlisp_runtime::dlisp_make_empty_list()),
        Value::List(items) => {
            let mut list = dlisp_runtime::dlisp_make_nil();
            for item in items.iter().rev() {
                let item_ptr = unsafe { encode(item, syntax) }?;
                list = unsafe { dlisp_runtime::dlisp_make_cons(item_ptr, list) };
            }
            Some(list)
        }
        Value::Vector(items) => {
            #[cfg(test)]
            VECTOR_ITEMS.set(VECTOR_ITEMS.get() + items.len());
            let vec = dlisp_runtime::vectors::dlisp_make_vector(items.len());
            for item in items {
                let item_ptr = unsafe { encode(item, syntax) }?;
                unsafe { dlisp_runtime::vectors::dlisp_vector_push(vec, item_ptr) };
            }
            Some(vec)
        }
        Value::Set(xs) => {
            let set = unsafe { dlisp_runtime::maps::dlisp_make_map() };
            unsafe {
                (*set).type_ = ValueType::Set;
            }
            let mut result = set;
            for x in xs {
                result = unsafe { dlisp_runtime::dlisp_conj(result, encode(x, syntax)?) };
            }
            Some(result)
        }
        Value::Map(_) | Value::MapLiteral(_) => {
            let mut map = unsafe { dlisp_runtime::maps::dlisp_make_map() };
            for (k, v) in value.map_entries() {
                let key_ptr = unsafe { encode(k, syntax) }?;
                let val_ptr = unsafe { encode(v, syntax) }?;
                map = unsafe { dlisp_runtime::maps::dlisp_map_assoc(map, key_ptr, val_ptr) };
            }
            if matches!(value, Value::MapLiteral(_)) {
                syntax.originals.insert(map, value);
                syntax.roots = unsafe { dlisp_runtime::dlisp_make_cons(map, syntax.roots) };
            }
            Some(map)
        }
        Value::UserFunc { jit_code, env, .. } => {
            // A shared-cell assignment can already hold the lexical frame
            // mutably. Without a compiler we cannot adapt this value anyway.
            syntax.jit.as_ref()?;
            if syntax.has_cell {
                return None;
            }
            // Lexical adapters can only be recovered during the same call.
            // A persistent standalone key needs a registered root definition.
            if let Some(global) = syntax.global
                && env.as_ref()?.borrow().parent.is_some()
                && (jit_code.is_none() || !std::ptr::eq(global, value))
                && !env.as_ref()?.borrow().has_loaded_module("clojure")
            {
                return None;
            }
            // A second callable could store the temporary adapter in a
            // closure, atom or channel. Multiple references to the same
            // callback (e.g. a Map key and its lookup argument) are safe.
            if !syntax.registry
                && syntax.global.is_none()
                && !env.as_ref()?.borrow().has_loaded_module("clojure")
            {
                if (!syntax.allow_local && env.as_ref()?.borrow().parent.is_some())
                    || syntax.other_callable
                    || syntax.temporary.is_some_and(|f| f != value)
                {
                    return None;
                }
                syntax.temporary = Some(value);
            }
            if jit_code.is_none()
                && let Some((ptr, _)) = syntax
                    .originals
                    .iter()
                    .find(|(_, original)| **original == value)
            {
                return Some(*ptr);
            }
            let interpreter = syntax.jit.as_deref_mut()?;
            let f = if syntax.registry {
                interpreter.registry_callback(value)?
            } else if syntax.atom_arguments.contains(&value) {
                interpreter.atom_callback(value)?
            } else {
                let linked = if syntax.global.is_some() {
                    interpreter.global_callable(value)?
                } else {
                    interpreter.callable(value)?
                };
                let Value::Compiled(f) = linked else {
                    return None;
                };
                f
            };
            // A helper such as identity can forward the same function,
            // including as a collection key. Preserve its lexical identity.
            let ptr = f.0.ptr();
            syntax.originals.insert(ptr, value);
            syntax.roots = unsafe { dlisp_runtime::dlisp_make_cons(ptr, syntax.roots) };
            Some(ptr)
        }
        Value::Compiled(f) => {
            // An indirect call can store another argument in a cell.
            // Never let the temporary adapter outlive this bridge, in
            // either argument order or inside a nested collection.
            if f.cell_slot().is_some() {
                if f.pending_cell()
                    || syntax
                        .originals
                        .values()
                        .any(|v| matches!(v, Value::UserFunc { .. }))
                {
                    return None;
                }
                syntax.has_cell = true;
            }
            if let Some(guard) = &f.1 {
                let jit = &syntax.jit.as_deref()?.jit;
                // An indirect caller could pass a temporary callback from
                // its globals, its body or another argument into an atom.
                // Only a direct invocation can check the actual arguments.
                if jit.guarded_atom(guard.owner) || !guard.valid(f, jit, syntax.registry) {
                    return None;
                }
            }
            Some(f.0.ptr())
        }
        Value::Channel(addr) | Value::Atom(addr) | Value::Ref(addr) | Value::Task(addr) => {
            // The handle is the address of the canonical GC-allocated
            // wrapper `DlispValue`, so it can be passed to the FFI as-is.
            let ptr = addr.ptr() as *mut c_void;
            if ptr.is_null() {
                return None;
            }
            Some(ptr as *mut DlispValue)
        }
        Value::Error(inner) => {
            let inner_ptr = unsafe { encode(inner, syntax) }?;
            Some(unsafe { dlisp_runtime::errors::dlisp_make_error(inner_ptr) })
        }
        Value::NativeFunc(_) if *value == Value::NativeFunc(json::parse) => {
            Some(dlisp_runtime::dlisp_json_parse_function())
        }
        Value::NativeFunc(_) if *value == Value::NativeFunc(json::stringify) => {
            Some(dlisp_runtime::dlisp_json_stringify_function())
        }
        Value::NativeFunc(_) => TRACKED_COMPILED_BUILTINS
            .iter()
            .find(|(_, original)| *value == Value::NativeFunc(*original))
            // A function passed by the caller can store a callback read
            // from a global, even when the arguments contain no closure.
            .filter(|(name, _)| {
                (syntax.env.is_none() && syntax.jit.is_none())
                    || !crate::jit::retains_callback(name)
            })
            .and_then(|(name, _)| dlisp_runtime::builtin_values::id(name))
            .map(dlisp_runtime::dlisp_builtin_function),
        _ => None,
    }
}

pub(crate) unsafe fn runtime_to_value(ptr: *mut DlispValue) -> Option<Value> {
    unsafe { decode(ptr, &Bridge::default()) }
}

pub(crate) unsafe fn decode_global(
    ptr: *mut DlispValue,
    env: &crate::environment::Environment,
) -> Option<Value> {
    unsafe {
        decode(
            ptr,
            &Bridge {
                env: Some(env),
                ..Default::default()
            },
        )
    }
}

unsafe fn decode(ptr: *mut DlispValue, syntax: &Bridge) -> Option<Value> {
    if ptr.is_null() {
        return Some(Value::Nil);
    }

    let value = unsafe { &*ptr };
    match value.type_ {
        ValueType::Int => Some(Value::Integer(unsafe { value.payload.int_val })),
        ValueType::Float => Some(Value::Float(unsafe { value.payload.float_val })),
        ValueType::Bool => Some(Value::Bool(unsafe { value.payload.bool_val })),
        ValueType::Nil => Some(Value::Nil),
        ValueType::String => {
            let c = unsafe { CStr::from_ptr(value.payload.str_val) };
            Some(Value::String(c.to_string_lossy().into_owned()))
        }
        ValueType::Symbol => {
            let c = unsafe { CStr::from_ptr(value.payload.str_val) };
            Some(Value::Symbol(c.to_string_lossy().into_owned()))
        }
        ValueType::Keyword => {
            let c = unsafe { CStr::from_ptr(value.payload.str_val) };
            Some(Value::Keyword(c.to_string_lossy().into_owned()))
        }
        ValueType::List => unsafe { list_to_value(ptr, syntax) },
        ValueType::Vector => unsafe { vector_to_value(ptr, syntax) },
        ValueType::Set => {
            let mut set = imbl::HashSet::new();
            for (k, _) in unsafe { dlisp_runtime::maps::map_entries(value.payload.map_val) } {
                set.insert(unsafe { decode(k, syntax) }?.into_data());
            }
            Some(Value::Set(set))
        }
        ValueType::Map => match syntax.originals.get(&ptr) {
            Some(original) => Some((*original).clone()),
            None => unsafe { map_to_value(ptr, syntax) },
        },
        ValueType::Channel => Some(Value::Channel(unsafe { dlisp_runtime::gc::Root::new(ptr) })),
        ValueType::Ref => Some(Value::Ref(unsafe { dlisp_runtime::gc::Root::new(ptr) })),
        ValueType::Task => Some(Value::Task(unsafe { dlisp_runtime::gc::Root::new(ptr) })),
        ValueType::Atom => Some(Value::Atom(unsafe { dlisp_runtime::gc::Root::new(ptr) })),
        ValueType::Closure => {
            if let Some(original) = syntax.originals.get(&ptr) {
                return Some((*original).clone());
            }
            let closure = unsafe { value.payload.closure_val.as_ref() }?;
            // A named function returned via another call still denotes
            // the same evaluator binding, including as a Map key.
            if closure.key_form == 0
                && closure.env.is_null()
                && let Some(env) = syntax.env
                && let Some(original) = env.function_by_code(closure.func_ptr as usize)
            {
                return Some(original);
            }
            let Some(name) = dlisp_runtime::builtin_values::name(closure) else {
                if closure.apply_ptr.is_null() {
                    return None;
                }
                let guard = syntax
                    .env
                    .and_then(|env| env.guard(closure.func_ptr as usize));
                return Some(Value::Compiled(crate::ast::CompiledClosure(
                    unsafe { dlisp_runtime::gc::Root::new(ptr) },
                    guard,
                )));
            };
            TRACKED_COMPILED_BUILTINS
                .iter()
                .find(|(builtin, _)| *builtin == name)
                .map(|(_, value)| Value::NativeFunc(*value))
        }
        ValueType::Error => {
            let inner = unsafe { value.payload.ptr_val as *mut DlispValue };
            let inner_val = if inner.is_null() {
                Some(Value::Nil)
            } else {
                unsafe { decode(inner, syntax) }
            };
            inner_val.map(|v| Value::Error(Box::new(v)))
        }
        _ => None,
    }
}

unsafe fn list_to_value(mut ptr: *mut DlispValue, syntax: &Bridge) -> Option<Value> {
    let mut items = Vec::new();
    loop {
        if ptr.is_null() {
            return Some(Value::List(items.into()));
        }

        let value = unsafe { &*ptr };
        match value.type_ {
            ValueType::Nil => return Some(Value::List(items.into())),
            ValueType::List => {
                let Some(list) = (unsafe { value.payload.list_val.as_ref() }) else {
                    return Some(Value::List(items.into()));
                };
                items.push(unsafe { decode(list.car, syntax) }?);
                ptr = list.cdr;
            }
            _ => return None,
        }
    }
}

unsafe fn vector_to_value(ptr: *mut DlispValue, syntax: &Bridge) -> Option<Value> {
    let value = unsafe { &*ptr };
    if value.type_ != ValueType::Vector {
        return None;
    }

    let vec_data: &VectorData = unsafe { &*value.payload.vector_val };
    let mut items = Vec::with_capacity(vec_data.len);
    for i in 0..vec_data.len {
        let item_ptr = unsafe { dlisp_runtime::vectors::vector_element(ptr, i as i64) }?;
        items.push(unsafe { decode(item_ptr, syntax) }?);
    }
    Some(Value::Vector(items.into()))
}

unsafe fn map_to_value(ptr: *mut DlispValue, syntax: &Bridge) -> Option<Value> {
    let value = unsafe { &*ptr };
    if value.type_ != ValueType::Map {
        return None;
    }

    let map_data: &MapData = unsafe { &*value.payload.map_val };
    let mut entries = std::collections::HashMap::with_capacity(map_data.len);
    for (k, v) in unsafe { dlisp_runtime::maps::map_entries(map_data) } {
        let key = unsafe { decode(k, syntax) }?;
        let val = unsafe { decode(v, syntax) }?;
        entries.insert(key.into_data(), val);
    }
    Some(Value::Map(entries.into()))
}

unsafe fn call_compiled_function(
    code_ptr: *const u8,
    args: &[*mut DlispValue],
) -> Option<*mut DlispValue> {
    type Fn0 = extern "C" fn(*mut c_void) -> *mut DlispValue;
    type Fn1 = extern "C" fn(*mut c_void, *mut DlispValue) -> *mut DlispValue;
    type Fn2 = extern "C" fn(*mut c_void, *mut DlispValue, *mut DlispValue) -> *mut DlispValue;
    type Fn3 = extern "C" fn(
        *mut c_void,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
    ) -> *mut DlispValue;
    type Fn4 = extern "C" fn(
        *mut c_void,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
    ) -> *mut DlispValue;
    type Fn5 = extern "C" fn(
        *mut c_void,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
    ) -> *mut DlispValue;
    type Fn6 = extern "C" fn(
        *mut c_void,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
    ) -> *mut DlispValue;
    type Fn7 = extern "C" fn(
        *mut c_void,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
    ) -> *mut DlispValue;
    type Fn8 = extern "C" fn(
        *mut c_void,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
        *mut DlispValue,
    ) -> *mut DlispValue;

    Some(match args.len() {
        0 => (unsafe { std::mem::transmute::<*const u8, Fn0>(code_ptr) })(std::ptr::null_mut()),
        1 => (unsafe { std::mem::transmute::<*const u8, Fn1>(code_ptr) })(
            std::ptr::null_mut(),
            args[0],
        ),
        2 => (unsafe { std::mem::transmute::<*const u8, Fn2>(code_ptr) })(
            std::ptr::null_mut(),
            args[0],
            args[1],
        ),
        3 => (unsafe { std::mem::transmute::<*const u8, Fn3>(code_ptr) })(
            std::ptr::null_mut(),
            args[0],
            args[1],
            args[2],
        ),
        4 => (unsafe { std::mem::transmute::<*const u8, Fn4>(code_ptr) })(
            std::ptr::null_mut(),
            args[0],
            args[1],
            args[2],
            args[3],
        ),
        5 => (unsafe { std::mem::transmute::<*const u8, Fn5>(code_ptr) })(
            std::ptr::null_mut(),
            args[0],
            args[1],
            args[2],
            args[3],
            args[4],
        ),
        6 => (unsafe { std::mem::transmute::<*const u8, Fn6>(code_ptr) })(
            std::ptr::null_mut(),
            args[0],
            args[1],
            args[2],
            args[3],
            args[4],
            args[5],
        ),
        7 => (unsafe { std::mem::transmute::<*const u8, Fn7>(code_ptr) })(
            std::ptr::null_mut(),
            args[0],
            args[1],
            args[2],
            args[3],
            args[4],
            args[5],
            args[6],
        ),
        8 => (unsafe { std::mem::transmute::<*const u8, Fn8>(code_ptr) })(
            std::ptr::null_mut(),
            args[0],
            args[1],
            args[2],
            args[3],
            args[4],
            args[5],
            args[6],
            args[7],
        ),
        _ => return None,
    })
}

pub(crate) enum JitCall {
    NotExecuted,
    Returned(Value),
    Threw,
    UnsupportedReturn,
}

pub(crate) async fn invoke_closure(
    jit: Option<&mut crate::interpreter::Interpreter>,
    f: &crate::ast::CompiledClosure,
    args: Vec<Value>,
    env: &std::cell::RefCell<crate::environment::Environment>,
    concurrent: bool,
    registry: bool,
) -> Result<JitCall, String> {
    let count = args.len() as i64;
    let input = if args.is_empty() {
        Value::Nil
    } else {
        Value::list(args)
    };
    let atom_arguments = match (&jit, &input) {
        (Some(i), Value::List(args)) => {
            // SAFETY: the root pins the compiled entry, including the
            // original code address of wide named functions.
            let code = unsafe { (*(*f.0.ptr()).payload.closure_val).func_ptr } as usize;
            i.jit.atom_arguments(code, args)
        }
        _ => Vec::new(),
    };
    let mut syntax = Bridge {
        atom_arguments,
        jit,
        registry,
        ..Default::default()
    };
    unsafe {
        let Some(list) = encode(&input, &mut syntax) else {
            return Ok(JitCall::NotExecuted);
        };
        if concurrent {
            // The closure may receive a blocking callback only now, long
            // after it was created. Keep the local executor free to run
            // peers. Only GC roots cross threads, never evaluator values.
            use dlisp_runtime::{errors, gc::Root};
            let input = Root::new(list);
            let closure = f.0.clone();
            let work = dlisp_runtime::http_cancel::blocking(move || {
                dlisp_runtime::dlisp_gc_init();
                let ptr = dlisp_runtime::dlisp_call_closure(closure.ptr(), input.ptr(), count);
                if ptr == errors::dlisp_throw_sentinel() {
                    Err(Root::new(errors::dlisp_take_thrown()))
                } else {
                    Ok(Root::new(ptr))
                }
            });
            return match tokio::task::spawn_blocking(work)
                .await
                .map_err(|e| e.to_string())?
            {
                Ok(result) => Ok(decode_global(result.ptr(), &env.borrow())
                    .map_or(JitCall::UnsupportedReturn, JitCall::Returned)),
                Err(thrown) => {
                    errors::dlisp_throw(thrown.ptr());
                    Ok(JitCall::Threw)
                }
            };
        }
        let result = dlisp_runtime::dlisp_call_closure(f.0.ptr(), list, count);
        if result == dlisp_runtime::errors::dlisp_throw_sentinel() {
            return Ok(JitCall::Threw);
        }
        let scope = env.borrow();
        syntax.env = Some(&scope);
        let value = decode(result, &syntax);
        std::hint::black_box(syntax.roots);
        Ok(value.map_or(JitCall::UnsupportedReturn, JitCall::Returned))
    }
}

/// Executes a JIT-compiled function with the given arguments.
///
/// # Safety
///
/// This function is unsafe because it transmutes a raw pointer to a function pointer
/// and executes it. The caller must ensure that `code_ptr` points to a valid
/// function with a signature matching the provided DLisp metadata.
pub unsafe fn run_jit_function(
    code_ptr: *const u8,
    fixed_arity: usize,
    has_rest: bool,
    args: &[Value],
) -> Option<Value> {
    match unsafe { invoke_jit_function(code_ptr, fixed_arity, has_rest, args) } {
        JitCall::Returned(value) => Some(value),
        _ => None,
    }
}

pub(crate) unsafe fn invoke_jit_function(
    code_ptr: *const u8,
    fixed_arity: usize,
    has_rest: bool,
    args: &[Value],
) -> JitCall {
    unsafe { invoke_with_adapters(code_ptr, fixed_arity, has_rest, args, None, None) }
}

pub(crate) const DIRECT_SLOTS: usize = 8;

// Sequence is Rc-backed and never changes threads. Bound all live
// snapshots together, including persistent histories of growing vectors.
// Charge one unit per element and another per 16 bytes of text.
const SNAPSHOT_LIMIT: usize = 65_536;
thread_local! {
    static SNAPSHOT_UNITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) struct VectorSnapshot {
    root: dlisp_runtime::gc::Root,
    units: usize,
}

impl Drop for VectorSnapshot {
    fn drop(&mut self) {
        SNAPSHOT_UNITS.set(SNAPSHOT_UNITS.get() - self.units);
    }
}

fn snapshot_cost(items: &crate::sequence::Sequence) -> Option<usize> {
    let budget = SNAPSHOT_LIMIT - SNAPSHOT_UNITS.get();
    let mut units = items.len();
    if units > budget {
        return None;
    }
    for item in items {
        match item {
            Value::Integer(_) | Value::Float(_) | Value::Bool(_) | Value::Nil => {}
            Value::String(s) | Value::Keyword(s) | Value::Symbol(s) => {
                units += s.len().div_ceil(16);
                if units > budget {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(units)
}

/// Only ordinary, flat scalar vectors are independent of the call's
/// closure adapters, lexical environment and original syntax mapping.
unsafe fn encode_argument<'a>(
    arg: &'a Value,
    bridge: &mut Bridge<'a, '_>,
) -> Option<*mut DlispValue> {
    let Value::Vector(items) = arg else {
        return unsafe { encode(arg, bridge) };
    };
    // Avoid an extra GC root and header for small arguments.
    if items.len() < 32 {
        return unsafe { encode(arg, bridge) };
    }
    let snapshot = items.vector_snapshot();
    if let Some(cached) = snapshot.get() {
        // A fresh header keeps vector pushes private. The immutable pages
        // stay reachable through the traced root, even across GC cycles.
        return Some(unsafe { dlisp_runtime::dlisp_vector_copy(cached.root.ptr()) });
    }
    let result = unsafe { encode(arg, bridge) }?;
    if let Some(units) = snapshot_cost(items) {
        snapshot.get_or_init(|| {
            let root =
                unsafe { dlisp_runtime::gc::Root::new(dlisp_runtime::dlisp_vector_copy(result)) };
            SNAPSHOT_UNITS.set(SNAPSHOT_UNITS.get() + units);
            Box::new(VectorSnapshot { root, units })
        });
    }
    Some(result)
}

pub(crate) unsafe fn invoke_with_adapters(
    code_ptr: *const u8,
    fixed_arity: usize,
    has_rest: bool,
    args: &[Value],
    jit: Option<&mut crate::interpreter::Interpreter>,
    env: Option<&std::cell::RefCell<crate::environment::Environment>>,
) -> JitCall {
    dlisp_runtime::dlisp_gc_init();

    // Boehm scans the stack, but not the backing storage of a Rust Vec.
    // Root each converted argument while later arguments can trigger a GC.
    let mut slots = [std::ptr::null_mut(); DIRECT_SLOTS];
    if fixed_arity > args.len() || fixed_arity > slots.len() - usize::from(has_rest) {
        return JitCall::NotExecuted;
    }
    let mut syntax = Bridge {
        atom_arguments: jit
            .as_ref()
            .map(|i| i.jit.atom_arguments(code_ptr as usize, args))
            .unwrap_or_default(),
        registry: jit
            .as_ref()
            .is_some_and(|i| i.jit.stores_in_registry(code_ptr as usize)),
        allow_local: jit
            .as_ref()
            .is_some_and(|i| i.jit.accepts_temporary_callbacks(code_ptr as usize)),
        jit,
        ..Default::default()
    };
    let rest_value;
    let runtime_args = &mut slots[..fixed_arity + usize::from(has_rest)];
    for (slot, arg) in runtime_args.iter_mut().zip(&args[..fixed_arity]) {
        let Some(arg) = (unsafe { encode_argument(arg, &mut syntax) }) else {
            return JitCall::NotExecuted;
        };
        *slot = arg;
    }
    if has_rest {
        let rest = &args[fixed_arity..];
        rest_value = if rest.is_empty() {
            Value::Nil
        } else {
            Value::List(rest.to_vec().into())
        };
        let Some(value) = (unsafe { encode(&rest_value, &mut syntax) }) else {
            return JitCall::NotExecuted;
        };
        runtime_args[fixed_arity] = value;
    }

    // Exit-time diagnostics are unavailable if the process is interrupted.
    tracing::trace!(argc = runtime_args.len(), "entering compiled JIT function");
    let Some(result) = (unsafe { call_compiled_function(code_ptr, runtime_args) }) else {
        return JitCall::NotExecuted;
    };
    if result == dlisp_runtime::errors::dlisp_throw_sentinel() {
        return JitCall::Threw;
    }
    let scope = env.map(|e| e.borrow());
    syntax.env = scope.as_deref();
    let value = unsafe { decode(result, &syntax) };
    std::hint::black_box(syntax.roots);
    value.map_or(JitCall::UnsupportedReturn, JitCall::Returned)
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" {
        fn GC_base(ptr: *mut c_void) -> *mut c_void;
    }

    #[tokio::test]
    async fn scalar_vector_arguments_are_encoded_once_per_version() {
        use crate::interpreter::{Interpreter, default_env};
        use crate::parser::parse;
        let mut interpreter = Interpreter::new();
        let mut env = default_env();
        let mut v = crate::sequence::Sequence::from(vec![Value::Integer(12345); 128]);
        let mut eval = parse("(defun first-item (v) (nth v 0)) (first-item xs)").unwrap();
        let call = eval.pop().unwrap();
        interpreter
            .eval(eval.pop().unwrap(), &mut env)
            .await
            .unwrap();
        let Some(Value::UserFunc { jit_code, .. }) = env.borrow().get("first-item") else {
            panic!()
        };
        assert!(jit_code.is_some());
        dlisp_runtime::dlisp_gc_init();
        VECTOR_ITEMS.set(0);
        let original = v.clone();
        for (index, expected) in [12345, 12345, 99, 100, 12345].into_iter().enumerate() {
            if index == 2 || index == 3 {
                env.borrow_mut().set("xs".into(), Value::Nil);
                *v.get_mut(0).unwrap() = Value::Integer(expected);
            }
            let arg = if index == 4 { &original } else { &v };
            env.borrow_mut()
                .set("xs".into(), Value::Vector(arg.clone()));
            unsafe {
                unsafe extern "C" {
                    fn GC_gcollect();
                }
                GC_gcollect();
            }
            let result = interpreter.eval(call.clone(), &mut env).await.unwrap();
            assert_eq!(result, Value::Integer(expected));
        }
        assert_eq!(VECTOR_ITEMS.get(), 3 * 128);
    }

    #[test]
    fn vector_snapshots_skip_nested_values_and_preserve_private_headers() {
        dlisp_runtime::dlisp_gc_init();
        let scalar = Value::Vector(vec![Value::Integer(1); 64].into());
        let nested = Value::Vector(vec![scalar.clone(); 32].into());
        let mut bridge = Bridge::default();
        unsafe {
            let first = encode_argument(&scalar, &mut bridge).unwrap();
            dlisp_runtime::dlisp_vector_push(first, dlisp_runtime::dlisp_make_int(2));
            let next = encode_argument(&scalar, &mut bridge).unwrap();
            assert_ne!(first, next);
            assert!(dlisp_runtime::vectors::vector_element(next, 64).is_none());
            encode_argument(&nested, &mut bridge).unwrap();
        }
        let Value::Vector(items) = &nested else {
            unreachable!()
        };
        assert!(items.vector_snapshot().get().is_none());
    }

    #[test]
    fn vector_snapshots_bound_retained_versions_and_text() {
        dlisp_runtime::dlisp_gc_init();
        let mut bridge = Bridge::default();
        let versions: Vec<_> = (0..40)
            .map(|i| {
                let v = Value::Vector(vec![Value::Integer(i); 2048].into());
                unsafe {
                    encode_argument(&v, &mut Bridge::default()).unwrap();
                }
                v
            })
            .collect();
        let cached =
            |v: &Value| matches!(v, Value::Vector(xs) if xs.vector_snapshot().get().is_some());
        assert!(versions.iter().filter(|v| cached(v)).count() <= 32);
        drop(versions);
        let text = |s: &str| Value::Vector(vec![Value::String(s.into()); 32].into());
        let huge = text(&"x".repeat(65536));
        let nul = text("a\0b");
        let utf8 = text("日本語");
        unsafe {
            encode_argument(&huge, &mut bridge).unwrap();
            assert!(!cached(&huge));
            assert!(encode_argument(&nul, &mut bridge).is_none());
            assert!(!cached(&nul));
            encode_argument(&utf8, &mut bridge).unwrap();
            assert!(cached(&utf8));
            unsafe extern "C" {
                fn GC_gcollect();
            }
            GC_gcollect();
            let copy = encode_argument(&utf8, &mut bridge).unwrap();
            assert_traced_text(
                dlisp_runtime::vectors::vector_element(copy, 0).unwrap(),
                "日本語",
            );
        }
    }

    fn assert_traced_text(value: *mut DlispValue, expected: &str) {
        unsafe {
            let bytes = (*value).payload.str_val;
            assert_eq!(CStr::from_ptr(bytes).to_bytes(), expected.as_bytes());
            assert_eq!(GC_base(bytes.cast()), bytes.cast(), "{expected:?}");
        }
    }

    #[test]
    fn jit_text_arguments_use_traced_storage() {
        for value in [
            Value::String("東京".into()),
            Value::Symbol("東京".into()),
            Value::Keyword("東京".into()),
        ] {
            assert_traced_text(unsafe { value_to_runtime(&value) }.unwrap(), "東京");
        }
        assert!(unsafe { value_to_runtime(&Value::String("a\0b".into())) }.is_none());
    }

    #[test]
    fn generated_text_uses_traced_storage() {
        unsafe {
            let a = dlisp_runtime::dlisp_make_string(c"ab".as_ptr().cast_mut());
            let zero = dlisp_runtime::dlisp_make_int(0);
            let one = dlisp_runtime::dlisp_make_int(1);
            assert_traced_text(dlisp_runtime::dlisp_string_append(a, a), "abab");
            assert_traced_text(dlisp_runtime::dlisp_substring(a, zero, one), "a");
            assert_traced_text(dlisp_runtime::dlisp_substring(a, one, one), "");
            assert_traced_text(dlisp_runtime::dlisp_str(one), "1");
            assert_traced_text(dlisp_runtime::dlisp_type_of(one), "integer");
        }
    }
}
