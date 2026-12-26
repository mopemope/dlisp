use super::registry::{FormFuture, SpecialForm};
use crate::ast::Value;
use crate::builtins::{
    io::blocking,
    json::{from_json, to_json},
};
use crate::environment::Environment;
use crate::interpreter::Interpreter;
use dlisp_runtime::http_cancel::NativeLoop;
use dlisp_runtime::records::{Format, Operation, Step};
use std::cell::RefCell;
use std::rc::Rc;

pub(super) struct RecordForm(pub Operation, pub Format);

/// Share the same classification for compiled calls, closure analysis and
/// deciding whether synchronous record I/O would stall another local task.
pub(crate) fn stream_operation(name: &str) -> Option<Operation> {
    let (operation, format) = name.split_once('-')?;
    if !matches!(format, "json-lines" | "csv" | "tsv") {
        return None;
    }
    match operation {
        "reduce" => Some(Operation::Reduce),
        "map" => Some(Operation::Map),
        "filter" => Some(Operation::Filter),
        "generate" => Some(Operation::Generate),
        _ => None,
    }
}

fn string(value: &Value) -> Option<&str> {
    if let Value::String(text) = value {
        Some(text)
    } else {
        None
    }
}

impl SpecialForm for RecordForm {
    fn call<'a>(
        &self,
        interpreter: &'a mut Interpreter,
        args: &'a [Value],
        env: &'a mut Rc<RefCell<Environment>>,
    ) -> FormFuture<'a> {
        let Self(op, format) = *self;
        Box::pin(async move {
            let [func, second, path] = args else {
                return Err(format!("{} requires exactly 3 arguments", op.name_for(format)).into());
            };
            let func = interpreter.eval(func.clone(), env).await?;
            let mut acc = interpreter.eval(second.clone(), env).await?;
            let path = interpreter.eval(path.clone(), env).await?;
            let count = if let Value::Integer(n) = &acc {
                Some(*n)
            } else {
                None
            };
            let plan = op.plan_for(format, string(&acc), count, string(&path))?;
            let mut step = blocking(move || plan.start()).await?;
            loop {
                let (stream, value) = match step {
                    Step::Done(end) => {
                        let n = blocking(move || end.commit()).await?;
                        return Ok(Some(if op == Operation::Reduce {
                            acc
                        } else {
                            Value::Integer(n)
                        }));
                    }
                    Step::Row(stream, value) => (stream, value),
                };
                let row = from_json(value, &mut NativeLoop::default())?;
                let output = match op {
                    Operation::Reduce => {
                        acc = interpreter.apply(func.clone(), vec![acc, row], env).await?;
                        None
                    }
                    Operation::Filter => {
                        let keep = interpreter
                            .apply(func.clone(), vec![row.clone()], env)
                            .await?;
                        keep.is_truthy().then_some(row)
                    }
                    Operation::Map | Operation::Generate => {
                        Some(interpreter.apply(func.clone(), vec![row], env).await?)
                    }
                };
                let record = output
                    .as_ref()
                    .map(|item| to_json(item, 0, &mut NativeLoop::default()))
                    .transpose()
                    .map_err(|e| stream.encode_error(e))?;
                step = blocking(move || stream.advance(record)).await?;
            }
        })
    }
}
