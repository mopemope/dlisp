use dlisp_core::ast::Value;
use dlisp_core::interpreter::{Interpreter, default_env};

#[tokio::test]
async fn test_lambda_identity() {
    let env = default_env();
    let mut interpreter = Interpreter::new();
    // ((lambda (x) x) 42)
    let expr = Value::list(vec![
        Value::list(vec![
            Value::Symbol("lambda".to_string()),
            Value::list(vec![Value::Symbol("x".to_string())]),
            Value::Symbol("x".to_string()),
        ]),
        Value::Integer(42),
    ]);
    let res = interpreter.eval(expr, &mut env.clone()).await;
    assert_eq!(res.unwrap(), Value::Integer(42));
}

#[tokio::test]
async fn test_lambda_closure_capture() {
    let env = default_env();
    let mut interpreter = Interpreter::new();
    // (let ((x 10)) ((lambda (y) (+ x y)) 5))
    let expr = Value::list(vec![
        Value::Symbol("let".to_string()),
        Value::list(vec![Value::list(vec![
            Value::Symbol("x".to_string()),
            Value::Integer(10),
        ])]),
        Value::list(vec![
            Value::list(vec![
                Value::Symbol("lambda".to_string()),
                Value::list(vec![Value::Symbol("y".to_string())]),
                Value::list(vec![
                    Value::Symbol("+".to_string()),
                    Value::Symbol("x".to_string()),
                    Value::Symbol("y".to_string()),
                ]),
            ]),
            Value::Integer(5),
        ]),
    ]);
    let res = interpreter.eval(expr, &mut env.clone()).await;
    assert_eq!(res.unwrap(), Value::Integer(15));
}

#[tokio::test]
async fn test_lambda_shadowing() {
    let env = default_env();
    let mut interpreter = Interpreter::new();
    // (let ((x 10)) ((lambda (x) x) 20)) -> 20 (inner x shadows outer x)
    let expr = Value::list(vec![
        Value::Symbol("let".to_string()),
        Value::list(vec![Value::list(vec![
            Value::Symbol("x".to_string()),
            Value::Integer(10),
        ])]),
        Value::list(vec![
            Value::list(vec![
                Value::Symbol("lambda".to_string()),
                Value::list(vec![Value::Symbol("x".to_string())]),
                Value::Symbol("x".to_string()),
            ]),
            Value::Integer(20),
        ]),
    ]);
    let res = interpreter.eval(expr, &mut env.clone()).await;
    assert_eq!(res.unwrap(), Value::Integer(20));
}

#[tokio::test]
async fn test_lambda_nested_closure() {
    let env = default_env();
    let mut interpreter = Interpreter::new();
    // (let ((x 1)) (let ((y 2)) ((lambda (z) (+ x (+ y z))) 3))) -> 6
    let expr = Value::list(vec![
        Value::Symbol("let".to_string()),
        Value::list(vec![Value::list(vec![
            Value::Symbol("x".to_string()),
            Value::Integer(1),
        ])]),
        Value::list(vec![
            Value::Symbol("let".to_string()),
            Value::list(vec![Value::list(vec![
                Value::Symbol("y".to_string()),
                Value::Integer(2),
            ])]),
            Value::list(vec![
                Value::list(vec![
                    Value::Symbol("lambda".to_string()),
                    Value::list(vec![Value::Symbol("z".to_string())]),
                    Value::list(vec![
                        Value::Symbol("+".to_string()),
                        Value::Symbol("x".to_string()),
                        Value::list(vec![
                            Value::Symbol("+".to_string()),
                            Value::Symbol("y".to_string()),
                            Value::Symbol("z".to_string()),
                        ]),
                    ]),
                ]),
                Value::Integer(3),
            ]),
        ]),
    ]);
    let res = interpreter.eval(expr, &mut env.clone()).await;
    assert_eq!(res.unwrap(), Value::Integer(6));
}

#[tokio::test]
async fn test_high_order_function() {
    let env = default_env();
    let mut interpreter = Interpreter::new();
    // (defun apply-func (f x) (f x))
    let defun = Value::list(vec![
        Value::Symbol("defun".to_string()),
        Value::Symbol("apply-func".to_string()),
        Value::list(vec![
            Value::Symbol("f".to_string()),
            Value::Symbol("x".to_string()),
        ]),
        Value::list(vec![
            Value::Symbol("f".to_string()),
            Value::Symbol("x".to_string()),
        ]),
    ]);
    interpreter.eval(defun, &mut env.clone()).await.unwrap();

    // (apply-func (lambda (a) (+ a 1)) 10)
    let expr = Value::list(vec![
        Value::Symbol("apply-func".to_string()),
        Value::list(vec![
            Value::Symbol("lambda".to_string()),
            Value::list(vec![Value::Symbol("a".to_string())]),
            Value::list(vec![
                Value::Symbol("+".to_string()),
                Value::Symbol("a".to_string()),
                Value::Integer(1),
            ]),
        ]),
        Value::Integer(10),
    ]);
    let res = interpreter.eval(expr, &mut env.clone()).await;
    assert_eq!(res.unwrap(), Value::Integer(11));
}

