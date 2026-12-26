//! Convert evaluated arguments to owned SQL values before crossing threads.
use super::*;

unsafe fn text(p: Ptr) -> Result<String> {
    unsafe {
        if (*p).type_ != ValueType::String {
            return Err(INVALID.into());
        }
        Ok(CStr::from_ptr((*p).payload.str_val)
            .to_str()
            .map_err(|_| INVALID)?
            .to_owned())
    }
}

unsafe fn vector(p: Ptr, max: usize) -> Result<Vec<Ptr>> {
    unsafe {
        if (*p).type_ != ValueType::Vector || (*(*p).payload.vector_val).len > max {
            return Err(INVALID.into());
        }
        Ok(crate::lists::vector_to_vec(p))
    }
}

unsafe fn input(sql: Ptr, params: Ptr) -> Result<Statement> {
    unsafe {
        let mut values = Vec::new();
        for p in vector(params, 999)? {
            let value = &*p;
            values.push(match value.type_ {
                ValueType::Int => Value::Integer(value.payload.int_val),
                ValueType::Float if value.payload.float_val.is_finite() => {
                    Value::Real(value.payload.float_val)
                }
                ValueType::Bool => Value::Integer(i64::from(value.payload.bool_val)),
                ValueType::Nil => Value::Null,
                ValueType::String => Value::Text(text(p)?),
                ValueType::Vector => {
                    let mut ticks = http_cancel::NativeLoop::default();
                    let mut bytes = Vec::new();
                    for n in vector(p, MAX_BYTES)? {
                        ticks.step()?;
                        if (*n).type_ != ValueType::Int {
                            return Err(INVALID.into());
                        }
                        bytes.push(u8::try_from((*n).payload.int_val).map_err(|_| INVALID)?);
                    }
                    Value::Blob(bytes)
                }
                _ => return Err(INVALID.into()),
            })
        }
        Ok(Statement {
            sql: text(sql)?,
            params: values,
        })
    }
}

/// # Safety
/// All argument pointers and their children must be live DLisp values.
pub unsafe fn parse(name: &str, args: &[Ptr]) -> Result<Request> {
    unsafe {
        let Some((&first, rest)) = args.split_first() else {
            return Err(INVALID.into());
        };
        if name == "db-open" && rest.is_empty() {
            return Ok(Request(Command::Open(text(first)?)));
        }
        if (*first).type_ != ValueType::Int {
            return Err(INVALID.into());
        }
        let id = (*first).payload.int_val;
        Ok(Request(match (name, rest) {
            ("db-close", []) => Command::Close(id),
            ("db-query" | "db-execute", [sql, params]) => {
                let mode = if name == "db-query" {
                    Mode::Query
                } else {
                    Mode::Execute
                };
                Command::Run(id, mode, vec![input(*sql, *params)?])
            }
            ("db-transaction", [batch]) => {
                let mut statements = Vec::new();
                for pair in vector(*batch, 256)? {
                    http_cancel::check()?;
                    let parts = vector(pair, 2)?;
                    let [sql, params] = parts.as_slice() else {
                        return Err(INVALID.into());
                    };
                    statements.push(input(*sql, *params)?);
                }
                if statements.is_empty() {
                    return Err(INVALID.into());
                }
                Command::Run(id, Mode::Transaction, statements)
            }
            _ => return Err(INVALID.into()),
        }))
    }
}

fn output(data: Output) -> Ptr {
    unsafe {
        match data {
            Output::Number(n) => crate::dlisp_make_int(n),
            Output::Closed => crate::dlisp_make_bool(true),
            Output::Batch(outputs) => {
                let out = crate::dlisp_make_vector(outputs.len());
                for item in outputs {
                    crate::dlisp_vector_push(out, output(item))
                }
                out
            }
            Output::Rows(names, rows) => {
                let out = crate::dlisp_make_vector(rows.len());
                for fields in rows {
                    let map = crate::dlisp_make_map();
                    for (k, v) in names.iter().zip(fields) {
                        let value = match v {
                            Value::Integer(n) => crate::dlisp_make_int(n),
                            Value::Real(x) => crate::dlisp_make_float(x),
                            Value::Null => crate::dlisp_make_nil(),
                            Value::Text(s) => gc_string(&s),
                            Value::Blob(bytes) => {
                                let data = crate::dlisp_make_vector(bytes.len());
                                for byte in bytes {
                                    crate::dlisp_vector_push(
                                        data,
                                        crate::dlisp_make_int(byte.into()),
                                    )
                                }
                                data
                            }
                        };
                        crate::maps::insert((*map).payload.map_val, gc_string(k), value);
                    }
                    crate::dlisp_vector_push(out, map);
                }
                out
            }
        }
    }
}

impl Reply {
    pub fn into_runtime(self) -> Ptr {
        output(self.0)
    }
}

pub(crate) unsafe fn dispatch(name: &str, args: &[Ptr]) -> Ptr {
    match unsafe { parse(name, args) }.and_then(Request::run) {
        Ok(reply) => reply.into_runtime(),
        Err(error) => raise_message(&error),
    }
}
