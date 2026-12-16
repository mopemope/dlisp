use dlisp_core::ast::Value;
use dlisp_core::interpreter::{Interpreter, default_env};
use dlisp_core::parser::parse;

/// The fixture has one named function and no user-defined callees. Removing
/// its compiled pointer therefore selects a pure interpreter execution.
async fn probe(body: &str, compiled: bool) -> Value {
    let mut interpreter = Interpreter::new();
    let mut env = default_env();
    for form in parse(&format!("(defun probe () {body})")).unwrap() {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    let mut function = env.borrow().get("probe").unwrap();
    match &mut function {
        Value::UserFunc { jit_code, .. } => {
            assert!(jit_code.is_some(), "fixture must actually compile: {body}");
            if !compiled {
                *jit_code = None;
            }
        }
        other => panic!("expected function, got {other:?}"),
    }
    env.borrow_mut().set("probe".into(), function);
    interpreter
        .eval(parse("(probe)").unwrap().remove(0), &mut env)
        .await
        .unwrap()
}

#[tokio::test]
async fn io_builtins_really_jit_and_match_pure_interpreter() {
    let path = format!("{}/../Cargo.toml", env!("CARGO_MANIFEST_DIR"));
    let cases = [
        (
            format!("(string-contains? (read-file \"{path}\") \"workspace\")"),
            Value::Bool(true),
        ),
        (format!("(file-exists? \"{path}\")"), Value::Bool(true)),
        (format!("(is-file? \"{path}\")"), Value::Bool(true)),
        (format!("(is-dir? \"{path}\")"), Value::Bool(false)),
        (
            format!("(try (list-dir \"{path}\") (catch e (error? e)))"),
            Value::Bool(true),
        ),
        (
            "(try (delete-file 1) (catch e (error? e)))".into(),
            Value::Bool(true),
        ),
        (
            "(get (sh \"printf ok\") :stdout)".into(),
            Value::String("ok".into()),
        ),
        (
            "(try (read-file 1) (catch e (error? e)))".into(),
            Value::Bool(true),
        ),
        (
            "(try (sh 1) (catch e (error? e)))".into(),
            Value::Bool(true),
        ),
    ];
    for (body, expected) in cases {
        for compiled in [false, true] {
            assert_eq!(
                probe(&body, compiled).await,
                expected,
                "compiled={compiled}: {body}"
            );
        }
    }
}

#[tokio::test]
async fn script_io_builtins_really_jit_and_match_pure_interpreter() {
    let dir = env!("CARGO_MANIFEST_DIR");
    let body = format!(
        r#"[(script-args)
             (try (script-args 1) (catch e (error-value e)))
             (try (read-line 1) (catch e (error-value e)))
             (try (read-stdin 1) (catch e (error-value e)))
             (try (write-file "{dir}" "hello") (catch e (error? e)))
             (try (write-file 1 "hello") (catch e (error-value e)))
             (try (write-file "{dir}" 1) (catch e (error-value e)))]"#
    );
    for compiled in [false, true] {
        assert_eq!(
            probe(&body, compiled).await,
            Value::Vector(vec![
                Value::List(vec![]),
                Value::String("script-args requires no arguments".into()),
                Value::String("read-line requires no arguments".into()),
                Value::String("read-stdin requires no arguments".into()),
                Value::Bool(true),
                Value::String("write-file first argument must be a string (path)".into()),
                Value::String("write-file second argument must be a string (content)".into()),
            ])
        );
    }
}

