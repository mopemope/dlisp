use dlisp_core::ast::Value;
use dlisp_core::interpreter::{Interpreter, default_env};
use dlisp_core::parser::parse;

#[tokio::test]
async fn lambda_bindings_match_in_the_interpreter_and_jit() {
    let source = include_str!("fixtures/lambda_bindings.lisp");
    for compiled in [false, true] {
        let mut interpreter = Interpreter::new();
        let mut env = default_env();
        for form in parse(source).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }

        for (name, expected) in [
            ("lambda-binding-probe", "[7 nil 7 8 41 9 40]"),
            ("mutable-binding-probe", "[41 2 [3 21 4 true 4] [1 5 5]]"),
            ("binding-syntax-probe", "[7 2]"),
            ("parameter-binding-probe", "[2 2 7 7 [9 5] 10]"),
        ] {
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

            let call = if name == "parameter-binding-probe" {
                parse("(parameter-binding-probe 1 6 7)").unwrap().remove(0)
            } else {
                Value::List(vec![Value::Symbol(name.into())])
            };
            let result = interpreter.eval(call, &mut env).await.unwrap();
            let expected = parse(expected).unwrap().remove(0);
            assert_eq!(result, expected, "{name}, compiled={compiled}");
        }
    }
}
