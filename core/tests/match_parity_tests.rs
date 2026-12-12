//! Keep this probe in its own test process so the thread that initializes
//! the runtime GC remains alive until all of the probe's JIT calls finish.

use dlisp_core::ast::Value;
use dlisp_core::interpreter::{Interpreter, default_env};
use dlisp_core::parser::parse;

#[tokio::test]
async fn test_match_map_pattern_parity() {
    let source = include_str!("../../example-lisp/match.lisp");
    for compiled in [false, true] {
        let mut interpreter = Interpreter::new();
        interpreter.max_eval_depth = 256;
        let mut env = default_env();
        for form in parse(source).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for (name, expected) in [
            ("match-binding-probe", "[1 42 42]"),
            (
                "map-pattern-probe",
                "[42 1 1 1 :present :present 2 nil 2 nil 1 0]",
            ),
            (
                "map-pattern-key-probe",
                "[[:ok 1] [7 1] [:ok :ok :ok 0] [3 12] :key-error]",
            ),
            ("map-pattern-wide-probe", ":wide-ok"),
        ] {
            let mut function = env.borrow().get(name).unwrap();
            let Value::UserFunc { jit_code, body, .. } = &mut function else {
                panic!("{name} must be a user function");
            };
            assert!(jit_code.is_some(), "{name} must compile");
            if compiled {
                // An interpreter fallback would return nil, even if a JIT
                // pointer exists for the function.
                body.clear();
            } else {
                *jit_code = None;
            }
            env.borrow_mut().set(name.into(), function);
            let expected = parse(expected).unwrap().remove(0);
            let call = Value::List(vec![Value::Symbol(name.into())]);
            let result = interpreter.eval(call, &mut env).await.unwrap();
            assert_eq!(result, expected, "{name}, compiled={compiled}");
        }
        for name in ["map-pattern-pick", "map-pattern-pick-nested"] {
            let mut function = env.borrow().get(name).unwrap();
            let Value::UserFunc { jit_code, .. } = &mut function else {
                panic!("{name} must be a user function");
            };
            assert!(jit_code.is_some(), "{name} must compile");
            if !compiled {
                *jit_code = None;
                env.borrow_mut().set(name.into(), function);
            }
        }
        let call = parse("(let ((f (map-pattern-pick)) (g (map-pattern-pick-nested))) [(f) (g)])")
            .unwrap()
            .remove(0);
        let result = interpreter.eval(call, &mut env).await.unwrap();
        assert_eq!(
            result,
            Value::Vector(vec![Value::Integer(42), Value::Integer(43)]),
            "compiled={compiled}",
        );
    }
}