#[tokio::test]
async fn json_builtins_really_jit_and_match_pure_interpreter() {
    let body = r#"[(json-parse "null")
                    (json-parse "[true,false,-9223372036854775808,9223372036854775807,1.0,-0.0,5e-324]")
                    (json-parse (json-stringify {"日本語" ["雪" nil {"inner" []}]}))
                    (try (json-parse 1) (catch e (error? e)))
                    (try (json-parse) (catch e (error? e)))
                    (try (json-parse "[1,]") (catch e (error? e)))
                    (try (json-parse "[-9223372036854775809]") (catch e (error? e)))
                    (try (json-parse "18446744073709551616") (catch e (error? e)))
                    (try (json-parse "1e309") (catch e (error? e)))
                    (try (json-stringify 1 2) (catch e (error? e)))
                    (try (json-stringify {"nested" {:key 1}}) (catch e (error? e)))
                    (try (json-stringify (list 1)) (catch e (error? e)))
                    (try (json-stringify (* (json-parse "1e308") 2)) (catch e (error? e)))]"#;
    let expected = Value::Vector(
        [
            Value::Nil,
            Value::Vector(vec![
                Value::Bool(true),
                Value::Bool(false),
                Value::Integer(i64::MIN),
                Value::Integer(i64::MAX),
                Value::Float(1.0),
                Value::Float(-0.0),
                Value::Float(f64::from_bits(1)),
            ]),
            Value::Map(
                [(
                    Value::String("日本語".into()),
                    Value::Vector(vec![
                        Value::String("雪".into()),
                        Value::Nil,
                        Value::Map([(Value::String("inner".into()), Value::Vector(vec![]))].into()),
                    ]),
                )]
                .into(),
            ),
        ]
        .into_iter()
        .chain(std::iter::repeat_n(Value::Bool(true), 10))
        .collect(),
    );
    for compiled in [false, true] {
        assert_eq!(probe(body, compiled).await, expected, "compiled={compiled}");
    }
}

#[tokio::test]
async fn json_functions_are_callable_values_in_real_jit() {
    let body = r#"[(map json-parse ["1" "2"])
                   (map json-stringify [nil 1])
                   (let ((p json-parse)) (p "true"))
                   (let ((json-parse (lambda (s) :local))) (map json-parse ["0"]))
                   (try (map json-parse ["bad"]) (catch e (error? e)))
                   (try (reduce json-parse "0" ["1"]) (catch e (error-value e)))
                   (reduce json-parse "empty" [])]"#;
    let expected = Value::Vector(vec![
        Value::Vector(vec![Value::Integer(1), Value::Integer(2)]),
        Value::Vector(vec![
            Value::String("null".into()),
            Value::String("1".into()),
        ]),
        Value::Bool(true),
        Value::Vector(vec![Value::Keyword("local".into())]),
        Value::Bool(true),
        Value::String("json-parse requires exactly 1 argument".into()),
        Value::String("empty".into()),
    ]);
    for compiled in [false, true] {
        assert_eq!(probe(body, compiled).await, expected, "compiled={compiled}");
    }
}

#[tokio::test]
async fn json_map_validates_inputs_and_preserves_shapes_in_real_jit() {
    let body = r#"[(try (map json-parse 1) (catch e (error-value e)))
                   (try (map 1 ["1"]) (catch e (error-value e)))
                   (map json-parse (list "2" "1"))
                   (map json-parse ["2" "1"])
                   (map json-parse nil)
                   (map nil (list))
                   (map nil [])]"#;
    let expected = Value::Vector(vec![
        Value::String("map expects a list or vector as the second argument, got: 1".into()),
        Value::String("Value is not a function".into()),
        Value::List(vec![Value::Integer(2), Value::Integer(1)]),
        Value::Vector(vec![Value::Integer(2), Value::Integer(1)]),
        Value::Nil,
        Value::List(vec![]),
        Value::Vector(vec![]),
    ]);
    for compiled in [false, true] {
        assert_eq!(probe(body, compiled).await, expected, "compiled={compiled}");
    }
}

