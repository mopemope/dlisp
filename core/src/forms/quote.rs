use crate::ast::Value;
use crate::environment::Environment;
use crate::eval_failure::EvalFailure;
use crate::forms::registry::SpecialForm;
use crate::interpreter::Interpreter;
use futures::future::LocalBoxFuture;
use std::cell::RefCell;
use std::rc::Rc;

pub struct QuoteForm;

impl SpecialForm for QuoteForm {
    fn call<'a>(
        &self,
        interpreter: &'a mut Interpreter,
        args: &'a [Value],
        _env: &'a mut Rc<RefCell<Environment>>,
    ) -> LocalBoxFuture<'a, Result<Option<Value>, EvalFailure>> {
        Box::pin(async move {
            let [arg] = args else {
                return Err("quote requires exactly 1 argument".to_string().into());
            };
            Ok(Some(if interpreter.building_syntax {
                arg.clone()
            } else {
                arg.clone().into_data()
            }))
        })
    }
}