async fn evaluate(src: &str) -> Value {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let mut result = Value::Nil;
    for form in dlisp_core::parser::parse(src).unwrap() {
        result = interpreter.eval(form, &mut env).await.unwrap();
    }
    result
}

#[tokio::test]
async fn escaped_lambda_releases_unused_scopes_and_sibling_captures() {
    use dlisp_core::environment::Environment;
    use std::{cell::RefCell, rc::Rc};
    let mut interpreter = Interpreter::new();
    let root = default_env();
    let mut outer = Environment::new(Some(root.clone()));
    outer.set("keep".into(), Value::Integer(41));
    outer.set("add".into(), root.borrow().get("+").unwrap());
    let outer = Rc::new(RefCell::new(outer));
    let mut inner = Rc::new(RefCell::new(Environment::new(Some(outer.clone()))));
    let unused = interpreter
        .eval(
            dlisp_core::parser::parse("(local-cell 9)")
                .unwrap()
                .remove(0),
            &mut inner,
        )
        .await
        .unwrap();
    inner.borrow_mut().set("unused".into(), unused);
    let weak_outer = Rc::downgrade(&outer);
    let weak_inner = Rc::downgrade(&inner);
    let mut forms =
        dlisp_core::parser::parse("(lambda () unused) (lambda () (lambda () (add keep 1)))")
            .unwrap()
            .into_iter();
    let sibling = interpreter
        .eval(forms.next().unwrap(), &mut inner)
        .await
        .unwrap();
    let saved = interpreter
        .eval(forms.next().unwrap(), &mut inner)
        .await
        .unwrap();
    drop(sibling);
    drop(inner);
    drop(outer);
    assert!(weak_inner.upgrade().is_none() && weak_outer.upgrade().is_none());
    let Value::UserFunc {
        env: Some(scope), ..
    } = &saved
    else {
        unreachable!()
    };
    assert!(scope.borrow().get("unused").is_none());
    assert_eq!(scope.borrow().get("keep"), Some(Value::Integer(41)));
}