#[tokio::test]
async fn json_function_values_cross_the_jit_boundary() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    for form in
        parse("(defun use-json (callback) (map callback [\"1\"])) (defun get-json () json-parse)")
            .unwrap()
    {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    let eval_env = env.borrow();
    let function_code = |name| match eval_env.get(name) {
        Some(Value::UserFunc {
            jit_code: Some(code),
            ..
        }) => code as *const u8,
        _ => panic!("{name} must actually compile"),
    };
    let native = eval_env.get("json-parse").unwrap();
    let run = dlisp_core::jit_runner::run_jit_function;
    assert_eq!(
        unsafe {
            run(
                function_code("use-json"),
                1,
                false,
                std::slice::from_ref(&native),
            )
        },
        Some(Value::Vector(vec![Value::Integer(1)])),
    );
    assert_eq!(
        unsafe { run(function_code("get-json"), 0, false, &[]) },
        Some(native)
    );
}

#[tokio::test]
async fn script_io_jit_remains_available_after_local_tasks_and_unrelated_shadowing() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let forms = parse(
        "(defun probe () (if false (read-line) 42))
         (defun deliver (ch) (send ch 1))
         (defun write-file (path content) false)",
    )
    .unwrap();
    for form in forms {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    let mut probe = env.borrow().get("probe").unwrap();
    let Value::UserFunc { jit_code, body, .. } = &mut probe else {
        panic!("probe must be a user function");
    };
    assert!(jit_code.is_some());
    // Make the selected execution path visible without reusing compiler internals.
    *body = vec![Value::Integer(7)];
    env.borrow_mut().set("probe".into(), probe);

    let local = tokio::task::LocalSet::new();
    let eval = parse(
        "(let ((ch (chan)))
           (spawn deliver ch)
           (list (probe) (recv ch) (probe)))",
    )
    .unwrap()
    .remove(0);
    assert_eq!(
        local
            .run_until(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    interpreter.eval(eval, &mut env),
                )
                .await
            })
            .await
            .unwrap()
            .unwrap(),
        Value::List(vec![
            Value::Integer(7),
            Value::Integer(1),
            Value::Integer(42)
        ])
    );
    let spawn = parse("(spawn deliver (chan))").unwrap().remove(0);
    local
        .run_until(interpreter.eval(spawn, &mut env))
        .await
        .unwrap();
    drop(local);
    let call = parse("(probe)").unwrap().remove(0);
    assert_eq!(
        interpreter.eval(call, &mut env).await.unwrap(),
        Value::Integer(42)
    );
}

#[tokio::test]
async fn arithmetic_errors_really_jit_and_match_pure_interpreter() {
    let cases = [
        ("(+ 1 \"x\")", "Arguments must be numbers"),
        ("(+ \"x\")", "Arguments must be numbers"),
        ("(* \"x\")", "Arguments must be numbers"),
        ("(- \"x\")", "Arguments must be numbers"),
        ("(/ 1 0.0)", "Division by zero"),
        ("(% 1.0 -0.0)", "Division by zero"),
        ("(+ 9223372036854775807 1)", "Integer overflow"),
        ("(- -9223372036854775808 1)", "Integer overflow"),
        ("(* 9223372036854775807 2)", "Integer overflow"),
        ("(- -9223372036854775808)", "Integer overflow"),
        ("(/ -9223372036854775808 -1)", "Integer overflow"),
        ("(% -9223372036854775808 -1)", "Integer overflow"),
    ];
    for (expression, message) in cases {
        let body = format!("(try {expression} (catch e (error-value e)))");
        for compiled in [false, true] {
            assert_eq!(
                probe(&body, compiled).await,
                Value::String(message.into()),
                "compiled={compiled}: {body}"
            );
        }
    }
}

