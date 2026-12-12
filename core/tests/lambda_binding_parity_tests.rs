use dlisp_core::ast::Value;
use dlisp_core::interpreter::{Interpreter, default_env};
use dlisp_core::parser::parse;

#[tokio::test]
async fn lambda_bindings_match_in_the_interpreter_and_jit() {
    let source = include_str!("fixtures/lambda_bindings.lisp");
    let expected = parse("[7 nil 7 8 41 9 40]").unwrap().remove(0);
    for compiled in [false, true] {
        let mut interpreter = Interpreter::new();
        let mut env = default_env();
        for form in parse(source).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }

        let name = "lambda-binding-probe";
        let mut function = env.borrow().get(name).unwrap();
        let Value::UserFunc { jit_code, body, .. } = &mut function else {
            panic!("{name} must be a user function");
        };
        if compiled {
            assert!(jit_code.is_some(), "{name} must compile");
            body.clear();
        } else {
            *jit_code = None;
        }
        env.borrow_mut().set(name.into(), function);

        let call = parse("(lambda-binding-probe)").unwrap().remove(0);
        let result = interpreter.eval(call, &mut env).await.unwrap();
        assert_eq!(result, expected, "compiled={compiled}");
    }
}
