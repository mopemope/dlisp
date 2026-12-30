use dlisp_core::ast::Value;
use dlisp_core::interpreter::{Interpreter, default_env};
use dlisp_core::parser::parse;

/// Evaluates `code` through the default interpreter, which JIT-compiles
/// eligible `defun`s. These tests pin interpreter/JIT parity for compiled
/// builtins whose runtime FFI previously diverged from the evaluator.
async fn eval_code(code: &str) -> Value {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let vals = parse(code).unwrap();
    let mut last_val = Value::Nil;
    for val in vals {
        last_val = interpreter.eval(val, &mut env).await.unwrap();
    }
    last_val
}

/// Controlled fixture: both user functions are checked, then all compiled
/// pointers are removed for the interpreter run. The probe calls no other
/// user-defined functions, so it cannot retain a compiled nested callee.
async fn eval_path_probe(compiled: bool, argument: i64) -> Value {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    for form in parse(include_str!("../../example-lisp/path_parity.lisp")).unwrap() {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    for name in ["path-probe", "main"] {
        let mut function = env.borrow().get(name).expect("fixture function missing");
        match &mut function {
            Value::UserFunc { jit_code, .. } => {
                assert!(
                    jit_code.is_some(),
                    "{name} must compile before parity testing"
                );
                if !compiled {
                    *jit_code = None;
                }
            }
            other => panic!("{name} is not a function: {other:?}"),
        }
        env.borrow_mut().set(name.to_string(), function);
    }
    interpreter
        .eval(
            Value::list(vec![
                Value::Symbol("path-probe".to_string()),
                Value::Integer(argument),
            ]),
            &mut env,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn test_explicit_interpreter_and_jit_paths_match_expected_values() {
    for compiled in [false, true] {
        assert_eq!(eval_path_probe(compiled, 3).await, Value::Integer(11));
        assert_eq!(
            eval_path_probe(compiled, -1).await,
            Value::Keyword("neg".to_string())
        );
    }
}

#[tokio::test]
async fn inequality_negates_numeric_equality_in_nested_collections() {
    for compiled in [false, true] {
        let mut interpreter = Interpreter::new();
        let mut env = default_env();
        let source = "(defun compare ()
            [(= 1 1.0) (/= 1 1.0) (/= [1] [1.0])
             (/= (list 1) (list 1.0)) (/= {:v [1]} {:v [1.0]}) (/= 2 3)])";
        interpreter
            .eval(parse(source).unwrap().remove(0), &mut env)
            .await
            .unwrap();
        let mut function = env.borrow().get("compare").unwrap();
        let Value::UserFunc { jit_code, body, .. } = &mut function else {
            unreachable!()
        };
        assert!(jit_code.is_some());
        if compiled {
            body.clear();
        } else {
            *jit_code = None;
        }
        env.borrow_mut().set("compare".into(), function);
        let result = interpreter
            .eval(parse("(compare)").unwrap().remove(0), &mut env)
            .await
            .unwrap();
        assert_eq!(
            result,
            parse("[true false false false false true]")
                .unwrap()
                .remove(0)
        );
    }
}

#[tokio::test]
async fn test_jit_eq_deep_collection_equality() {
    // Deep equality on lists and vectors inside a JIT-compiled function
    assert_eq!(
        eval_code(
            "(defun f () (= (list 1 2) (list 1 2)))
             (f)"
        )
        .await,
        Value::Bool(true)
    );

    assert_eq!(
        eval_code(
            "(defun f () (= (vector 1 2) (vector 1 2)))
             (f)"
        )
        .await,
        Value::Bool(true)
    );

    assert_eq!(
        eval_code(
            "(defun f () (= (list 1 (list 2 3)) (list 1 (list 2 3))))
             (f)"
        )
        .await,
        Value::Bool(true)
    );

    assert_eq!(
        eval_code(
            "(defun f () (= (list 1 2) (list 1 3)))
             (f)"
        )
        .await,
        Value::Bool(false)
    );
}

#[tokio::test]
async fn test_jit_nth_supports_lists() {
    // nth over a list inside a JIT-compiled function must not abort
    assert_eq!(
        eval_code(
            "(defun f (xs) (nth xs 1))
             (f (list 7 8 9))"
        )
        .await,
        Value::Integer(8)
    );

    // Out-of-range yields nil in compiled code
    assert_eq!(
        eval_code(
            "(defun f (xs) (nth xs 10))
             (f (vector 1 2 3))"
        )
        .await,
        Value::Nil
    );
}

#[tokio::test]
async fn test_collection_lookup_interpreter_and_jit_paths() {
    for compiled in [false, true] {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        let code = r#"
            (defun lookup-probe ()
              [(get [1] 2 99)
               (get [1] -1 99)
               (get [1] :key 99)
               (get [nil] 0 99)
               (nth nil 0)
               (nth [1] 2)
               (nth (list 1) 2)
               (try (nth [1] -1) (catch e (error-value e)))
               (try (nth [1] ["key"]) (catch e (error-value e)))
               (try (nth 42 0) (catch e (error-value e)))
               (get (list) 0 99)
               (try (nth [1] (list)) (catch e (error-value e)))
               (try (get [(throw "vector")] 0 99) (catch e (error-value e)))
               (try (get {(throw "map-key") (throw "never")} :key 99)
                    (catch e (error-value e)))
               (try (get {:key (throw "map-value")} :key 99)
                    (catch e (error-value e)))
               (let ((counter (atom 0)))
                 [(try (get (list (nth [1] -1) (reset! counter 1)) 0 99)
                       (catch e (error-value e)))
                  (deref counter)])])
            (defun failing-nth (counter)
              (reset! counter (+ (deref counter) 1))
              (nth [1] -1)
              (reset! counter 100))
        "#;
        for form in parse(code).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for name in ["lookup-probe", "failing-nth"] {
            let mut function = env.borrow().get(name).expect("fixture missing");
            let Value::UserFunc { jit_code, .. } = &mut function else {
                panic!("{name} must be a user function");
            };
            assert!(jit_code.is_some(), "{name} must compile");
            if !compiled {
                *jit_code = None;
                env.borrow_mut().set(name.to_string(), function);
            }
        }
        let result = interpreter
            .eval(parse("(lookup-probe)").unwrap().remove(0), &mut env)
            .await
            .unwrap();
        assert_eq!(
            result,
            Value::vector(vec![
                Value::Integer(99),
                Value::Integer(99),
                Value::Integer(99),
                Value::Nil,
                Value::Nil,
                Value::Nil,
                Value::Nil,
                Value::String("nth: index cannot be negative".into()),
                Value::String("nth: index must be integer, got [key]".into()),
                Value::String("nth: expected collection, got 42".into()),
                Value::Integer(99),
                Value::String("nth: index must be integer, got nil".into()),
                Value::String("vector".into()),
                Value::String("map-key".into()),
                Value::String("map-value".into()),
                Value::vector(vec![
                    Value::String("nth: index cannot be negative".into()),
                    Value::Integer(0),
                ]),
            ])
        );

        let source = r#"
            (let ((counter (atom 0)))
              [(try (failing-nth counter) (catch e (error-value e)))
               (deref counter)])
        "#;
        let form = parse(source).unwrap().remove(0);
        let result = interpreter.eval(form, &mut env).await.unwrap();
        assert_eq!(
            result,
            Value::vector(vec![
                Value::String("nth: index cannot be negative".into()),
                Value::Integer(1),
            ])
        );
    }
}

#[tokio::test]
async fn test_jit_higher_order_supports_vectors() {
    // map preserves vector shape
    assert_eq!(
        eval_code(
            "(defun f (xs) (map (lambda (x) (+ x 1)) xs))
             (f (vector 1 2 3))"
        )
        .await,
        Value::vector(vec![
            Value::Integer(2),
            Value::Integer(3),
            Value::Integer(4)
        ])
    );

    // filter treats Int 0 as falsy, matching interpreter truthiness
    assert_eq!(
        eval_code(
            "(defun f (xs) (filter (lambda (x) x) xs))
             (f (vector 0 1 2))"
        )
        .await,
        Value::vector(vec![Value::Integer(1), Value::Integer(2)])
    );

    // reduce folds over vectors
    assert_eq!(
        eval_code(
            "(defun f (xs) (reduce (lambda (a b) (+ a b)) 0 xs))
             (f (vector 1 2 3))"
        )
        .await,
        Value::Integer(6)
    );
}

#[tokio::test]
async fn test_jit_vector_literal_construction() {
    // Vector literals lowered by codegen must build correctly at runtime
    assert_eq!(
        eval_code(
            "(defun f () (vector 1 2 3))
             (f)"
        )
        .await,
        Value::vector(vec![
            Value::Integer(1),
            Value::Integer(2),
            Value::Integer(3)
        ])
    );
}

#[tokio::test]
async fn test_jit_while_loop() {
    // Accumulation loop with explicit state inside a JIT-compiled function
    assert_eq!(
        eval_code(
            "(defun f (n)
               (let ((acc (atom 0)) (i (atom 0)))
                 (while (< (deref i) n)
                   (reset! acc (+ (deref acc) (deref i)))
                   (reset! i (+ (deref i) 1)))
                 (deref acc)))
             (f 5)"
        )
        .await,
        Value::Integer(10)
    );

    // while evaluates to the last body value of the final iteration
    assert_eq!(
        eval_code(
            "(defun f ()
               (let ((i (atom 0)))
                 (while (< (deref i) 3)
                   (reset! i (+ (deref i) 1))
                   (* (deref i) 10))))
             (f)"
        )
        .await,
        Value::Integer(30)
    );

    // A false condition on entry yields nil without running the body
    assert_eq!(
        eval_code(
            "(defun f ()
               (while nil
                 42))
             (f)"
        )
        .await,
        Value::Nil
    );
}