#[tokio::test]
async fn capture_respects_shadowing_quoted_data_and_nested_dynamic_eval() {
    let saved = evaluate(
        "(let ((unused 1) (keep 7) (hidden 2))
       (lambda (hidden &rest xs)
          (let* ((unused keep) (out (lambda () unused)))
            [out hidden xs 'unused])))",
    )
    .await;
    let Value::UserFunc {
        env: Some(scope), ..
    } = saved
    else {
        unreachable!()
    };
    assert!(scope.borrow().get("unused").is_none());
    assert!(scope.borrow().get("hidden").is_none());
    assert_eq!(scope.borrow().get("keep"), Some(Value::Integer(7)));
    let result = evaluate(
        "(let ((value 17))
        (let ((factory (lambda () (lambda (code) (eval code)))))
          ((factory) 'value)))",
    )
    .await;
    assert_eq!(result, Value::Integer(17));
}

#[tokio::test]
async fn closures_keep_key_identity_and_late_bindings() {
    let result = evaluate(
        "(defvar global (lambda () 1))
        (defvar saved (let ((x 4)) (lambda () (+ x (global)))))
        (defun global () 3)
        [(saved)
         (let ((x 2)) (get (assoc {} (lambda () x) :yes) (lambda () x) :no))
         (let ((old (local-cell nil)))
           (let ((x 2)) (old (lambda () x)))
           (let ((x 2)) (get (assoc {} (old) :yes) (lambda () x) :no)))
         (let ((old (local-cell nil)))
            (old (lambda () (later))) (defun later () 9) ((old)))]",
    )
    .await;
    assert_eq!(result.to_string(), "[7 :yes :no 9]");
}

#[tokio::test]
async fn nested_closure_observes_late_local_definition_after_factory_drops() {
    let result = evaluate(
        "(let ((s (local-cell nil)))
        (s ((lambda () (lambda () later))))
        (defun later () 7)
        (((s))))",
    )
    .await;
    assert_eq!(result, Value::Integer(7));
}

#[tokio::test]
async fn an_unresolved_call_does_not_become_a_macro() {
    let result = evaluate(
        "(defvar saved (let ((x 23)) (lambda () (magic))))
         (defmacro magic () 'x)
         [(try (saved) (catch e :not-callable)) (let ((x 42)) (magic))]",
    )
    .await;
    assert_eq!(result.to_string(), "[:not-callable 42]");
}

#[tokio::test]
async fn a_late_macro_does_not_replace_an_existing_function_call() {
    let result = evaluate(
        "(defun magic () 7)
         (defvar saved (let ((x 23)) (lambda () (magic))))
         (defmacro magic () 'x)
         (defvar fresh (let ((x 42)) (lambda () (magic))))
         (defvar before (saved))
         (defun magic () 9)
         [before (saved) (fresh)]",
    )
    .await;
    assert_eq!(result.to_string(), "[7 9 42]");
}

#[tokio::test]
async fn late_definition_preserves_keys_and_skips_defvar_side_effects() {
    let result = evaluate(
        "(let ((old (local-cell nil)) (called (local-cell false)))
         (old (lambda () (defvar x (called true))))
         (defun x () 42)
         ((old))
         [(called) (get (assoc {} (old) :yes) (lambda () (defvar x (called true))) :no)])",
    )
    .await;
    assert_eq!(result.to_string(), "[false :yes]");
}

#[tokio::test]
async fn late_local_call_keeps_its_map_key() {
    let result = evaluate(
        "(let ((old (local-cell nil)))
         (old (lambda () (later)))
         (defun later () 42)
         (get (assoc {} (old) :yes) (lambda () (later)) :no))",
    )
    .await;
    assert_eq!(result.to_string(), ":yes");
}

#[tokio::test]
async fn local_defun_does_not_keep_unrelated_values() {
    let saved =
        evaluate("(let ((outer 6) (unused (atom 9))) (defun reader () outer) reader)").await;
    let Value::UserFunc {
        env: Some(scope), ..
    } = saved
    else {
        unreachable!()
    };
    assert_eq!(scope.borrow().get("outer"), Some(Value::Integer(6)));
    assert!(scope.borrow().get("unused").is_none());
}

#[tokio::test]
async fn discarded_mutually_recursive_local_definitions_release_their_captures() {
    use std::rc::Rc;
    let mut env = default_env();
    let before = Rc::strong_count(&env);
    let mut interpreter = Interpreter::new();
    let form = dlisp_core::parser::parse("(let ((x 42)) (defun a () [b x]) (defun b () a) nil)")
        .unwrap()
        .remove(0);
    interpreter.eval(form, &mut env).await.unwrap();
    assert_eq!(Rc::strong_count(&env), before);
}

#[tokio::test]
async fn a_forward_call_does_not_change_the_key_of_a_value_reader() {
    let result = evaluate(
        "(let ((reader (local-cell nil)))
           (reader (lambda () later))
           (lambda () (later))
           (defun later () 42)
           (get (assoc {} (reader) :yes) (lambda () later) :no))",
    )
    .await;
    assert_eq!(result.to_string(), ":yes");
}

#[tokio::test]
async fn a_late_macro_does_not_rewrite_builtin_calls_or_special_forms() {
    let result = evaluate(
        "(defvar saved (let ((x 23)) (lambda () (if true (+ 1 2) 0))))
         (defmacro + (a b) 'x)
         (defmacro if (a b c) 'x)
         [(saved) (let ((x 42)) (+ 1 2)) (let ((x 43)) (if true 1 2))]",
    )
    .await;
    assert_eq!(result.to_string(), "[3 42 43]");
}

#[tokio::test]
async fn projected_function_observes_successful_jit_retry() {
    let result = evaluate(
        "(let ((s (local-cell nil)))
            (defun f (x) (foo x))
            (s (lambda () f))
            (defun foo (x) (+ x 1))
            [f (get (assoc {} f :yes) ((s)) :no) (((s)) 4)])",
    )
    .await;
    let Value::Vector(items) = result else {
        unreachable!()
    };
    assert!(matches!(
        items[0],
        Value::UserFunc {
            jit_code: Some(_),
            ..
        }
    ));
    assert_eq!(items[1].to_string(), ":yes");
    assert_eq!(items[2], Value::Integer(5));
}

#[tokio::test]
async fn self_referencing_local_function_and_lambda_share_a_key() {
    let result = evaluate(
        "(let ((z 2)) (defun f () [f z])
           (get (assoc {} f :yes) (lambda () [f z]) :no))",
    )
    .await;
    assert_eq!(result.to_string(), ":yes");
}

#[tokio::test]
async fn a_late_macro_does_not_override_lexical_calls() {
    for (body, call) in [
        ("(let ((f +)) (f 1 2))", "(saved)"),
        ("(lambda (f) (f 1 2))", "((saved) +)"),
    ] {
        let result = evaluate(&format!(
            "(defvar saved (let ((x 23)) (lambda () {body})))
             (defmacro f (a b) 'x)
             {call}"
        ))
        .await;
        assert_eq!(result, Value::Integer(3));
    }
}

#[tokio::test]
async fn a_macro_value_cannot_expand_a_parameter_call() {
    let result = evaluate(
        "(defvar saved (let ((x 23)) (lambda (f) (f 1 2))))
         (defmacro magic (a b) 'x)
         (try (saved magic) (catch e :not-callable))",
    )
    .await;
    assert_eq!(result.to_string(), ":not-callable");
}

#[tokio::test]
async fn a_late_macro_cannot_repair_a_malformed_binding() {
    let result = evaluate(
        "(defvar saved (let ((x 23)) (lambda () (let ((bindit)) x))))
         (defmacro bindit () '(z 7))
         (try (saved) (catch e :invalid))",
    )
    .await;
    assert_eq!(result.to_string(), ":invalid");
}

#[tokio::test]
async fn public_defun_publishes_to_itself_and_existing_local_readers() {
    use dlisp_core::{environment::Environment, forms, parser::parse};
    use std::{cell::RefCell, rc::Rc};

    let mut interp = Interpreter::new();
    let mut env = Rc::new(RefCell::new(Environment::new(Some(default_env()))));
    // Use a different set of captures so this is a distinct reader.
    env.borrow_mut().set("z".into(), Value::Integer(7));
    let reader = interp
        .eval(parse("(lambda () [f z])").unwrap().remove(0), &mut env)
        .await
        .unwrap();
    let Value::List(definition) = parse("(defun f () f)").unwrap().remove(0) else {
        unreachable!()
    };
    forms::defun::defun(&mut interp.jit, &definition[1..], &mut env).unwrap();
    let function = env.borrow().get("f").unwrap();
    for closure in [function, reader] {
        let Value::UserFunc {
            env: Some(scope), ..
        } = closure
        else {
            unreachable!()
        };
        assert!(matches!(
            scope.borrow().get("f"),
            Some(Value::UserFunc { .. })
        ));
    }
}

#[tokio::test]
async fn only_explicit_evaluation_sees_new_macro_definitions() {
    let result = evaluate(
        "(defmacro read-x () 'x)
         (defvar factory (let ((x 7) (y 8))
           (lambda () (lambda () [(read-x) (eval '(read-x)) (macroexpand '(read-x))]))))
         (defmacro read-x () 'y)
         ((factory))",
    )
    .await;
    assert_eq!(result.to_string(), "[7 8 y]");
}

#[tokio::test]
async fn ordinary_calls_capture_only_their_free_names() {
    for form in [
        "(lambda (op) (if true (op (+ x 1)) (later)))",
        "(defun f (op) (if true (op (+ x 1)) (later))) f",
    ] {
        let saved = evaluate(&format!("(let ((x 6) (unused (atom 0))) {form})")).await;
        let Value::UserFunc {
            env: Some(scope), ..
        } = saved
        else {
            unreachable!()
        };
        assert_eq!(scope.borrow().get("x"), Some(Value::Integer(6)));
        assert!(scope.borrow().get("unused").is_none());
    }
}

#[tokio::test]
async fn macro_shadowing_preserves_callable_bindings_and_lexical_parameters() {
    let result = evaluate(
        "(defun magic () 7)
         (defvar f (local-cell 8))
         (defvar saved-cell (lambda () (f)))
         (defmacro f () 42)
         (let ()
            (defvar saved (lambda () (magic)))
            (defmacro magic () 41)
            [(saved) (magic) (saved-cell) (f)
             ((lambda (f) (f)) (lambda () 9))])",
    )
    .await;
    assert_eq!(result.to_string(), "[7 41 8 42 9]");
}

#[tokio::test]
async fn a_local_macro_shadowing_a_builtin_releases_embedded_closures() {
    use std::rc::Rc;
    let mut env = default_env();
    let mut interp = Interpreter::new();
    let before = Rc::strong_count(&env);
    let form = dlisp_core::parser::parse(
        "(let ((x 7)) (eval (list 'defmacro '+ '(a b) (lambda () (eval 'x)))) nil)",
    )
    .unwrap()
    .remove(0);
    interp.eval(form, &mut env).await.unwrap();
    assert_eq!(Rc::strong_count(&env), before);
}
