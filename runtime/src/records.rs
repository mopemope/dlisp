//! Record-at-a-time I/O for JSON Lines, CSV and TSV.
mod convert;
mod delimited;
pub use convert::{Argument, Conversion, ConversionStep, PendingRow};
mod stream;
use crate::higher_order::call_callback;
use crate::http_cancel::{NativeLoop, native_try};
use crate::json::{from_runtime, into_runtime, runtime_string};
use crate::value::{DlispValue, ValueType};
use crate::{dlisp_is_truthy, dlisp_make_int, dlisp_throw_sentinel};
pub use stream::{Finished, Format, Operation, Plan, Step, Stream};

/// # Safety
/// Arguments must be null or a valid list of DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_convert_records(raw_args: *mut DlispValue) -> *mut DlispValue {
    let args = unsafe { crate::lists::list_to_vec(raw_args) }.unwrap_or_default();
    let mut values = Vec::with_capacity(args.len());
    let mut ticks = NativeLoop::default();
    for &arg in &args {
        values.push(match unsafe { arg.as_ref() } {
            Some(v) if v.type_ == ValueType::Keyword => {
                Argument::Keyword(native_try!(unsafe { runtime_string(v) }))
            }
            Some(v) if v.type_ == ValueType::String => {
                Argument::Text(native_try!(unsafe { runtime_string(v) }))
            }
            Some(v) if matches!(v.type_, ValueType::Vector | ValueType::Map) => {
                Argument::Data(native_try!(unsafe { from_runtime(arg, 0, &mut ticks) }))
            }
            Some(v) if v.type_ == ValueType::Int => {
                Argument::Data(unsafe { v.payload.int_val }.into())
            }
            Some(v) if v.type_ == ValueType::Closure => Argument::Function,
            _ => Argument::Other,
        });
    }
    let conversion = native_try!(Conversion::new(&values));
    if !conversion.has_callbacks() {
        return dlisp_make_int(native_try!(conversion.run()));
    }
    let mut step = native_try!(conversion.start());
    loop {
        match step {
            ConversionStep::Done(file, count) => {
                native_try!(file.commit());
                return dlisp_make_int(count);
            }
            ConversionStep::Row(pending, value) => {
                let row = native_try!(unsafe { into_runtime(value, &mut ticks) });
                let result = unsafe { call_callback(args[pending.callback_index()], &[row]) };
                // Boehm does not scan the Rust Vec. Keep the original list
                // rooted across allocations, including later callbacks.
                std::hint::black_box(raw_args);
                if result == dlisp_throw_sentinel() {
                    return result;
                }
                let value = if pending.is_filter() {
                    (unsafe { dlisp_is_truthy(result) } != 0).into()
                } else {
                    native_try!(
                        unsafe { from_runtime(result, 0, &mut ticks) }
                            .map_err(|e| pending.result_error(e))
                    )
                };
                step = native_try!(pending.advance(value));
            }
        }
    }
}

unsafe fn string(value: &DlispValue) -> Result<Option<&str>, String> {
    if value.type_ == ValueType::String {
        unsafe { runtime_string(value).map(Some) }
    } else {
        Ok(None)
    }
}

unsafe fn run(
    format: Format,
    op: Operation,
    function: *mut DlispValue,
    second: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let count = ((*second).type_ == ValueType::Int).then(|| (*second).payload.int_val);
        let plan = native_try!(op.plan_for(
            format,
            native_try!(string(&*second)),
            count,
            native_try!(string(&*path))
        ));
        let mut step = native_try!(plan.start());
        let mut acc = second;
        loop {
            let (stream, value) = match step {
                Step::Done(end) => {
                    let n = native_try!(end.commit());
                    return if op == Operation::Reduce {
                        acc
                    } else {
                        dlisp_make_int(n)
                    };
                }
                Step::Row(stream, value) => (stream, value),
            };
            let row = native_try!(into_runtime(value, &mut NativeLoop::default()));
            let result = if op == Operation::Reduce {
                call_callback(function, &[acc, row])
            } else {
                call_callback(function, &[row])
            };
            if result == dlisp_throw_sentinel() {
                return result;
            }
            let output = match op {
                Operation::Reduce => {
                    acc = result;
                    None
                }
                Operation::Filter if dlisp_is_truthy(result) == 0 => None,
                _ => {
                    let item = if op == Operation::Filter { row } else { result };
                    Some(native_try!(
                        from_runtime(item, 0, &mut NativeLoop::default())
                            .map_err(|error| stream.encode_error(error))
                    ))
                }
            };
            step = native_try!(stream.advance(output));
        }
    }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_reduce_json_lines(
    function: *mut DlispValue,
    init: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { run(Format::JsonLines, Operation::Reduce, function, init, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_map_json_lines(
    function: *mut DlispValue,
    input: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { run(Format::JsonLines, Operation::Map, function, input, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_filter_json_lines(
    function: *mut DlispValue,
    input: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { run(Format::JsonLines, Operation::Filter, function, input, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_generate_json_lines(
    function: *mut DlispValue,
    count: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        run(
            Format::JsonLines,
            Operation::Generate,
            function,
            count,
            path,
        )
    }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_reduce_csv(
    function: *mut DlispValue,
    init: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { run(Format::Csv, Operation::Reduce, function, init, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_map_csv(
    function: *mut DlispValue,
    input: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { run(Format::Csv, Operation::Map, function, input, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_filter_csv(
    function: *mut DlispValue,
    input: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { run(Format::Csv, Operation::Filter, function, input, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_generate_csv(
    function: *mut DlispValue,
    count: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { run(Format::Csv, Operation::Generate, function, count, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_reduce_tsv(
    function: *mut DlispValue,
    init: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { run(Format::Tsv, Operation::Reduce, function, init, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_map_tsv(
    function: *mut DlispValue,
    input: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { run(Format::Tsv, Operation::Map, function, input, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_filter_tsv(
    function: *mut DlispValue,
    input: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { run(Format::Tsv, Operation::Filter, function, input, path) }
}

/// # Safety
/// All arguments must be valid DLisp values on a registered GC thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_generate_tsv(
    function: *mut DlispValue,
    count: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe { run(Format::Tsv, Operation::Generate, function, count, path) }
}