#[tokio::test]
async fn test_jit_dotimes_loop() {
    assert_eq!(
        eval_code(
            "(defun f (n)
               (let ((acc (atom 0)))
                 (dotimes (k n)
                   (reset! acc (+ (deref acc) k)))
                 (deref acc)))
             (f 5)"
        )
        .await,
        Value::Integer(10)
    );

    // Zero iterations bind nothing and return nil
    assert_eq!(
        eval_code(
            "(defun f ()
               (dotimes (k 0)
                 42))
             (f)"
        )
        .await,
        Value::Nil
    );
}

#[tokio::test]
async fn closures_keep_their_iteration_and_share_only_explicit_state() {
    // Only a string crosses the JIT boundary, even if a callback throws.
    let source = "(defun probe () (try
        (let ((saved (local-cell nil)) (shared (atom 0)) (keys (local-cell {})))
          (dotimes (i 3)
            (keys (assoc (keys) (lambda () i) i))
            (if (= i 0) (saved (lambda () [i (deref shared)]))))
          (reset! shared 9)
          (let ((first ((saved))))
            (dolist (i [10 20])
              (if (= i 10) (saved (lambda () (lambda () i)))))
            (loop [i 0 f nil]
              (if (= i 0)
                  (recur 1 (lambda () i))
                  (str [first (((saved))) (f) i (count (keys))])))))
        (catch e :unexpected)))";
    for compiled in [false, true] {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        interpreter
            .eval(parse(source).unwrap().remove(0), &mut env)
            .await
            .unwrap();
        let mut function = env.borrow().get("probe").unwrap();
        let Value::UserFunc { jit_code, body, .. } = &mut function else {
            unreachable!()
        };
        assert!(jit_code.is_some(), "probe must compile");
        if compiled {
            body.clear();
        } else {
            *jit_code = None;
        }
        env.borrow_mut().set("probe".into(), function);
        let got = interpreter
            .eval(parse("(probe)").unwrap().remove(0), &mut env)
            .await
            .unwrap();
        assert_eq!(got.to_string(), "[[0 9] 10 0 1 3]", "compiled={compiled}");
    }
}

#[tokio::test]
async fn dotimes_shadowing_does_not_change_the_iteration_count() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let source = "(defun probe ()
                     (let ((sum (atom 0)))
                       (dotimes (i 3)
                         (reset! sum (+ (deref sum) i))
                         (let ((i 10)) (reset! sum (+ (deref sum) i))))
                       (deref sum)))";
    let form = parse(source).unwrap().remove(0);
    interpreter.eval(form, &mut env).await.unwrap();
    let Some(Value::UserFunc {
        jit_code: Some(_), ..
    }) = env.borrow().get("probe")
    else {
        panic!("probe must compile");
    };
    let call = parse("(probe)").unwrap().remove(0);
    assert_eq!(
        interpreter.eval(call, &mut env).await.unwrap(),
        Value::Integer(33)
    );
}

#[tokio::test]
async fn test_jit_dolist_loop() {
    // Lists and vectors iterate identically
    assert_eq!(
        eval_code(
            "(defun f (xs)
               (let ((acc (atom 0)))
                 (dolist (x xs)
                   (reset! acc (+ (deref acc) x)))
                 (deref acc)))
             (f '(1 2 3))"
        )
        .await,
        Value::Integer(6)
    );

    assert_eq!(
        eval_code(
            "(defun f (xs)
               (let ((acc (atom 0)))
                 (dolist (x xs)
                   (reset! acc (+ (deref acc) x)))
                 (deref acc)))
             (f (vector 4 5))"
        )
        .await,
        Value::Integer(9)
    );
}