#[tokio::test]
async fn runtime_errors_escape_nested_callbacks_and_clear_pending_state() {
    for body in [
        "(try (try (/ 1 0)) (catch e (error-value e)))",
        "(try (let ((f (lambda () (/ 1 0)))) (f)) (catch e (error-value e)))",
        "(try (map (lambda (x) (/ 1 x)) (list 0 1)) (catch e (error-value e)))",
        "(try (filter (lambda (x) (/ 1 x)) (list 0 1)) (catch e (error-value e)))",
        "(try (reduce (lambda (acc x) (/ 1 x)) 0 (list 0 1)) (catch e (error-value e)))",
        "(try (some (lambda (x) (/ 1 x)) (list 0 1)) (catch e (error-value e)))",
        "(try (every (lambda (x) (/ 1 x)) (list 0 1)) (catch e (error-value e)))",
        "(try (find (lambda (x) (/ 1 x)) (list 0 1)) (catch e (error-value e)))",
        "(try (for-each (lambda (x) (/ 1 x)) (list 0 1)) (catch e (error-value e)))",
    ] {
        for compiled in [false, true] {
            assert_eq!(
                probe(body, compiled).await,
                Value::String("Division by zero".into())
            );
        }
    }
    let body = r#"(try (/ 1 0) (catch e nil))
                  (+ 2 3)
                  (try (throw "fresh") (catch e (error-value e)))"#;
    for compiled in [false, true] {
        assert_eq!(probe(body, compiled).await, Value::String("fresh".into()));
    }
}

#[tokio::test]
async fn numeric_results_and_boundaries_match_pure_interpreter() {
    for (body, expected) in [
        ("(+)", Value::Integer(0)),
        ("(*)", Value::Integer(1)),
        ("(+ 7)", Value::Integer(7)),
        ("(* 8)", Value::Integer(8)),
        ("(- 9)", Value::Integer(-9)),
        ("(/ 100 2 5)", Value::Integer(10)),
        ("(+ 1 2.5)", Value::Float(3.5)),
        ("(% 5.5 2)", Value::Float(1.5)),
        ("(+ 9223372036854775806 1)", Value::Integer(i64::MAX)),
        ("(- -9223372036854775807 1)", Value::Integer(i64::MIN)),
    ] {
        for compiled in [false, true] {
            assert_eq!(
                probe(body, compiled).await,
                expected,
                "compiled={compiled}: {body}"
            );
        }
    }
}

#[tokio::test]
async fn addition_uses_the_same_zero_identity_on_each_path() {
    for expression in ["(+ -0.0)", "(+ -0.0 -0.0)"] {
        for compiled in [false, true] {
            let Value::Float(value) = probe(expression, compiled).await else {
                panic!("expected float: {expression}");
            };
            assert_eq!(
                value.to_bits(),
                0.0_f64.to_bits(),
                "compiled={compiled}: {expression}"
            );
        }
    }
}

#[tokio::test]
async fn higher_order_invalid_collections_reach_catch() {
    let body = "[(try (every (lambda (x) x) 42) (catch e (error-value e)))
                 (try (some (lambda (x) x) 42) (catch e (error-value e)))
                 (try (find (lambda (x) x) 42) (catch e (error-value e)))
                 (try (for-each (lambda (x) x) 42) (catch e (error-value e)))
                 (try (filter (lambda (x) x) 42) (catch e (error-value e)))
                 (try (reduce (lambda (a x) a) 7 42) (catch e (error-value e)))]";
    let expected = ["every", "some", "find", "for-each", "filter", "reduce"]
        .into_iter()
        .map(|name| {
            let position = if name == "reduce" { "third" } else { "second" };
            Value::String(format!(
                "{name} expects a list or vector as the {position} argument, got: 42"
            ))
        })
        .collect();
    let expected = Value::Vector(expected);
    for compiled in [false, true] {
        assert_eq!(probe(body, compiled).await, expected, "compiled={compiled}");
    }
}

#[tokio::test]
async fn map_literal_keeps_overwritten_expressions_in_both_modes() {
    for compiled in [false, true] {
        for body in [
            "(try {:a (throw 42) :a 0} (catch e (error-value e)))",
            "(try {(throw 42) (throw 1) :b (throw 2)} (catch e (error-value e)))",
            "(get {(+ 1 1) 0 2 42 2.0 3} 2)",
            "(get (get '{:a {:b (throw 1) :b 42}} :a) :b)",
        ] {
            assert_eq!(probe(body, compiled).await, Value::Integer(42), "{body}");
        }
    }
}
