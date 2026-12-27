use dlisp_core::ast::Value;
use dlisp_core::interpreter::{default_env, default_interpreter};
use dlisp_core::parser::parse;
use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

async fn eval_str(
    src: &str,
    interpreter: &mut dlisp_core::interpreter::Interpreter,
    env: &mut Rc<RefCell<dlisp_core::environment::Environment>>,
) -> Result<Value, dlisp_core::eval_failure::EvalFailure> {
    let exprs = parse(src).unwrap();
    let mut result = Value::Nil;
    for expr in exprs {
        result = interpreter.eval(expr, env).await?;
    }
    Ok(result)
}

fn setup() -> (
    dlisp_core::interpreter::Interpreter,
    Rc<RefCell<dlisp_core::environment::Environment>>,
) {
    (default_interpreter(), default_env())
}

fn temp_dir(name: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "dlisp_require_{}_{}_{}",
        name,
        std::process::id(),
        unique
    ))
}

#[tokio::test]
async fn test_require_core_loads_stdlib_functions_and_macros() {
    let (mut interp, mut env) = setup();
    let res = eval_str(
        r#"
        (require "core")
        (list
          (inc 1)
          (dec 5)
          (second '(10 20 30))
          (when-let (x 41) (inc x)))
        "#,
        &mut interp,
        &mut env,
    )
    .await
    .unwrap();

    assert_eq!(
        res,
        Value::list(vec![
            Value::Integer(2),
            Value::Integer(4),
            Value::Integer(20),
            Value::Integer(42),
        ])
    );
}

#[tokio::test]
async fn test_require_core_is_loaded_once_per_environment() {
    let (mut interp, mut env) = setup();
    let res = eval_str(
        r#"
        (require "core")
        (defun inc (x) (+ x 100))
        (require "core")
        (inc 1)
        "#,
        &mut interp,
        &mut env,
    )
    .await
    .unwrap();

    assert_eq!(res, Value::Integer(101));
}

#[tokio::test]
async fn test_require_in_child_scope_does_not_mark_parent_loaded() {
    let (mut interp, mut env) = setup();
    let res = eval_str(
        r#"
        (let ()
          (require "core"))
        (require "core")
        (inc 1)
        "#,
        &mut interp,
        &mut env,
    )
    .await
    .unwrap();

    assert_eq!(res, Value::Integer(2));
}

#[tokio::test]
async fn test_require_unknown_module_errors() {
    let (mut interp, mut env) = setup();
    let exprs = parse(r#"(require "missing")"#).unwrap();
    let err = interp.eval(exprs[0].clone(), &mut env).await.unwrap_err();

    assert!(err.to_string().contains("Unknown stdlib module 'missing'"));
    assert!(err.to_string().contains("core"));
}

#[tokio::test]
async fn test_require_requires_string_module_name() {
    let (mut interp, mut env) = setup();
    let exprs = parse("(require 42)").unwrap();
    let err = interp.eval(exprs[0].clone(), &mut env).await.unwrap_err();

    assert!(
        err.to_string()
            .contains("require requires a string module name")
    );
}

#[tokio::test]
async fn test_require_file_loads_once_by_canonical_path() {
    let dir = temp_dir("once");
    fs::create_dir_all(&dir).unwrap();
    let module = dir.join("counter.lisp");
    fs::write(
        &module,
        r#"
        (defvar loaded-count 0)
        (setq loaded-count (+ loaded-count 1))
        (defun add-ten (x) (+ x 10))
        "#,
    )
    .unwrap();

    let (mut interp, mut env) = setup();
    let res = eval_str(
        &format!(
            r#"
            (require "{}")
            (require "{}")
            (list loaded-count (add-ten 5))
            "#,
            module.display(),
            module.display()
        ),
        &mut interp,
        &mut env,
    )
    .await
    .unwrap();

    assert_eq!(
        res,
        Value::list(vec![Value::Integer(1), Value::Integer(15)])
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_require_file_failure_rolls_back_loaded_marker() {
    let dir = temp_dir("retry");
    fs::create_dir_all(&dir).unwrap();
    let module = dir.join("flaky.lisp");
    fs::write(
        &module,
        r#"
        (defvar partial-load 1)
        missing-symbol
        "#,
    )
    .unwrap();

    let (mut interp, mut env) = setup();
    let first = eval_str(
        &format!(r#"(require "{}")"#, module.display()),
        &mut interp,
        &mut env,
    )
    .await;
    assert!(first.is_err());

    fs::write(
        &module,
        r#"
        (defun recovered () 42)
        "#,
    )
    .unwrap();
    let res = eval_str(
        &format!(
            r#"
            (require "{}")
            (recovered)
            "#,
            module.display()
        ),
        &mut interp,
        &mut env,
    )
    .await
    .unwrap();

    assert_eq!(res, Value::Integer(42));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_require_file_resolves_nested_relative_to_required_file() {
    let dir = temp_dir("nested");
    let nested = dir.join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::write(
        nested.join("math.lisp"),
        r#"
        (defun triple (x) (* x 3))
        "#,
    )
    .unwrap();
    fs::write(
        dir.join("main.lisp"),
        r#"
        (require "./nested/math.lisp")
        (defun from-main (x) (triple x))
        "#,
    )
    .unwrap();

    let (mut interp, mut env) = setup();
    env.borrow_mut().push_source_dir(dir.clone());
    let res = eval_str(
        r#"
        (require "./main.lisp")
        (from-main 7)
        "#,
        &mut interp,
        &mut env,
    )
    .await
    .unwrap();

    assert_eq!(res, Value::Integer(21));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_require_missing_file_error_contains_resolved_path() {
    let dir = temp_dir("missing");
    fs::create_dir_all(&dir).unwrap();

    let (mut interp, mut env) = setup();
    env.borrow_mut().push_source_dir(dir.clone());
    let exprs = parse(r#"(require "./missing.lisp")"#).unwrap();
    let err = interp.eval(exprs[0].clone(), &mut env).await.unwrap_err();

    assert!(err.to_string().contains("Failed to resolve required file"));
    assert!(err.to_string().contains(&dir.display().to_string()));
    assert!(err.to_string().contains("missing.lisp"));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_require_core_threading_macros() {
    let (mut interp, mut env) = setup();
    let res = eval_str(
        r#"
        (require "core")
        (list
          (-> 5 inc)
          (-> '(1 2 3) (cdr) (car))
          (-> 5)
          (->> '(1 2 3) (map inc))
          (->> '(1 2 3 4) (filter (lambda (x) (> x 2))))
          (as-> 10 x (+ x 5) (* x 2))
          (as-> 100 y)
          (some-> nil inc)
          (some-> 5 inc)
          (-> "hello" (string-upper)))
        "#,
        &mut interp,
        &mut env,
    )
    .await
    .unwrap();

    assert_eq!(
        res,
        Value::list(vec![
            Value::Integer(6),
            Value::Integer(2),
            Value::Integer(5),
            Value::list(vec![
                Value::Integer(2),
                Value::Integer(3),
                Value::Integer(4)
            ]),
            Value::list(vec![Value::Integer(3), Value::Integer(4)]),
            Value::Integer(30),
            Value::Integer(100),
            Value::Nil,
            Value::Integer(6),
            Value::String("HELLO".to_string()),
        ])
    );
}

#[tokio::test]
async fn test_require_core_threading_macros_in_defun() {
    let (mut interp, mut env) = setup();
    let res = eval_str(
        r#"
        (require "core")
        (defun process (xs)
          (->> xs (map inc) (filter (lambda (x) (= x 0)))))
        (process '(-1 0 1))
        "#,
        &mut interp,
        &mut env,
    )
    .await
    .unwrap();

    assert_eq!(res, Value::list(vec![Value::Integer(0)]));
}

#[tokio::test]
async fn local_imports_expose_only_qualified_exports_and_really_compile() {
    let dir = temp_dir("imports");
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("sub/dep.lisp"), "(defvar base 2) (defun hidden (x) (+ x base)) (defun add (x) (hidden x)) (export base add)").unwrap();
    fs::write(
        dir.join("a.lisp"),
        r#"(import "./sub/dep.lisp" :as d)
        (defun hidden (x) (* x d/base)) (defun answer (x) (d/add (hidden x))) (export answer)"#,
    )
    .unwrap();
    let (mut i, mut env) = setup();
    env.borrow_mut().push_source_dir(dir.clone());
    eval_str(
        r#"(defun earlier (b/add) b/add) (defun earlier-let () (let ((b/add 3)) b/add))
              (import "./a.lisp" :as a) (import "./sub/dep.lisp" :as b)
              (defun probe () (+ (a/answer 19) b/base))"#,
        &mut i,
        &mut env,
    )
    .await
    .unwrap();
    assert_eq!(
        eval_str("(let ((b/base 1)) b/base)", &mut i, &mut env)
            .await
            .unwrap(),
        Value::Integer(1)
    );
    assert_eq!(
        eval_str(
            "(let ((x 1)) (eval '(let ((b/base 2)) b/base)))",
            &mut i,
            &mut env
        )
        .await
        .unwrap(),
        Value::Integer(2)
    );
    for name in ["a/answer", "b/add", "probe"] {
        let Some(Value::UserFunc { jit_code, .. }) = env.borrow().get(name) else {
            panic!("{name}")
        };
        assert!(jit_code.is_some(), "{name}");
    }
    assert_eq!(
        eval_str("(probe)", &mut i, &mut env).await.unwrap(),
        Value::Integer(42)
    );
    // Clear all compiled pointers, including wrappers and private callees.
    let mut scopes = vec![env.clone()];
    let mut seen = std::collections::HashSet::new();
    while let Some(scope) = scopes.pop() {
        if !seen.insert(Rc::as_ptr(&scope)) {
            continue;
        }
        for value in scope.borrow_mut().values.values_mut() {
            if let Value::UserFunc {
                jit_code,
                env: Some(captured),
                ..
            } = value
            {
                assert!(jit_code.is_some());
                *jit_code = None;
                scopes.push(captured.clone());
            }
        }
    }
    assert_eq!(
        eval_str("(probe)", &mut i, &mut env).await.unwrap(),
        Value::Integer(42)
    );
    assert_eq!(
        eval_str("(earlier (list 1 2))", &mut i, &mut env)
            .await
            .unwrap(),
        Value::list(vec![Value::Integer(1), Value::Integer(2)])
    );
    assert_eq!(
        eval_str("(earlier-let)", &mut i, &mut env).await.unwrap(),
        Value::Integer(3)
    );
    for name in [
        "hidden", "a/hidden", "b/hidden", "d/add", "a/d/add", "answer", "base",
    ] {
        assert!(env.borrow().get(name).is_none(), "{name}");
    }
    for expr in [
        r#"(import "a.lisp" :as a)"#,
        "(setq b/base 5)",
        "(defun a/answer () 0)",
        "(b/hidden 1)",
        "(export probe)",
        r#"(if true (import "./a.lisp" :as c) nil)"#,
    ] {
        assert!(eval_str(expr, &mut i, &mut env).await.is_err(), "{expr}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn local_imports_allow_assignment_only_to_shadowing_bindings() {
    let dir = temp_dir("import-shadowing");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("dep.lisp"), "(defvar n 7) (export n)").unwrap();
    let (mut i, mut env) = setup();
    env.borrow_mut().push_source_dir(dir.clone());
    eval_str(
        r#"(import "dep.lisp" :as d)
           (defun change (d/n)
             (setq d/n (+ d/n 1))
             (let* ((d/n (+ d/n 1)) (x (setq d/n (+ d/n 1)))) x))"#,
        &mut i,
        &mut env,
    )
    .await
    .unwrap();
    let Some(Value::UserFunc {
        jit_code: Some(_), ..
    }) = env.borrow().get("change")
    else {
        panic!("change should JIT compile");
    };
    for compiled in [true, false] {
        if !compiled {
            let mut scope = env.borrow_mut();
            let Some(Value::UserFunc { jit_code, .. }) = scope.values.get_mut("change") else {
                unreachable!()
            };
            *jit_code = None;
        }
        assert_eq!(
            eval_str("(change 39)", &mut i, &mut env).await.unwrap(),
            Value::Integer(42)
        );
        assert_eq!(env.borrow().get("d/n"), Some(Value::Integer(7)));
    }
    for src in [
        "(setq d/n 0)",
        "(defun bad () (setq d/n 0))",
        "(let ((d/n 1) (x (setq d/n 0))) x)",
        "(let ((x 3)) (eval '(setq d/n 0)))",
    ] {
        let err = eval_str(src, &mut i, &mut env).await.unwrap_err();
        assert!(
            err.to_string().contains("cannot redefine imported name"),
            "{err}"
        );
    }
    assert_eq!(env.borrow().get("d/n"), Some(Value::Integer(7)));
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failed_imports_can_retry_without_leaking_bindings() {
    let dir = temp_dir("retry");
    fs::create_dir_all(&dir).unwrap();
    let (mut i, mut env) = setup();
    env.borrow_mut().push_source_dir(dir.clone());
    let a = dir.join("a.lisp");
    let import = r#"(import "./a.lisp" :as a)"#;
    fs::write(&a, r#"(import "b.lisp" :as b) (defvar n 1) (export n)"#).unwrap();
    fs::write(
        dir.join("b.lisp"),
        r#"(import "a.lisp" :as a) (export bad)"#,
    )
    .unwrap();
    let error = eval_str(import, &mut i, &mut env)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("a.lisp ->") && error.contains("b.lisp ->") && error.ends_with("a.lisp"),
        "{error}"
    );
    eval_str("(defvar outside 3)", &mut i, &mut env)
        .await
        .unwrap();
    for source in [
        "(defvar n 1) (export n) (throw 3)",
        "(defun n () outside) (export n)",
        "(defmacro n () 1) (export n)",
        "(export n)",
    ] {
        fs::write(&a, source).unwrap();
        assert!(eval_str(import, &mut i, &mut env).await.is_err());
        assert!(env.borrow().get("a/n").is_none());
    }
    fs::write(a, "(defvar n 42) (export n)").unwrap();
    eval_str(import, &mut i, &mut env).await.unwrap();
    assert_eq!(env.borrow().get("a/n"), Some(Value::Integer(42)));
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn import_retry_keeps_completed_dependencies_and_legacy_cache_separate() {
    let dir = temp_dir("completed");
    fs::create_dir_all(&dir).unwrap();
    let dep = dir.join("dep.lisp");
    let path = dir.join("entry.lisp");
    fs::write(&dep, "(defvar n 40) (export n)").unwrap();
    fs::write(
        &path,
        r#"(import "dep.lisp" :as d) (defun f () d/n) (export f) (throw 1)"#,
    )
    .unwrap();
    let (mut i, mut env) = setup();
    env.borrow_mut().push_source_dir(dir.clone());
    let import = r#"(import "./entry.lisp" :as lib)"#;
    assert!(eval_str(import, &mut i, &mut env).await.is_err());
    assert!(env.borrow().get("lib/f").is_none());
    fs::write(&dep, "(defvar n 0) (export n)").unwrap();
    fs::write(
        &path,
        r#"(import "./dep.lisp" :as d) (defun f () (+ 2 d/n)) (export f)"#,
    )
    .unwrap();
    eval_str(import, &mut i, &mut env).await.unwrap();
    assert_eq!(
        eval_str("(lib/f)", &mut i, &mut env).await.unwrap(),
        Value::Integer(42)
    );
    assert!(env.borrow().loaded_modules.is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn cancelled_nested_file_evaluation_restores_directory_and_allows_retry() {
    use futures::FutureExt;
    let (mut interpreter, mut env) = setup();
    let dir = temp_dir("cancel");
    let nested = dir.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let entry = nested.join("entry.lisp");
    let child = nested.join("child.lisp");
    fs::write(&entry, r#"(require "./child.lisp")"#).unwrap();
    fs::write(&child, "(pause)").unwrap();
    env.borrow_mut().push_source_dir(dir.clone());
    env.borrow_mut().set(
        "pause".into(),
        Value::NativeFunc(|_| Box::pin(std::future::pending())),
    );
    let source = r#"(load "./nested/entry.lisp")"#;
    assert!(
        eval_str(source, &mut interpreter, &mut env)
            .now_or_never()
            .is_none()
    );
    assert_eq!(env.borrow().current_source_dir(), dir);
    // A retry must also keep the recursion guard for its own file.
    fs::write(&child, r#"(require "./child.lisp") 42"#).unwrap();
    assert_eq!(
        eval_str(source, &mut interpreter, &mut env).await.unwrap(),
        Value::Integer(42)
    );
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn suspended_load_does_not_change_a_siblings_relative_path() {
    use futures::FutureExt;
    let (mut interpreter, mut env) = setup();
    let dir = temp_dir("suspended");
    let nested = dir.join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::write(
        nested.join("entry.lisp"),
        r#"(pause) (load "./value.lisp")"#,
    )
    .unwrap();
    fs::write(nested.join("value.lisp"), "11").unwrap();
    fs::write(dir.join("value.lisp"), "22").unwrap();
    env.borrow_mut().push_source_dir(dir.clone());
    env.borrow_mut().set(
        "pause".into(),
        Value::NativeFunc(|_| {
            Box::pin(async {
                tokio::task::yield_now().await;
                Ok(Value::Nil)
            })
        }),
    );
    let mut sibling = env.clone();
    let mut work = Box::pin(eval_str(
        r#"(load "./nested/entry.lisp")"#,
        &mut interpreter,
        &mut env,
    ));
    assert!(work.as_mut().now_or_never().is_none());
    let other = eval_str(
        r#"(load "./value.lisp")"#,
        &mut default_interpreter(),
        &mut sibling,
    )
    .await
    .unwrap();
    assert_eq!(other, Value::Integer(22));
    assert_eq!(work.await.unwrap(), Value::Integer(11));
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn child_tasks_inherit_the_source_at_launch() {
    let dir = temp_dir("child-source");
    let nested = dir.join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::write(dir.join("v.lisp"), "22").unwrap();
    fs::write(nested.join("v.lisp"), "11").unwrap();
    fs::write(
        nested.join("entry.lisp"),
        r#"
        (let ((c (chan)))
          (spawn (lambda () (send c (load "./v.lisp"))))
          [(recv c) (await (task (lambda () (load "./v.lisp"))))])
    "#,
    )
    .unwrap();
    let (mut interp, mut env) = setup();
    env.borrow_mut().push_source_dir(dir.clone());
    let local = tokio::task::LocalSet::new();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        local.run_until(eval_str(
            r#"(load "./nested/entry.lisp")"#,
            &mut interp,
            &mut env,
        )),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, Value::vector(vec![Value::Integer(11); 2]));
    fs::remove_dir_all(dir).unwrap();
}