#[tokio::test]
async fn test_dolist_input_type_checks_match_interpreter() {
    let code = r#"
        (defun dolist-probe (input)
          (let ((evaluations (atom 0)) (total (atom 0)))
            (let ((result
                    (try
                      (dolist (x (progn
                                   (reset! evaluations (+ (deref evaluations) 1))
                                   input))
                        (reset! total (+ (deref total) x)))
                      (catch e (error-value e)))))
              [result (deref evaluations) (deref total)])))
    "#;
    let error = Value::String("dolist requires a list or vector to iterate over".into());
    for compiled in [false, true] {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        for form in parse(code).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        let mut function = env.borrow().get("dolist-probe").unwrap();
        let Value::UserFunc { jit_code, .. } = &mut function else {
            panic!("dolist-probe must be a user function");
        };
        assert!(jit_code.is_some(), "dolist-probe must compile");
        if !compiled {
            *jit_code = None;
            env.borrow_mut().set("dolist-probe".into(), function);
        }

        for (input, result, total) in [
            (r#""""#, error.clone(), 0),
            (r#""abc""#, error.clone(), 0),
            ("{}", error.clone(), 0),
            ("{:key 1}", error.clone(), 0),
            ("1", error.clone(), 0),
            ("false", error.clone(), 0),
            ("'(1 2)", Value::Nil, 3),
            ("'()", Value::Nil, 0),
            ("[3 4]", Value::Nil, 7),
            ("[]", Value::Nil, 0),
            ("nil", Value::Nil, 0),
        ] {
            let source = format!("(dolist-probe {input})");
            let form = parse(&source).unwrap().remove(0);
            assert_eq!(
                interpreter.eval(form, &mut env).await.unwrap(),
                Value::vector(vec![result, Value::Integer(1), Value::Integer(total)]),
                "compiled={compiled}, input={input}"
            );
        }
    }
}

#[tokio::test]
async fn test_jit_higher_order_predicates() {
    // some returns the first truthy result (arithmetic keeps the result
    // type stable across interpreter and compiled paths)
    assert_eq!(
        eval_code(
            "(defun f (xs) (some (lambda (x) (- x 2)) xs))
             (f '(5 6))"
        )
        .await,
        Value::Integer(3)
    );

    assert_eq!(
        eval_code(
            "(defun f (xs) (some (lambda (x) (- x 2)) xs))
             (f '(2 2))"
        )
        .await,
        Value::Nil
    );

    // every is vacuously true and short-circuits on falsy results
    assert_eq!(
        eval_code(
            "(defun f (xs) (every (lambda (x) (> x 0)) xs))
             (f '(1 2 3))"
        )
        .await,
        Value::Bool(true)
    );

    assert_eq!(
        eval_code(
            "(defun f (xs) (every (lambda (x) (> x 0)) xs))
             (f '(1 -2 3))"
        )
        .await,
        Value::Bool(false)
    );

    // find returns the element, not the predicate result
    assert_eq!(
        eval_code(
            "(defun f (xs) (find (lambda (x) (> x 2)) xs))
             (f '(1 2 3 4))"
        )
        .await,
        Value::Integer(3)
    );

    // for-each returns nil
    assert_eq!(
        eval_code(
            "(defun f (xs) (for-each (lambda (x) x) xs))
             (f '(1 2 3))"
        )
        .await,
        Value::Nil
    );
}

#[tokio::test]
async fn test_jit_gate_accepts_let_loops_and_higher_order_forms() {
    // Regression: the JIT gate used to reject functions containing `let`
    // bindings, `lambda` parameters, or env-unbound compiled builtins
    // (map/filter/some/...), silently falling back to the interpreter.
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let code = r#"
        (defun sum-with-let (xs)
          (let ((acc (atom 0)))
            (dolist (x xs)
              (reset! acc (+ (deref acc) x)))
            (deref acc)))
        (defun map-inc (xs)
          (map (lambda (x) (+ x 1)) xs))
        (sum-with-let '(1 2 3))
        (map-inc '(1 2))
    "#;
    for val in parse(code).unwrap() {
        interpreter.eval(val, &mut env).await.unwrap();
    }

    for name in ["sum-with-let", "map-inc"] {
        match env.borrow().get(name) {
            Some(Value::UserFunc { jit_code, .. }) => {
                assert!(jit_code.is_some(), "{} should be JIT-compiled", name);
            }
            other => panic!("{} should be a user function, got {:?}", name, other),
        }
    }
}

#[tokio::test]
async fn test_match_expansion_stays_jit_eligible() {
    // `match` lowers to if/let plus compiled builtins, so a defun whose body
    // uses it must still be eagerly JIT-compiled instead of silently falling
    // back to the interpreter.
    let code = r#"(require "core")
                   (defun f (v)
                     (match v
                       (42 :answer)
                       ([a b] (+ a b))
                       ((n :when (> n 0)) :pos)
                       (_ :other)))"#;
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    for val in parse(code).unwrap() {
        interpreter.eval(val, &mut env).await.unwrap();
    }
    match env.borrow().get("f") {
        Some(Value::UserFunc {
            jit_code: Some(_), ..
        }) => {}
        _ => panic!("match-using defun should be JIT-compiled"),
    }
}

#[tokio::test]
async fn test_jit_match_semantics() {
    // Same function as above, exercised through the compiled call path.
    // Guards are not type-checked, so numeric guards pair with `number?`.
    assert_eq!(
        eval_code(
            r#"(require "core")
                (defun f (v)
                  (match v
                    (42 :answer)
                    ([a b] (+ a b))
                    ((n :when (and (number? n) (> n 0))) :pos)
                    (_ :other)))
                (list (f 42) (f [3 4]) (f 5) (f :zz))"#
        )
        .await,
        Value::list(vec![
            Value::Keyword("answer".to_string()),
            Value::Integer(7),
            Value::Keyword("pos".to_string()),
            Value::Keyword("other".to_string()),
        ])
    );

    // Sequence patterns with `&rest` and map patterns on the compiled path.
    assert_eq!(
        eval_code(
            r#"(require "core")
                (defun tail-of (xs) (match xs ([a &rest r] r)))
                (defun point-y (m) (match m ({:y y} y)))
                (list (tail-of [1 2 3]) (point-y {:x 9 :y 4}))"#
        )
        .await,
        Value::list(vec![
            Value::vector(vec![Value::Integer(2), Value::Integer(3)]),
            Value::Integer(4),
        ])
    );
}

#[tokio::test]
async fn test_jit_try_throw_catch() {
    // Basic throw/catch inside a JIT-compiled function.
    assert_eq!(
        eval_code(
            r#"(defun f () (try (throw 42) (catch e (error-value e))))
               (f)"#
        )
        .await,
        Value::Integer(42)
    );

    // The caught value is an error marker on the compiled path, same as the
    // interpreter.
    assert_eq!(
        eval_code(
            r#"(defun f () (try (throw :tagged) (catch e (type-of e))))
               (f)"#
        )
        .await,
        Value::String("error".to_string())
    );

    assert_eq!(
        eval_code(
            r#"(defun f () (try (throw "boom") (catch e (error? e))))
               (f)"#
        )
        .await,
        Value::Bool(true)
    );

    // No-throw path returns the body value.
    assert_eq!(
        eval_code(
            r#"(defun f () (try (* 2 21) (catch e :never)))
               (f)"#
        )
        .await,
        Value::Integer(42)
    );
}

#[tokio::test]
async fn test_jit_throw_across_call_boundary() {
    // A throw inside a callee propagates through the compiled caller into
    // the caller's try.
    assert_eq!(
        eval_code(
            r#"(defun thrower () (throw "deep"))
               (defun middle () (thrower) :not-reached)
               (defun f () (try (middle) (catch e (error-value e))))
               (f)"#
        )
        .await,
        Value::String("deep".to_string())
    );

    // Throw inside a JIT-compiled callee reached from a top-level try.
    assert_eq!(
        eval_code(
            r#"(defun thrower (v) (throw v))
               (try (thrower :kw) (catch e (error-value e)))"#
        )
        .await,
        Value::Keyword("kw".to_string())
    );
}

#[tokio::test]
async fn test_jit_throw_in_lambda_propagates() {
    // A throw inside a lambda escapes the lambda and is caught by the
    // enclosing function's try (indirect call sentinel propagation).
    assert_eq!(
        eval_code(
            r#"(defun f ()
                 (let ((g (lambda () (throw :from-lambda))))
                   (try (g) (catch e (error-value e)))))
               (f)"#
        )
        .await,
        Value::Keyword("from-lambda".to_string())
    );
}

#[tokio::test]
async fn test_jit_try_inside_loop() {
    // try/throw interacting with while-loop lowering and cell updates.
    assert_eq!(
        eval_code(
            r#"(defun f (n)
                 (let ((i (atom 0)) (caught (atom 0)))
                   (while (< (deref i) n)
                     (try (if (= (% (deref i) 2) 0) (throw :even) (deref i))
                          (catch e (reset! caught (+ (deref caught) 1))))
                     (reset! i (+ (deref i) 1)))
                   (deref caught)))
               (f 10)"#
        )
        .await,
        Value::Integer(5)
    );
}

#[tokio::test]
async fn test_jit_try_body_stops_at_throw() {
    // Expressions after a throw in the body never run.
    assert_eq!(
        eval_code(
            r#"(defun f ()
                 (try (println "before") (throw :after) (println "unreachable")
                      (catch e (error-value e))))
               (f)"#
        )
        .await,
        Value::Keyword("after".to_string())
    );
}

#[tokio::test]
async fn test_jit_nested_try() {
    // Inner try catches first; rethrow reaches the outer try.
    assert_eq!(
        eval_code(
            r#"(defun f ()
                 (try
                   (try (throw :inner) (catch e (throw (error-value e))))
                   (catch e2 (error-value e2))))
               (f)"#
        )
        .await,
        Value::Keyword("inner".to_string())
    );
}

#[tokio::test]
async fn test_jit_uncaught_throw_surfaces_at_call() {
    // An uncaught throw inside a compiled function surfaces as a catchable
    // error at the interpreter call site instead of re-running the body.
    assert_eq!(
        eval_code(
            r#"(defun f () (throw 7))
               (try (f) (catch e (error-value e)))"#
        )
        .await,
        Value::Integer(7)
    );
}

#[tokio::test]
async fn test_jit_gate_compiles_try_catch() {
    // Guards against the JIT gate silently rejecting functions containing
    // try/catch (e.g. by misreading the `(catch var ...)` clause as a call
    // to an unbound `catch`): such defuns must stay compiled, otherwise
    // the compiled-path tests above would quietly exercise the interpreter.
    let env = default_env();
    let mut interpreter = Interpreter::new();
    let code = r#"
        (defun f () (try (throw 42) (catch e (error-value e))))
        (defun g (n) (try (if (< n 0) (throw :neg) (* n n)) (catch e (error-value e))))
        (defun h () (try (try (throw :in)) (catch e (error-value e))))
        (defun k () (try (+ 1 2)))
    "#;
    for val in parse(code).unwrap() {
        interpreter.eval(val, &mut env.clone()).await.unwrap();
    }
    for name in ["f", "g", "h", "k"] {
        match env.borrow().get(name) {
            Some(Value::UserFunc { jit_code, .. }) => {
                assert!(jit_code.is_some(), "{name} should be JIT-compiled");
            }
            other => panic!("{name} is not a UserFunc: {other:?}"),
        }
    }
}

#[tokio::test]
async fn test_jit_try_catch_inside_lambda() {
    // A try/catch inside a lambda must not misidentify `catch` and the
    // catch variable as free variables of the lambda (which would emit
    // unresolvable symbol imports and break JIT/AOT compilation).
    assert_eq!(
        eval_code(
            r#"(defun f (x) (+ x 1))
               (map (lambda (y) (try (f y) (catch e :caught))) '(1 2))"#
        )
        .await,
        Value::list(vec![Value::Integer(2), Value::Integer(3)])
    );

    // The lambda-captured try still catches.
    assert_eq!(
        eval_code(
            r#"(defun f ()
                 (let ((g (lambda () (try (throw :in) (catch e (error-value e))))))
                   (g)))
               (f)"#
        )
        .await,
        Value::Keyword("in".to_string())
    );
}

#[tokio::test]
async fn test_jit_hof_throws_are_caught_for_every_helper() {
    // Regression for the parity-map limitation that was fixed: throws
    // inside higher-order builtins must reach the enclosing compiled `try`
    // (the runtime helpers return the throw sentinel; the lowerings escape
    // on it), matching the interpreter's special forms. Covers all seven
    // helper shapes inside compiled code.
    for (name, call) in [
        ("map", "(map (lambda (x) (throw 1)) '(1 2))"),
        ("filter", "(filter (lambda (x) (throw 1)) '(1 2))"),
        ("reduce", "(reduce (lambda (a b) (throw 1)) 0 '(1 2))"),
        ("some", "(some (lambda (x) (throw 1)) '(1 2))"),
        ("every", "(every (lambda (x) (throw 1)) '(1 2))"),
        ("find", "(find (lambda (x) (throw 1)) '(1 2))"),
        ("for-each", "(for-each (lambda (x) (throw 1)) '(1 2))"),
    ] {
        let code = format!(
            "(defun catcher-{name} () (try {call} (catch e (error-value e))))\n(catcher-{name})"
        );
        let result = eval_code_compiled(&code, &format!("catcher-{name}")).await;
        assert_eq!(
            result,
            Value::Integer(1),
            "{name} must propagate the callback throw"
        );
    }
}

#[tokio::test]
async fn test_jit_hof_throw_without_catch_reports_dlisp_throw() {
    // Uncaught: the sentinel escapes the compiled function, and the JIT
    // boundary must convert it to the catchable DLISP_THROW failure just
    // like an ordinary uncaught throw.
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    for form in parse(
        r#"(defun swallower () (map (lambda (x) (throw 1)) '(1 2)))
           (swallower)"#,
    )
    .unwrap()
    {
        match interpreter.eval(form, &mut env).await {
            Ok(_) => {}
            Err(failure) => {
                let msg = failure.to_string();
                assert!(
                    msg.contains("DLISP_THROW"),
                    "uncaught HOF throw must surface as DLISP_THROW, got: {msg}"
                );
                return;
            }
        }
    }
    panic!("the uncaught throw must be reported as an error, not return a value");
}

#[tokio::test]
async fn test_jit_hof_catch_does_not_poison_later_throws() {
    // Goroutine-equivalent regression: after a caught higher-order throw
    // (which used to leave the pending flag set), an unrelated genuine
    // throw must still surface on the compiled path.
    let result = eval_code_compiled(
        r#"(defun swallower () (try (for-each (lambda (x) (throw 1)) '(1 2)) (catch e :handled)))
           (defun thrower () (throw :real))
           (defun sink () (try (thrower) (catch e (error-value e))))
           (swallower)
           (sink)"#,
        "sink",
    )
    .await;
    assert_eq!(result, Value::Keyword("real".to_string()));
}

/// Evaluates `code` and asserts that `fn_name` was JIT-compiled by the
/// eager `defun` gate, so a silent interpreter fallback cannot fake a pass.
async fn eval_code_compiled(code: &str, fn_name: &str) -> Value {
    eval_code_with_compiled_functions(code, &[fn_name]).await
}

async fn eval_code_with_compiled_functions(code: &str, names: &[&str]) -> Value {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let mut last_val = Value::Nil;
    for val in parse(code).unwrap() {
        last_val = interpreter.eval(val, &mut env).await.unwrap();
    }
    for &fn_name in names {
        let function = env.borrow().get(fn_name).expect("function must exist");
        let Value::UserFunc { jit_code, .. } = function else {
            panic!("{fn_name} is not a UserFunc: {function:?}");
        };
        assert!(jit_code.is_some(), "{fn_name} must be JIT-compiled");
    }
    last_val
}

#[tokio::test]
async fn computed_call_heads_run_once_before_arguments() {
    let source = r#"(defun probe ()
        (let ((n (atom 0)))
          [((do (reset! n (+ (deref n) 1)) -) (do (reset! n (* (deref n) 3)) (deref n)) 1)
           (try ((throw :head) (reset! n 99)) (catch e (error-value e)))
           (try ((lambda (x) x)) (catch e :arity))
           (deref n)]))"#;
    assert_probe_paths(source, "[2 :head :arity 3]").await;
}

#[tokio::test]
async fn sequence_helpers_match_in_interpreter_and_jit() {
    assert_probe_paths(
        include_str!("fixtures/sequence_paths.lisp"),
        "[nil nil [nil] [3] :hit 4 5 false 6 [4 5] (3 5) 0 6 4.5 8 :overflow :type]",
    )
    .await;
}

async fn assert_probe_paths(source: &str, expected: &str) {
    for compiled in [false, true] {
        let mut interpreter = Interpreter::new();
        let mut env = default_env();
        interpreter
            .eval(parse(source).unwrap().remove(0), &mut env)
            .await
            .unwrap();
        let mut function = env.borrow().get("probe").unwrap();
        let Value::UserFunc { jit_code, body, .. } = &mut function else {
            unreachable!()
        };
        assert!(jit_code.is_some());
        if compiled {
            body.clear();
        } else {
            *jit_code = None;
        }
        env.borrow_mut().set("probe".into(), function);
        assert_eq!(
            interpreter
                .eval(parse("(probe)").unwrap().remove(0), &mut env)
                .await
                .unwrap(),
            parse(expected).unwrap().remove(0)
        );
    }
}

#[tokio::test]
async fn computed_call_heads_preserve_returned_and_captured_closures() {
    let result = eval_code_compiled(
        "(defun make ()
           (let ((saved (local-cell nil)))
             ((lambda (f) (saved f)) (lambda () 7))
             [(saved) ((lambda (x) (lambda () x)) 9)]))
         (let ((fs (make))) [((nth fs 0)) ((nth fs 1))])",
        "make",
    )
    .await;
    assert_eq!(result, parse("[7 9]").unwrap().remove(0));
}

#[tokio::test]
async fn computed_call_heads_track_writes_through_forwarded_callbacks() {
    for invocation in [
        "((lambda (f) (f)) (lambda () (saved (lambda () 42))))",
        "((lambda (f) (try (f (lambda () 42)) (catch e nil))) (lambda (x) (saved x)))",
        "(((lambda () (lambda () (saved (lambda () 42))))))",
        "(((lambda (f) (lambda () (f))) (lambda () (saved (lambda () 42)))))",
        "(try (((lambda () (lambda (x) (saved x)))) (lambda () 42)) (catch e nil))",
        "(((nth [(lambda () (lambda () (saved (lambda () 42))))] 0)))",
        "((lambda (f) ((f))) (lambda () (lambda () (saved (lambda () 42)))))",
        "((apply (lambda () (lambda () (saved (lambda () 42)))) nil))",
        "((nth (map (lambda (x) (lambda () (saved (lambda () x)))) [42]) 0))",
    ] {
        let source = format!(
            "(defun probe (counter)
               (let ((saved (local-cell nil)))
                 (reset! counter (+ 1 (deref counter)))
                 {invocation}
                 (saved)))
             (let ((n (atom 0))) [((probe n)) (deref n)])"
        );
        assert_eq!(
            eval_code_compiled(&source, "probe").await,
            parse("[42 1]").unwrap().remove(0)
        );
    }
}

#[tokio::test]
async fn test_jit_hof_throw_is_caught_by_enclosing_try() {
    // The callback's throw must escape the higher-order builtin and reach
    // the enclosing compiled `try`, matching the interpreter's special
    // forms. `map` is the representative case; every helper shape is pinned
    // at the runtime FFI level in dlisp_runtime's verify tests.
    let result = eval_code_compiled(
        r#"(defun catcher () (try (map (lambda (x) (throw 1)) '(1 2)) (catch e (error-value e))))
           (catcher)"#,
        "catcher",
    )
    .await;
    assert_eq!(result, Value::Integer(1));
}

#[tokio::test]
async fn test_jit_hof_throw_paths_match_interpreter() {
    // The same program must produce the same caught value on the compiled
    // path and on the interpreter path (jit cleared).
    let code =
        r#"(defun catcher () (try (map (lambda (x) (throw 1)) '(1 2)) (catch e (error-value e))))"#;
    {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        for form in parse(code).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        let mut function = env.borrow().get("catcher").expect("fixture");
        match &mut function {
            Value::UserFunc { jit_code, .. } => {
                assert!(jit_code.is_some(), "catcher must be JIT-compiled");
                *jit_code = None;
            }
            other => panic!("catcher is not a function: {other:?}"),
        }
        env.borrow_mut().set("catcher".to_string(), function);
        let result = interpreter
            .eval(
                Value::list(vec![Value::Symbol("catcher".to_string())]),
                &mut env,
            )
            .await
            .unwrap();
        assert_eq!(result, Value::Integer(1));
    }
}

#[tokio::test]
async fn test_maps_interpreter_and_jit_paths() {
    let source = r#"
        (defun map-probe ()
          (let ((m (hash-map true nil false :false nil :nil [1] :vector [1.0] :float
                             (list) :empty-list '(a) :list {:x nil} :map)))
            [(= true true) (= true false) (= {:x nil} {:x nil})
             (= {:x nil} {:y nil}) (= {:x 1} {:x 1.0}) (= {1 :x} {1.0 :x})
             (get m true :absent) (get m false :absent) (get m nil :absent)
             (get m [1] :absent) (get m [1.0] :absent) (get m (list) :absent)
             (get m '(a) :absent) (get m {:x nil} :absent)
             (get (hash-map (hash-map :a 1 :b nil) :value) (hash-map :b nil :a 1) :absent)
             (get (hash-map {:a 1} :int) {:a 1.0} :absent)
             (get (hash-map 0.0 :positive -0.0 :negative) -0.0 :absent)
             (contains? m true) (contains? m [1.0]) (contains? m :missing)
             (contains? [nil] 0) (contains? [nil] 0.0)
             (contains? [nil] -1) (contains? [nil] 1)
             (contains? nil 0) (contains? '(1) 0)
             (vals nil) (vals {}) (vals {:x nil}) (cdr (conj (vals nil) :x))
             (= (dissoc m true nil [1] :absent) (dissoc m [1] nil true))
             (contains? (dissoc m [1]) [1]) (contains? m [1])
             (= (dissoc m) m) (dissoc nil :x) (dissoc 9 :x)
             (= (merge) {}) (= (merge nil nil) {})
             (= (merge m nil {true :overwritten} {true nil :new 1})
                (assoc (assoc m true nil) :new 1))
             (= (select-keys m [true :missing true [1.0]]) (hash-map true nil [1.0] :float))
             (= (select-keys m (list nil [1])) (hash-map nil :nil [1] :vector))
             (= (select-keys m nil) {}) (= (select-keys m (list)) {}) (select-keys nil 1)
             (try (vals 1) (catch e (error-value e)))
             (try (merge {} 1) (catch e (error-value e)))
             (try (select-keys 1 []) (catch e (error-value e)))
             (try (select-keys {} 1) (catch e (error-value e)))
             (let ((merge (lambda () 42))) (merge))
             (let ((vals (lambda () 7))) (let ((f (lambda () (vals)))) (f)))
             (try (let ((contains? nil)) (contains? {})) (catch e (error-value e)))
             (contains? (hash-map (list) 1) (reverse (list)))
             (let ((f (lambda () 1)) (g (lambda () 1))) (contains? (hash-map f 7) g))
             (let* ((f (lambda () 1)) (g (lambda () 1))) (contains? (hash-map f 7) g))
             (let ((make (lambda () (lambda () 1))))
               (let ((f (make)) (g (make))) (contains? (hash-map f 7) g)))]))
    "#;
    let expected = parse(
        r#"
        [true false true false true false
         nil :false :nil :vector :float :empty-list :list :map :value :absent :negative
         true true false true false false false false false
         () () (nil) nil
         true false true true nil 9
         true true true true true true true nil
         "vals requires a map argument"
         "merge arguments must be maps or nil"
         "select-keys first argument must be a map or nil"
         "select-keys second argument must be a list, vector or nil"
         42 7 "Value is not a function" true true false false]
    "#,
    )
    .unwrap()
    .remove(0);
    for compiled in [false, true] {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        for form in parse(source).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        let mut function = env.borrow().get("map-probe").unwrap();
        let Value::UserFunc { jit_code, .. } = &mut function else {
            panic!("map-probe must be a user function");
        };
        if compiled {
            assert!(jit_code.is_some(), "map-probe must compile");
        } else {
            *jit_code = None;
            env.borrow_mut().set("map-probe".into(), function);
        }
        let result = interpreter
            .eval(parse("(map-probe)").unwrap().remove(0), &mut env)
            .await
            .unwrap();
        assert_eq!(result, expected, "compiled={compiled}");
    }
}

#[tokio::test]
async fn test_closure_map_return_runs_side_effects_once() {
    let result = eval_code(
        r#"(defun make-probe-map (counter)
             (reset! counter (+ (deref counter) 1))
             (dissoc (hash-map :f (lambda () 17))))
           (let ((counter (atom 0)))
             (let ((m (make-probe-map counter)))
               (let ((f (get m :f))) [(deref counter) (f)])))"#,
    )
    .await;
    assert_eq!(
        result,
        Value::vector(vec![Value::Integer(1), Value::Integer(17)])
    );
}

#[tokio::test]
async fn test_local_call_returning_closure_runs_side_effects_once() {
    for body in [
        "(let ((mk (lambda () (lambda () 7)))) (mk))",
        "(let* ((mk (lambda () (lambda () 7))) (alias mk)) (alias))",
    ] {
        let code = format!(
            "(defun make-probe (counter)
               (reset! counter (+ (deref counter) 1))
               {body})
             (let ((counter (atom 0)))
               (let ((f (make-probe counter)))
                 [(deref counter) (f)]))"
        );
        assert_eq!(
            eval_code(&code).await,
            Value::vector(vec![Value::Integer(1), Value::Integer(7)]),
            "{body}"
        );
    }
}

#[tokio::test]
async fn test_closure_argument_returns_through_compiled_helpers() {
    let definitions = r#"
        (defun make-probe (counter)
          (reset! counter (+ (deref counter) 1))
          (forward (lambda () 7)))
        (defun forward (x) (collect 0 {:f [x]}))
        (defun collect (ignored &rest xs) (first xs))
        (defun identity-probe (x) x)
        (defun make-direct (counter)
          (reset! counter (+ (deref counter) 1))
          (identity-probe (lambda () 11)))
        (defun call-it (f x) (f x))
        (defun make-indirect () (call-it identity-probe (lambda () 13)))
        (defun make-local ()
          (let ((pass (lambda (x) x))) (pass (lambda () 17))))
        (defun numeric-probe () (identity-probe 23))
    "#;
    for compiled in [false, true] {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        for form in parse(definitions).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for name in [
            "make-probe",
            "forward",
            "collect",
            "identity-probe",
            "make-direct",
            "call-it",
            "make-indirect",
            "make-local",
            "numeric-probe",
        ] {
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
        let probe = parse(
            "(let ((counter (atom 0)))
               (let* ((f (make-direct counter))
                      (m (make-probe counter))
                      (g (get (get m :f) 0))
                      (h (make-indirect))
                      (i (make-local)))
                 [(deref counter) (f) (g) (h) (i) (numeric-probe)]))",
        )
        .unwrap()
        .remove(0);
        let result = interpreter.eval(probe, &mut env).await.unwrap();
        assert_eq!(result, parse("[2 11 7 13 17 23]").unwrap().remove(0));
    }
}

#[tokio::test]
async fn test_closure_return_dependencies_in_control_flow() {
    let cases = [
        ("cond", "(cond (x))", "(make-probe counter)"),
        (
            "branch-cell-update",
            "(let ((v (local-cell nil))) (if true (v x) nil) (v))",
            "(make-probe counter)",
        ),
        (
            "captured-cell-update",
            "(let* ((v (local-cell nil)) (read-v (lambda () (v)))) (v x) (read-v))",
            "(make-probe counter)",
        ),
        (
            "captured-else-cell-update",
            "(let* ((v (local-cell nil)) (read-v (lambda () (v))))
               (if false (v nil) (let ((spare nil)) (v x)))
               (let ((v (local-cell nil))) (read-v)))",
            "(make-probe counter)",
        ),
        ("loop-empty", "(loop () x)", "(make-probe counter)"),
        ("loop-init", "(loop (z x) z)", "(make-probe counter)"),
        (
            "loop-captured-write",
            "(loop [i (local-cell 1)] (let ((write (lambda () (i (lambda () 7))))) (write) (i)))",
            "(make-probe counter)",
        ),
        (
            "captured-write-argument",
            "(let ((i (local-cell nil))) (let ((write (lambda (v) (i v)))) (write x) (i)))",
            "(make-probe counter)",
        ),
        (
            "loop-recur",
            "(loop [z nil] (if z z (recur x)))",
            "(make-probe counter)",
        ),
        (
            "loop-prefix",
            "(loop [a nil b nil tick 0]
               (when (< tick 2) (let ((next x)) (recur next a (+ tick 1))))
               b)",
            "(make-probe counter)",
        ),
        (
            "catch-implicit",
            "(let ((err (lambda () 9))) (try (throw x) (catch err err)))",
            "(error-value (make-probe counter))",
        ),
        (
            "catch-unwrap",
            "(try (if x (throw x)) 0 (catch err (error-value err)))",
            "(make-probe counter)",
        ),
        (
            "catch-helper",
            "(try (raise-probe x) (catch err (error-value err)))",
            "(make-probe counter)",
        ),
    ];
    let expected = parse("[1 7]").unwrap().remove(0);
    let mut results = Vec::new();
    for (name, body, binding) in cases {
        let program = format!(
            "(defun raise-probe (x) (throw x))
             (defun pass-probe (x) {body})
             (defun make-probe (counter)
               (reset! counter (+ (deref counter) 1))
               (pass-probe (lambda () 7)))
             (let ((counter (atom 0)))
               (let ((f {binding})) [(deref counter) (f)]))"
        );
        for compiled in [false, true] {
            let mut env = default_env();
            let mut interpreter = Interpreter::new();
            let mut forms = parse(&program).unwrap();
            let probe = forms.pop().unwrap();
            for form in forms {
                interpreter.eval(form, &mut env).await.unwrap();
            }
            for name in ["raise-probe", "pass-probe", "make-probe"] {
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
            let result = interpreter.eval(probe, &mut env).await;
            if result.as_ref().ok() != Some(&expected) {
                results.push((name, compiled, result));
            }
        }
    }
    assert!(
        results.is_empty(),
        "expected [1 7] in each case, got {results:?}"
    );
}

#[tokio::test]
async fn test_spawned_task_uses_closure_return_information() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut env = default_env();
            let mut interpreter = Interpreter::new();
            for form in parse(
                "(defun pass (x) x)
                 (defun make-probe (counter)
                   (reset! counter (+ (deref counter) 1))
                   (pass (lambda () 42)))",
            )
            .unwrap()
            {
                interpreter.eval(form, &mut env).await.unwrap();
            }
            assert!(matches!(
                env.borrow().get("make-probe"),
                Some(Value::UserFunc {
                    jit_code: Some(_),
                    ..
                })
            ));
            let form = parse(
                "(let ((ch (chan)) (counter (atom 0)))
                   (spawn (lambda ()
                     (send ch (try (let ((f (make-probe counter))) (f))
                                   (catch e (error-value e))))))
                   (let ((value (recv ch))) [(deref counter) value]))",
            )
            .unwrap()
            .remove(0);
            let value = interpreter.eval(form, &mut env).await.unwrap();
            assert_eq!(value, parse("[1 42]").unwrap().remove(0));
        })
        .await;
}

#[tokio::test]
async fn test_distinct_named_closure_factories_remain_distinct_map_keys() {
    let result = eval_code(
        r#"(defun make-first () (lambda () 7))
           (defun make-second () (lambda () 7))
           [(get (hash-map make-first :first) make-first)
            (contains? (hash-map make-first :first) make-second)]"#,
    )
    .await;
    assert_eq!(
        result,
        Value::vector(vec![Value::Keyword("first".into()), Value::Bool(false)])
    );
}

#[tokio::test]
async fn jit_callers_follow_reassigned_dependencies() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    for form in parse("(defun target () 1) (defun caller () (target)) (defun indirect () (caller))")
        .unwrap()
    {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    for name in ["target", "caller", "indirect"] {
        let Some(Value::UserFunc { jit_code, .. }) = env.borrow().get(name) else {
            panic!("missing {name}");
        };
        assert!(jit_code.is_some(), "{name} must compile");
    }
    let mut value = Value::Nil;
    for form in parse("(defun target () 7) (indirect)").unwrap() {
        value = interpreter.eval(form, &mut env).await.unwrap();
    }
    assert_eq!(value, Value::Integer(7));
}

#[tokio::test]
async fn located_throw_uses_jit_call_site_without_changing_the_caught_value() {
    use dlisp_core::parser::parse_with_source;

    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let source = "(defun fail () (throw :boom))\n(try (fail) (catch e (error-value e)))\n  (fail)";
    let mut forms = parse_with_source("calls", source).unwrap().into_iter();
    interpreter
        .eval_located(forms.next().unwrap(), &mut env)
        .await
        .unwrap();
    let Value::UserFunc { jit_code, .. } = env.borrow().get("fail").unwrap() else {
        panic!()
    };
    assert!(jit_code.is_some());
    assert_eq!(
        interpreter
            .eval_located(forms.next().unwrap(), &mut env)
            .await
            .unwrap(),
        Value::Keyword("boom".into())
    );
    let failure = interpreter
        .eval_located(forms.next().unwrap(), &mut env)
        .await
        .unwrap_err();
    assert_eq!(failure.to_string(), "DLISP_THROW");
    assert!(
        failure
            .diagnostic("Error", interpreter.last_error.as_ref())
            .starts_with("calls:3:3: Error:")
    );
}

#[tokio::test]
async fn jit_retry_preserves_locations_when_a_dependency_is_rebound() {
    use dlisp_core::parser::parse_with_source;

    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let source = "(defun main ()\n  (later))\n(defun later () 1)\n(defun later () unknown)";
    for form in parse_with_source("retry", source).unwrap() {
        interpreter.eval_located(form, &mut env).await.unwrap();
    }
    let Value::UserFunc { jit_code, .. } = env.borrow().get("main").unwrap() else {
        panic!()
    };
    assert!(jit_code.is_some(), "forward call must compile on retry");
    let failure = interpreter.run_main(&mut env).await.unwrap_err();
    assert_eq!(failure.to_string(), "Undefined symbol: unknown");
    assert!(
        failure
            .diagnostic("Error", None)
            .starts_with("retry:4:17: Error:")
    );
}

#[tokio::test]
async fn collection_callback_closures_cross_the_interpreter_boundary_once() {
    for body in [
        "(nth (map-indexed (lambda (i x) (lambda () x)) [7]) 0)",
        "(get (map-vals (lambda (v) (lambda () v)) {:k 7}) :k)",
        "(first (keys (map-keys (lambda (k) (lambda () k)) {7 1})))",
        "(get (update {} :x (lambda (old f) f) (lambda () 7)) :x)",
        "(let ((f (local-cell nil))) (map-vals (lambda (v) (f (lambda () v))) {:x 7}) (f))",
        "(try (map-indexed (lambda (i x) (throw (lambda () x))) [7]) (catch e (error-value e)))",
        "(first (first (zip [(lambda () 7)] [1])))",
        "(let ((f (local-cell nil))) (map-indexed (cond (true (lambda (i x) (f (lambda () x))))) [7]) (f))",
        "(let* ((f (local-cell nil)) (g (lambda (i x) (f (lambda () x))))) (map-indexed (nth [g] 0) [7]) (f))",
        "(try (map-indexed (cond (true (lambda (i x) (throw (lambda () x))))) [7]) (catch e (error-value e)))",
        "(let ((f (local-cell nil))) (map-indexed (let ((v 7)) (lambda (i x) (f (lambda () v)))) [1]) (f))",
        "(let ((f (local-cell nil))) (map-indexed (progn (lambda (i x) (f (lambda () x)))) [7]) (f))",
        "(let ((f (local-cell nil))) (map-indexed (if true (lambda (i x) (f (lambda () x))) (lambda (i x) nil)) [7]) (f))",
    ] {
        let code = format!(
            "(defun make-callback (counter)
               (reset! counter (+ 1 (deref counter)))
               {body})
             (let* ((counter (atom 0)) (f (make-callback counter)))
               [(deref counter) (f)])"
        );
        assert_eq!(
            eval_code(&code).await,
            parse("[1 7]").unwrap().remove(0),
            "{body}"
        );
    }
}

