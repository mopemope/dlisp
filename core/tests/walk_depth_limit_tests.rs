use std::time::Duration;

use dlisp_core::ast::Value;
use dlisp_core::eval_failure::EvalFailure;
use dlisp_core::interpreter::{Interpreter, default_env};
use dlisp_core::parser::parse;

/// Run `code` with the evaluation-depth limit forced to `limit` so the
/// guard trips well before a 2 MiB test thread's stack would overflow.
async fn run_with_limit(code: &str, limit: usize) -> Result<Value, EvalFailure> {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    interpreter.max_eval_depth = limit;
    let mut result = Value::Nil;
    for stmt in parse(code).unwrap() {
        result = interpreter.eval(stmt, &mut env).await?;
    }
    Ok(result)
}

async fn run_expect_depth_error(code: &str) -> EvalFailure {
    tokio::time::timeout(Duration::from_secs(10), run_with_limit(code, 64))
        .await
        .expect("evaluation must terminate, not loop or crash")
        .expect_err("program must fail with a catchable depth error")
}

#[tokio::test]
async fn test_backquote_expansion_obeys_walk_limit_and_recovers() {
    let mut interpreter = Interpreter::new();
    interpreter.max_eval_depth = 16;
    let mut env = default_env();
    // The quasiquote depth stays at 1 here; tree depth must be guarded separately.
    let source = format!("{}x{}", "(".repeat(64), ")".repeat(64));
    let value = parse(&source).unwrap().remove(0);
    let error = interpreter
        .expand_backquote(value, &mut env, 1)
        .await
        .expect_err("backquote tree walk must obey max_eval_depth");
    assert!(error.to_string().contains("Maximum evaluation depth"));
    for _ in 0..32 {
        assert_eq!(
            interpreter.eval(Value::Integer(7), &mut env).await.unwrap(),
            Value::Integer(7)
        );
    }
}

#[tokio::test]
async fn test_self_expanding_macro_is_catchable_error() {
    let failure = run_expect_depth_error("(defmacro selfloop () '(selfloop))\n(selfloop)").await;
    assert!(
        failure.to_string().contains("Maximum evaluation depth"),
        "self-expanding macro must raise the depth error, got: {failure}"
    );
}

#[tokio::test]
async fn test_deep_interpreted_recursion_is_catchable_error() {
    // `eval` is interpreter-only, so the JIT gate keeps `spin` on the
    // tree-walking interpreter and the recursion goes through `eval`.
    let code = "(defun spin (n) (if (= n 0) 0 (eval (spin (- n 1)))))\n(spin 1000)";
    let failure = run_expect_depth_error(code).await;
    assert!(
        failure.to_string().contains("Maximum evaluation depth"),
        "deep recursion must raise the depth error, got: {failure}"
    );
}

#[tokio::test]
async fn test_normal_recursion_still_works_below_limit() {
    // Legitimate small-depth recursion must be unaffected by the guard.
    let value = run_with_limit(
        "(defun sumto (n) (if (= n 0) 0 (+ n (sumto (- n 1)))))\n(sumto 40)",
        256,
    )
    .await
    .unwrap();
    assert_eq!(value, Value::Integer(820));
}

fn pause(_: &[Value]) -> futures::future::LocalBoxFuture<'static, Result<Value, String>> {
    Box::pin(std::future::pending())
}

#[tokio::test]
async fn dropping_pending_walks_restores_depth_and_syntax_mode() {
    use futures::FutureExt;

    let mut env = default_env();
    env.borrow_mut()
        .set("pause".into(), Value::NativeFunc(pause));
    let mut interpreter = Interpreter::new();
    let parse_one = |s: &str| parse(s).unwrap().remove(0);
    interpreter
        .eval(parse_one("(defmacro wait-macro () (pause))"), &mut env)
        .await
        .unwrap();
    for _ in 0..4 {
        interpreter.max_eval_depth = 32;
        assert!(
            interpreter
                .eval(parse_one("(eval (pause))"), &mut env)
                .now_or_never()
                .is_none()
        );
        assert!(
            interpreter
                .expand(parse_one("(wait-macro)"), &mut env)
                .now_or_never()
                .is_none()
        );
        assert!(
            interpreter
                .expand_backquote(parse_one("(unquote (wait-macro))"), &mut env, 1)
                .now_or_never()
                .is_none()
        );

        let quoted = interpreter
            .eval(parse_one("'{:a 1}"), &mut env)
            .await
            .unwrap();
        assert!(matches!(quoted, Value::Map(_)), "{quoted:?}");
        interpreter.max_eval_depth = 2;
        assert_eq!(
            interpreter.eval(Value::Integer(7), &mut env).await.unwrap(),
            Value::Integer(7)
        );
    }
}

#[tokio::test]
async fn cancelling_evaluation_collects_unreachable_recursive_locals() {
    use futures::FutureExt;
    let mut env = default_env();
    env.borrow_mut()
        .set("pause".into(), Value::NativeFunc(pause));
    let mut interpreter = Interpreter::new();
    let before = std::rc::Rc::strong_count(&env);
    let form = parse("(let ((f (local-cell nil))) (f (lambda () (f))) (pause))")
        .unwrap()
        .remove(0);
    assert!(interpreter.eval(form, &mut env).now_or_never().is_none());
    assert_eq!(std::rc::Rc::strong_count(&env), before);
}

#[tokio::test]
async fn main_releases_discarded_recursive_results_and_locals_on_error() {
    for (body, error) in [
        ("(let ((f (local-cell nil))) (f (lambda () (f))))", false),
        ("(defun local () 17) missing-name", true),
    ] {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        let form = parse(&format!("(defun main () (eval 1) {body})"))
            .unwrap()
            .remove(0);
        interpreter.eval(form, &mut env).await.unwrap();
        let before = std::rc::Rc::strong_count(&env);
        assert_eq!(interpreter.run_main(&mut env).await.is_err(), error);
        assert_eq!(std::rc::Rc::strong_count(&env), before, "{body}");
    }
}
