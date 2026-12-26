use super::stream::{Operation, Step};
use super::{from_runtime, into_runtime, runtime_string};
use crate::higher_order::call_callback;
use crate::http_cancel::{NativeLoop, native_try};
use crate::value::{DlispValue, ValueType};
use crate::{dlisp_is_truthy, dlisp_make_int, dlisp_throw_sentinel};

unsafe fn string(value: &DlispValue) -> Result<Option<&str>, String> {
    if value.type_ == ValueType::String {
        unsafe { runtime_string(value).map(Some) }
    } else {
        Ok(None)
    }
}

pub(super) unsafe fn run(
    op: Operation,
    function: *mut DlispValue,
    second: *mut DlispValue,
    path: *mut DlispValue,
) -> *mut DlispValue {
    unsafe {
        let count = ((*second).type_ == ValueType::Int).then(|| (*second).payload.int_val);
        let plan = native_try!(op.plan(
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