#[tokio::test]
async fn collection_helpers_preserve_callback_throws_and_captured_writes() {
    let value = eval_code(
        r#"(require "core")
           (defun each-index (f) (map-indexed f [7]))
           (defun maker ()
             (try (each-index (lambda (i x) (throw (lambda () x))))
                  (catch e (error-value e))))
           (defun from-keep ()
             (try (keep (lambda (x) (throw (lambda () x))) [8])
                  (catch e (error-value e))))
           (defun stored ()
             (let ((f (local-cell nil)))
               (keep-indexed (lambda (i x) (f (lambda () (+ i x)))) [9])
               (f)))
           (let ((f (maker)) (g (from-keep)) (h (stored))) [(f) (g) (h)])"#,
    )
    .await;
    assert_eq!(value, parse("[7 8 9]").unwrap().remove(0));
}

#[tokio::test]
async fn collection_callback_can_throw_a_function_from_its_arguments() {
    let value = eval_code(
        r#"(require "core")
           (defun relay (f x) (f x) nil)
           (defun from-index () (keep-indexed (lambda (i x) (throw x)) [(lambda () 7)]) nil)
           (defun from-relay () (relay (lambda (x) (throw x)) (lambda () 8)) nil)
           (let ((f (try (from-index) (catch e (error-value e))))
                 (g (try (from-relay) (catch e (error-value e)))))
             [(f) (g)])"#,
    )
    .await;
    assert_eq!(value, parse("[7 8]").unwrap().remove(0));
}

