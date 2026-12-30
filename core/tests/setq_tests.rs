//! Regression coverage for the removal of the assignment special form.
use dlisp_core::ast::Value;
use dlisp_core::interpreter::{default_env, default_interpreter};
use dlisp_core::parser::parse;

#[tokio::test]
async fn removed_assignment_cannot_update_bindings_or_run_its_arguments() {
    let mut interpreter = default_interpreter();
    let mut env = default_env();
    for form in parse(
        "(defvar n 1) (defvar seen (atom false))
                       (defmacro old () '(setq n 7))",
    )
    .unwrap()
    {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    for source in [
        "(setq n (reset! seen true))",
        "(let ((n 1)) (setq n 2))",
        "((lambda (x) (setq x 2)) 1)",
        "(eval '(setq n 8))",
        "(old)",
    ] {
        let error = interpreter
            .eval(parse(source).unwrap().remove(0), &mut env)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("setq"), "{source}: {error}");
    }
    let result = interpreter
        .eval(parse("[n (deref seen)]").unwrap().remove(0), &mut env)
        .await
        .unwrap();
    assert_eq!(result.to_string(), "[1 false]");
}

#[tokio::test]
async fn former_assignment_name_is_an_ordinary_symbol_including_in_jit() {
    let mut interpreter = default_interpreter();
    let mut env = default_env();
    assert!(interpreter.forms.get("setq").is_none());
    let mut result = Value::Nil;
    for form in parse("(defun check (setq) (setq 6 7)) (check *)").unwrap() {
        result = interpreter.eval(form, &mut env).await.unwrap();
    }
    assert!(matches!(
        env.borrow().get("check"),
        Some(Value::UserFunc {
            jit_code: Some(_),
            ..
        })
    ));
    assert_eq!(result, Value::Integer(42));
}
