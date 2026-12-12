//! Keep this probe in its own test process so the thread that initializes
//! the runtime GC remains alive until all of the probe's JIT calls finish.

use dlisp_core::ast::Value;
use dlisp_core::interpreter::{Interpreter, default_env};
use dlisp_core::parser::parse;

#[tokio::test]
async fn test_match_map_pattern_parity() {
    let source = include_str!("../../example-lisp/match.lisp");
    let expected = parse("[42 1 1 1 :present :present 2 nil 2 nil 1 0]")
        .unwrap()
        .remove(0);

    for compiled in [false, true] {
        let mut interpreter = Interpreter::new();
        let mut env = default_env();
        for form in parse(source).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        let mut function = env.borrow().get("map-pattern-probe").unwrap();
        let Value::UserFunc { jit_code, .. } = &mut function else {
            panic!("map-pattern-probe must be a user function");
        };
        assert!(jit_code.is_some(), "map-pattern-probe must compile");
        if !compiled {
            *jit_code = None;
            env.borrow_mut().set("map-pattern-probe".into(), function);
        }
        let call = parse("(map-pattern-probe)").unwrap().remove(0);
        let result = interpreter.eval(call, &mut env).await.unwrap();
        assert_eq!(result, expected, "compiled={compiled}");
    }
}