#[tokio::test]
async fn collection_callbacks_check_builtins_in_the_callee_environment() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    for form in parse(
        "(defun middle () (reduce + 2 [3]))
         (defvar saved +)
         (defun + (a b) (* a b))",
    )
    .unwrap()
    {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    let Some(Value::UserFunc { jit_code, .. }) = env.borrow().get("middle") else {
        panic!("missing middle");
    };
    assert!(jit_code.is_some());
    let expr = parse("(let ((+ saved)) (defun outer () (middle)) [(middle) (outer)])")
        .unwrap()
        .remove(0);
    let result = interpreter.eval(expr, &mut env).await.unwrap();
    assert_eq!(result, parse("[6 6]").unwrap().remove(0));
}

#[tokio::test]
async fn collection_callback_factories_preserve_thrown_functions() {
    let value = eval_code(
        r#"(defun choose (x) x)
           (defun factory () (lambda (i x) (throw (lambda () x))))
           (defun from-arg ()
             (map-indexed (choose (lambda (i x) (throw (lambda () x)))) [7]) nil)
           (defun from-factory () (map-indexed (factory) [8]) nil)
           (let ((f (try (from-arg) (catch e (error-value e))))
                 (g (try (from-factory) (catch e (error-value e)))))
             [(f) (g)])"#,
    )
    .await;
    assert_eq!(value, parse("[7 8]").unwrap().remove(0));
}

