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
    print!(
        "{}",
        ValueDisplay {
            value: val,
            closure_label: "<closure>",
        }
    );
    let _ = writeln!(out);
    let _ = out.flush();
}

/// Renders an argument in an error message using Lisp value syntax.
///
/// # Safety
/// `value` must be null or point to a valid runtime value.
pub(crate) unsafe fn format_error_argument(value: *mut DlispValue) -> String {
    ValueDisplay {
        value,
        closure_label: "<user-func>",
    }
    .to_string()
}

struct ValueDisplay {
    value: *mut DlispValue,
    closure_label: &'static str,
}

impl ValueDisplay {
    fn nested(&self, value: *mut DlispValue) -> Self {
        Self { value, ..*self }
    }
}

impl fmt::Display for ValueDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let val = self.value;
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
                            write!(f, " . {}", self.nested(curr))?;
                            break;
                        }

                        let list_data = (*curr).payload.list_val;
                        if list_data.is_null() {
                            break;
                        }

                        if !first {
                            f.write_str(" ")?;
                        }
                        write!(f, "{}", self.nested((*list_data).car))?;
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
                            write!(f, "{}", self.nested(*(*vec_data).data.add(i)))?;
                        }
                    }
                    f.write_str("]")
                }
                ValueType::Closure => {
                    if (*val)
                        .payload
                        .closure_val
                        .as_ref()
                        .and_then(crate::json::JsonFunction::from_closure)
                        .is_some()
                    {
                        f.write_str("<native-func>")
                    } else {
                        f.write_str(self.closure_label)
                    }
                }
                ValueType::Channel => f.write_str("<channel>"),
                ValueType::Atom => f.write_str("<atom>"),
                ValueType::NativePtr => f.write_str("<native_ptr>"),
                ValueType::Error => write!(
                    f,
                    "<error {}>",
                    self.nested((*val).payload.ptr_val as *mut DlispValue)
                ),
                ValueType::Map => {
                    f.write_str("{")?;
                    let map_data = (*val).payload.map_val;
                    if !map_data.is_null() {
                        let elements = (*map_data).elements;
                        let mut first = true;
                        for i in 0..(*map_data).cap {
                            if let Some((key, value)) = *elements.add(i) {
                                if !first {
                                    f.write_str(" ")?;
                                }
                                write!(f, "{} {}", self.nested(key), self.nested(value))?;
                                first = false;
                            }
                        }
                    }
                    f.write_str("}")
                }
            }
        }
    }
}
