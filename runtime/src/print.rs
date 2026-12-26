use std::ffi::CStr;
use std::fmt;
use std::io::Write;

use crate::value::{DlispValue, ValueType};

/// # Safety
/// This function is unsafe because it dereferences raw pointers.
/// The caller must ensure that `val` points to a valid `DlispValue` struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlisp_print(val: *mut DlispValue) {
    // Hold the stdout lock across value + newline so concurrent spawned
    // tasks on OS threads cannot interleave mid-line.
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let _ = writeln!(out, "{}", ValueDisplay(val));
    let _ = out.flush();
}

/// Renders a value for `str` and error messages using Lisp syntax.
///
/// # Safety
/// `value` must be null or point to a valid runtime value.
pub(crate) unsafe fn format_lisp_value(value: *mut DlispValue) -> String {
    ValueDisplay(value).to_string()
}

struct ValueDisplay(*mut DlispValue);

impl fmt::Display for ValueDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let val = self.0;
        if val.is_null() {
            return f.write_str("nil");
        }

        // All values and their payloads are live for the duration of formatting.
        unsafe {
            match (*val).type_ {
                ValueType::Int => write!(f, "{}", (*val).payload.int_val),
                ValueType::Float => write!(f, "{}", (*val).payload.float_val),
                ValueType::Bool => write!(f, "{}", (*val).payload.bool_val),
                ValueType::Nil => f.write_str("nil"),
                ValueType::String | ValueType::Symbol => {
                    f.write_str(&CStr::from_ptr((*val).payload.str_val).to_string_lossy())
                }
                ValueType::Keyword => {
                    write!(
                        f,
                        ":{}",
                        CStr::from_ptr((*val).payload.str_val).to_string_lossy()
                    )
                }
                ValueType::List => {
                    f.write_str("(")?;
                    let mut curr = val;
                    let mut first = true;
                    while !curr.is_null() && (*curr).type_ != ValueType::Nil {
                        if (*curr).type_ != ValueType::List {
                            write!(f, " . {}", ValueDisplay(curr))?;
                            break;
                        }

                        let list_data = (*curr).payload.list_val;
                        if list_data.is_null() {
                            break;
                        }

                        if !first {
                            f.write_str(" ")?;
                        }
                        write!(f, "{}", ValueDisplay((*list_data).car))?;
                        curr = (*list_data).cdr;
                        first = false;
                    }
                    f.write_str(")")
                }
                ValueType::Vector => {
                    f.write_str("[")?;
                    let vec_data = (*val).payload.vector_val;
                    if !vec_data.is_null() {
                        for i in 0..(*vec_data).len {
                            if i > 0 {
                                f.write_str(" ")?;
                            }
                            write!(f, "{}", ValueDisplay((*vec_data).data.get(i)))?;
                        }
                    }
                    f.write_str("]")
                }
                ValueType::Closure => {
                    if (*val)
                        .payload
                        .closure_val
                        .as_ref()
                        .and_then(crate::builtin_values::name)
                        .is_some()
                    {
                        f.write_str("<native-func>")
                    } else {
                        f.write_str("<user-func>")
                    }
                }
                ValueType::Channel => f.write_str("<channel>"),
                ValueType::Task => f.write_str("<task>"),
                ValueType::Ref => f.write_str("<ref>"),
                ValueType::Atom => f.write_str("<atom>"),
                ValueType::NativePtr => f.write_str("<native_ptr>"),
                ValueType::Error => write!(
                    f,
                    "<error {}>",
                    ValueDisplay((*val).payload.ptr_val as *mut DlispValue)
                ),
                ValueType::Map | ValueType::Set => {
                    let set = (*val).type_ == ValueType::Set;
                    f.write_str(if set { "#{" } else { "{" })?;
                    let map_data = (*val).payload.map_val;
                    if !map_data.is_null() {
                        for (i, (key, value)) in crate::maps::map_entries(map_data).enumerate() {
                            if i != 0 {
                                f.write_str(" ")?;
                            }
                            write!(f, "{}", ValueDisplay(key))?;
                            if !set {
                                write!(f, " {}", ValueDisplay(value))?;
                            }
                        }
                    }
                    f.write_str("}")
                }
            }
        }
    }
}