#[tokio::test]
async fn agent_tools_compile_and_preserve_escaping_callbacks() {
    let mut interpreter = Interpreter::new();
    let mut env = default_env();
    for form in parse(r#"(require "core")
        (defun spread (f xs) (apply f xs))
        (defun ordered (xs) (sort-by count xs))
        (defun make () (apply (lambda (x) (lambda () x)) [7]))
        (defun caught () (try (apply (lambda (x) (throw x)) [(lambda () 8)]) (catch e (error-value e))))
        (defun stored () (let ((g (local-cell nil))) (apply (lambda (x y) (g y)) [0 (lambda () 9)]) (g)))"#).unwrap() {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    for name in ["spread", "ordered", "mapcat", "reduce-kv", "error-data"] {
        assert!(
            matches!(
                env.borrow().get(name),
                Some(Value::UserFunc {
                    jit_code: Some(_),
                    ..
                })
            ),
            "{name}"
        );
    }
    let expr = parse("(let ((f (make)) (g (caught)) (h (stored))) [(spread + [2 3]) (f) (g) (h)])")
        .unwrap()
        .remove(0);
    assert_eq!(
        interpreter.eval(expr, &mut env).await.unwrap(),
        parse("[5 7 8 9]").unwrap().remove(0)
    );
}

#[tokio::test]
async fn agent_apply_preserves_writes_through_forwarded_functions() {
    for args in [
        "[(lambda () (g (lambda () 9)))]",
        "(lambda () (g (lambda () 9))) nil",
    ] {
        let code = format!(
            "(defun invoke (f) (f))
            (defun make (counter) (let ((g (local-cell nil)))
                (reset! counter (+ 1 (deref counter)))
                (apply invoke {args}) (g)))
            (let* ((counter (atom 0)) (h (make counter))) [(h) (deref counter)])"
        );
        let value = eval_code_with_compiled_functions(&code, &["invoke", "make"]).await;
        assert_eq!(value, parse("[9 1]").unwrap().remove(0));
    }
}

#[tokio::test]
async fn agent_apply_forwards_a_callback_and_value_in_one_rest_argument() {
    let value = eval_code_with_compiled_functions(
        "(defun invoke (&rest xs) (let ((f (first xs))) (f (nth xs 1))))
        (defun make () (let ((g (local-cell nil))) (apply invoke [(lambda (x) (g x)) (lambda () 9)]) (g)))
        (let ((h (make))) (h))",
        &["invoke", "make"],
    )
    .await;
    assert_eq!(value, Value::Integer(9));
}

#[tokio::test]
async fn agent_apply_fixed_callback_can_store_a_callee_created_closure() {
    let value = eval_code_with_compiled_functions(
        "(defun invoke (f) (try (f (lambda () 9)) (catch e nil)))
        (defun make () (let ((g (local-cell nil))) (apply invoke (lambda (x) (g x)) nil) (g)))
        (let ((h (make))) (h))",
        &["invoke", "make"],
    )
    .await;
    assert_eq!(value, Value::Integer(9));
}

#[tokio::test]
async fn streaming_json_lines_preserve_the_accumulator_and_filter_truthiness() {
    assert_record_pipeline(
        "json-lines",
        r#"(defun pipeline (path)
            (generate-json-lines (lambda (i) i) 5 path)
            (filter-json-lines (lambda (i) i) path path)
            (map-json-lines (lambda (x) {"v" x}) path path)
            (reduce-json-lines (lambda (acc row) (conj acc (get row "v"))) [] path))"#,
        "[1 2 3 4]",
    )
    .await;
}

#[tokio::test]
async fn streaming_delimited_records_compile_and_round_trip_in_place() {
    for format in ["csv", "tsv"] {
        let source = format!(
            r#"(defun pipeline (path)
            (generate-{format} (lambda (i) [i false nil]) 5 path)
            (let ((limit 2))
              (filter-{format} (lambda (row) (> (string->number (nth row 0)) limit)) path path))
            (map-{format} (lambda (row) [(nth row 1) (nth row 2) (nth row 0)]) path path)
            (reduce-{format} (lambda (acc row) (conj acc row)) [] path))"#
        );
        assert_record_pipeline(format, &source, r#"[["false" "" "3"] ["false" "" "4"]]"#).await;
    }
}

#[tokio::test]
async fn streaming_conversion_compiles_and_round_trips_all_six_directions() {
    assert_record_pipeline(
        "convert",
        r#"(defun pipeline (path)
             (generate-csv (lambda (i) [i "a,b" nil]) 3 path)
             (let ((convert convert-records))
               (convert :csv :tsv path path)
               (convert-records :tsv :json-lines path path)
               (convert-records :json-lines :csv path path)
               (convert-records :csv :json-lines path path)
               (convert-records :json-lines :tsv path path)
               (apply convert-records (list :tsv :csv path path)))
             (reduce-csv (lambda (acc row) (conj acc row)) [] path))"#,
        r#"[["0" "a,b" ""] ["1" "a,b" ""] ["2" "a,b" ""]]"#,
    )
    .await;
}

#[tokio::test]
async fn streaming_conversion_filters_original_rows_and_projects_selected_columns() {
    assert_record_pipeline(
        "projection",
        r#"(defun pipeline (path)
             (write-file path "id,score,name
001,10,A
002,50,B
003,40,C
")
             (let ((limit 30))
               (convert-records :csv :jsonl path path
                 :columns ["name" "id"] :rename {"name" "user"} :header
                 :filter (lambda (r) (> (string->number (get r "score")) limit))))
             (apply convert-records (list :jsonl :tsv path path :header
               :filter (lambda (r) (= (get r "id") "002"))))
             (reduce-tsv (lambda (acc row) (conj acc row)) [] path))"#,
        r#"[["user" "id"] ["B" "002"]]"#,
    )
    .await;
}

#[tokio::test]
async fn streaming_conversion_compiles_typed_transform_and_compute_callbacks() {
    assert_record_pipeline(
        "typed",
        r#"(defun pipeline (path)
             (write-file path "name,n
 cat ,2
dog,3
")
             (let ((factor 4))
               (convert-records :csv :jsonl path path :header
                 :compute "total" (lambda (r) (* factor (get r "n")))
                 :transform "name" string-trim
                 :transform 1 (lambda (x) (+ x 1))
                 :cast "n" :integer :columns ["total" "name"]))
             (apply convert-records (list :jsonl :tsv path path :header
               :cast "total" :int :transform "total" (lambda (x) (+ x 2))))
             (reduce-tsv (lambda (acc row) (conj acc row)) [] path))"#,
        r#"[["total" "name"] ["14" "cat"] ["18" "dog"]]"#,
    )
    .await;
}

async fn assert_record_pipeline(format: &str, source: &str, expected: &str) {
    let dir =
        std::env::temp_dir().join(format!("dlisp-stream-test-{format}-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("rows");
    for compiled in [false, true] {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        let def = parse(source).unwrap().remove(0);
        interpreter.eval(def, &mut env).await.unwrap();
        let mut function = env.borrow().get("pipeline").unwrap();
        let Value::UserFunc { jit_code, .. } = &mut function else {
            panic!()
        };
        assert!(jit_code.is_some());
        if !compiled {
            *jit_code = None;
            env.borrow_mut().set("pipeline".into(), function);
        }
        let call = Value::list(vec![
            Value::Symbol("pipeline".into()),
            Value::String(path.to_str().unwrap().to_owned()),
        ]);
        let result = interpreter.eval(call, &mut env).await.unwrap();
        assert_eq!(
            result,
            parse(expected).unwrap().remove(0),
            "{format} compiled={compiled}"
        );
    }
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[tokio::test]
async fn standalone_callbacks_and_wide_calls_preserve_effects() {
    let definitions = r#"
        (defvar counter (atom 0))
        (defun make-reader (n) (lambda () n))
        (defun invoke (f v) (f v))
        (defun wide (a b c d e f g h i) (reset! counter (+ (deref counter) 1)) (throw (+ a i)))
        (defun tail (a b c d e f g h &rest rest) [h (if rest (nth rest 1) 0)])
    "#;
    for compiled in [false, true] {
        let mut interpreter = Interpreter::new();
        let mut env = default_env();
        for form in parse(definitions).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for name in ["make-reader", "invoke", "wide", "tail"] {
            let mut function = env.borrow().get(name).unwrap();
            let Value::UserFunc { jit_code, body, .. } = &mut function else {
                unreachable!()
            };
            if compiled {
                assert!(jit_code.is_some(), "{name}");
                body.clear();
            } else {
                *jit_code = None;
            }
            env.borrow_mut().set(name.into(), function);
        }
        let source = r#"(let ((f (make-reader 40)))
            [(f) (+ (f) 2) (invoke (lambda (x) (+ x 1)) 41)
             (try (wide 1 2 3 4 5 6 7 8 9) (catch e (error-value e))) (deref counter)
             (tail 1 2 3 4 5 6 7 8) (tail 1 2 3 4 5 6 7 8 9 10)])"#;
        assert_eq!(
            interpreter
                .eval(parse(source).unwrap().remove(0), &mut env)
                .await
                .unwrap(),
            parse("[40 42 42 10 1 [8 0] [8 10]]").unwrap().remove(0)
        );
    }
}

#[tokio::test]
async fn guarded_closures_and_stored_callbacks_keep_identity_in_machine_code() {
    let mut interpreter = Interpreter::new();
    let mut env = default_env();
    for form in parse(
        r#"
        (defvar n (atom 1))
        (defun inc (x) (+ x 1))
        (defun step () (reset! n (inc (deref n))))
        (defvar f (lambda (x) (+ x 2)))
        (defvar dict {f 5 inc 6})
        (defun lookup (k) (get dict k))
        (defun save (g) [g])
        (defun call (saved v) ((nth saved 0) v))
        (defun make (n) (lambda (x) (+ n x)))
        (defun install () [(lambda (x) (+ x 3))])
    "#,
    )
    .unwrap()
    {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    for name in ["step", "lookup", "make", "save", "call", "install"] {
        let mut function = env.borrow().get(name).unwrap();
        let Value::UserFunc { jit_code, body, .. } = &mut function else {
            panic!("{name}")
        };
        assert!(jit_code.is_some(), "{name}");
        body.clear();
        env.borrow_mut().set(name.into(), function);
    }
    let mut results = Vec::new();
    for form in parse(
        r#"
        (step) (lookup f) (lookup inc)
        (call (save f) 3)
        (do (defvar saved (install)) (call saved 3))
        (let ((g (make 10))) (g 2))
        (do (defun + (a b) 100) ((nth saved 0) 1))
    "#,
    )
    .unwrap()
    {
        results.push(interpreter.eval(form, &mut env).await.unwrap());
    }
    assert_eq!(results, [2, 5, 6, 5, 6, 12, 100].map(Value::Integer));
}

#[tokio::test]
async fn rebound_calls_use_the_current_target_even_without_evaluator_bodies() {
    let mut interpreter = Interpreter::new();
    let mut env = default_env();
    for form in parse(
        "(defun answer (x) (+ x 1)) (defun middle (x) (answer x)) (defun outer (x) (middle x))",
    )
    .unwrap()
    {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    for name in ["middle", "outer"] {
        let mut function = env.borrow().get(name).unwrap();
        let Value::UserFunc { jit_code, body, .. } = &mut function else {
            panic!("{name}")
        };
        assert!(jit_code.is_some(), "{name}");
        body.clear();
        env.borrow_mut().set(name.into(), function);
    }
    for (replacement, expected) in [
        ("(defun + (a b) (- a b))", 3),
        ("(defun answer (x) (* x 2))", 8),
        ("(defun answer (x) (* x 3))", 12),
    ] {
        let form = parse(replacement).unwrap().remove(0);
        interpreter.eval(form, &mut env).await.unwrap();
        let form = parse("(outer 4)").unwrap().remove(0);
        assert_eq!(
            interpreter.eval(form, &mut env).await.unwrap(),
            Value::Integer(expected)
        );
    }
}

#[tokio::test]
async fn atom_captures_share_updates_across_compiled_and_interpreted_calls() {
    for compiled in [false, true] {
        let mut interpreter = Interpreter::new();
        let mut env = default_env();
        for form in parse(
            "(defun counter (start)
               (let ((cell (atom start)))
                 [(lambda (delta) (reset! cell (+ (deref cell) delta)))
                  (lambda () (deref cell)) cell]))
             (defun advance (cell n) (reset! cell (+ (deref cell) n)))",
        )
        .unwrap()
        {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for name in ["counter", "advance"] {
            let mut scope = env.borrow_mut();
            let Some(Value::UserFunc { body, jit_code, .. }) = scope.values.get_mut(name) else {
                panic!("missing {name}")
            };
            assert!(jit_code.is_some(), "{name} must compile");
            if compiled {
                body.clear();
            } else {
                *jit_code = None;
            }
        }
        for form in parse("(defvar p (counter 1)) (defvar q (counter 20))").unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        let Some(Value::Vector(pair)) = env.borrow().get("p") else {
            panic!("counter must run on the selected path")
        };
        assert_eq!(matches!(pair[0], Value::Compiled(_)), compiled);
        let form = parse(
            "[((nth p 0) 3) (deref (nth p 2)) (advance (nth p 2) 1) ((nth p 1))
              (do (reset! (nth p 2) 10) ((nth p 1)))
              (do (defun + (a b) (- a b)) ((nth p 0) 2))
              ((nth p 1)) ((nth q 1))]",
        )
        .unwrap()
        .remove(0);
        assert_eq!(
            interpreter.eval(form, &mut env).await.unwrap(),
            parse("[4 4 5 5 10 8 8 20]").unwrap().remove(0)
        );
    }
}

#[tokio::test]
async fn atom_state_and_indirect_dispatch_survive_multiple_redefinitions() {
    for compiled in [false, true] {
        let mut interpreter = Interpreter::new();
        let mut env = default_env();
        for form in parse(
            r#"
            (defun pair (n)
              (let ((state (atom n)))
                [(lambda (d) (reset! state (+ (deref state) d))) (lambda () (deref state))
                 (lambda (v) (reset! state v))]))
            (defun run (p d) ((nth p 0) d))
            (defun select-op (m k x) ((get m k) x))
            (defun call (f x) (f x))
        "#,
        )
        .unwrap()
        {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for name in ["pair", "run", "select-op", "call"] {
            let mut f = env.borrow().get(name).unwrap();
            let Value::UserFunc { body, jit_code, .. } = &mut f else {
                panic!("{name}")
            };
            assert!(jit_code.is_some(), "{name}");
            // Only the factory is forced. Indirect calls can need the
            // evaluator to validate callbacks that use deref and reset!.
            if compiled && name == "pair" {
                body.clear();
            } else if !compiled {
                *jit_code = None;
            }
            env.borrow_mut().set(name.into(), f);
        }
        for form in
            parse("(defvar p (pair 1)) (defvar q (pair 10)) (defvar m {:op (nth p 0)})").unwrap()
        {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        let Some(Value::Vector(pair)) = env.borrow().get("p") else {
            panic!("missing pair")
        };
        assert_eq!(matches!(pair[0], Value::Compiled(_)), compiled);
        let mut results = Vec::new();
        for form in parse(
            r#"
            (run p 3)
            (do (defun + (a b) (- a b)) (select-op m :op 2))
            (call (nth q 0) 3)
            ((nth p 1))
            (do (defun + (a b) (eval 42)) ((nth p 0) 1))
            ((nth p 1))
            (do (defun + (a b) (* a b)) (run p 2))
            ((nth q 1))
        "#,
        )
        .unwrap()
        {
            results.push(interpreter.eval(form, &mut env).await.unwrap());
        }
        assert_eq!(results, [4, 2, 7, 2, 42, 42, 84, 7].map(Value::Integer));
    }
}

#[tokio::test]
async fn collection_keeps_live_slot_overrides_and_releases_discarded_values() {
    let mut interpreter = Interpreter::new();
    let mut env = default_env();
    for form in parse(
        r#"
        (defun mk (n) (let ((slot (local-cell n))) [(lambda (x) (slot x)) (lambda () (slot))]))
        (defun use (p x) ((nth p 0) x) nil)
        (defvar p (mk 1))
        (defvar f (lambda () (eval 17)))
        (use p f)
        "#,
    )
    .unwrap()
    {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    assert!(matches!(
        env.borrow().get("mk"),
        Some(Value::UserFunc {
            jit_code: Some(_),
            ..
        })
    ));
    let before = std::rc::Rc::strong_count(&env);
    for _ in 0..4 {
        let form = parse("(dotimes (i 128) (use (mk 42) f))")
            .unwrap()
            .remove(0);
        interpreter.eval(form, &mut env).await.unwrap();
        unsafe extern "C" {
            fn GC_gcollect();
        }
        unsafe { GC_gcollect() };
    }
    // Each retained f owns a reference to the lexical scope. Allow for
    // conservative stack retention and lazy cleanup on subsequent writes.
    assert!(std::rc::Rc::strong_count(&env) < before + 256);
    let read = parse("(((nth p 1)))").unwrap().remove(0);
    assert_eq!(
        interpreter.eval(read, &mut env).await.unwrap(),
        Value::Integer(17)
    );
}

#[tokio::test]
async fn discarded_recursive_scopes_release_their_parent() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let before = std::rc::Rc::strong_count(&env);
    for form in parse(
        r#"
        (dotimes (i 200)
          (let ((f (local-cell nil)) (g (local-cell nil)))
            (f (lambda (n) (if (= n 0) i ((g) (- n 1)))))
            (g (lambda (n) ((f) n)))
            ((f) 1)))
        (dotimes (i 200)
          (let ((f (local-cell nil))) (f [{:next (lambda () (f))}]) nil))
    "#,
    )
    .unwrap()
    {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    assert_eq!(std::rc::Rc::strong_count(&env), before);
}

#[tokio::test]
async fn a_persistent_alias_outside_the_cycle_keeps_recursive_bindings_live() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let before = std::rc::Rc::strong_count(&env);
    let mut forms = parse(
        r#"
        (defvar alias (local-cell (let ((f (local-cell nil)) (x 17))
          (f [{:next (lambda (n) (if (= n 0) x ((get (nth (f) 0) :next) (- n 1))))}])
          (f))))
        ((get (nth (alias) 0) :next) 4)
        (alias nil)
    "#,
    )
    .unwrap()
    .into_iter();
    interpreter
        .eval(forms.next().unwrap(), &mut env)
        .await
        .unwrap();
    assert_eq!(
        interpreter
            .eval(forms.next().unwrap(), &mut env)
            .await
            .unwrap(),
        Value::Integer(17)
    );
    interpreter
        .eval(forms.next().unwrap(), &mut env)
        .await
        .unwrap();
    assert_eq!(std::rc::Rc::strong_count(&env), before);
}

#[tokio::test]
async fn eval_can_embed_a_closure_in_a_recursive_function_body() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let before = std::rc::Rc::strong_count(&env);
    let mut result = Value::Nil;
    for expr in parse(
        r#"
        (let ((x (atom 1)))
          (eval (list 'defmacro 'read-it '(y) (lambda () (deref x))))
          nil)
        (let ((f (local-cell nil)) (x (atom 17)))
          (f (eval (list 'lambda '(y) (lambda () (deref x)))))
          (((f) nil)))
    "#,
    )
    .unwrap()
    {
        result = interpreter.eval(expr, &mut env).await.unwrap();
    }
    assert_eq!(result, Value::Integer(17));
    assert_eq!(std::rc::Rc::strong_count(&env), before);
}

#[tokio::test]
async fn cycle_checks_preserve_unrelated_persistent_storage() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    for expr in parse(
        r#"
        (defvar v [(atom 0) "shared"])
        (defvar saved
          (let ((f (local-cell nil)) (x v))
            (f (lambda () (if (f) (nth x 0) nil)))
            (f)))
    "#,
    )
    .unwrap()
    {
        interpreter.eval(expr, &mut env).await.unwrap();
    }
    let Some(Value::UserFunc {
        env: Some(scope), ..
    }) = env.borrow().get("saved")
    else {
        panic!()
    };
    let Some(Value::Vector(original)) = env.borrow().get("v") else {
        panic!()
    };
    let Some(Value::Vector(captured)) = scope.borrow().get("x") else {
        panic!()
    };
    assert!(std::ptr::eq(
        original.first().unwrap(),
        captured.first().unwrap()
    ));
}

#[tokio::test]
async fn compiled_recursion_can_exceed_the_evaluator_depth_limit() {
    let result = eval_code_compiled(
        "(defun walk (n a) (if (= n 0) a (walk (- n 1) (+ a 1))))
         (walk 1000 0)",
        "walk",
    )
    .await;
    assert_eq!(result, Value::Integer(1000));
}

#[tokio::test]
async fn direct_arity_errors_are_catchable_inside_compiled_callers() {
    let mut interpreter = Interpreter::new();
    let mut env = default_env();
    let source = "(defun one (x) x)
        (defun probe (bad)
          (try (if bad (one (throw :earlier) 2) (one)) (catch e (error-value e))))
        (probe true) (probe false)";
    let mut results = Vec::new();
    for form in parse(source).unwrap() {
        results.push(interpreter.eval(form, &mut env).await.unwrap());
    }
    assert_eq!(results[2], Value::Keyword("earlier".into()));
    assert_eq!(
        results[3],
        Value::String("Function expects 1 arguments, got 0".into())
    );
    for name in ["one", "probe"] {
        let Some(Value::UserFunc { jit_code, .. }) = env.borrow().get(name) else {
            panic!()
        };
        assert!(jit_code.is_some(), "{name} fell back to the interpreter");
    }
}
