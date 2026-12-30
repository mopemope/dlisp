//! Behavior tests for the Clojure-flavoured collection helpers in the
//! bundled stdlib (`stdlib/src/core.lisp`), loaded via `(require "core")`.
//!
//! Compiled-path parity for these functions is pinned by
//! `example-lisp/stdlib_collections.lisp` in `cli/tests/parity_golden_tests.rs`.

use dlisp_core::ast::Value;
use dlisp_core::interpreter::{default_env, default_interpreter};
use dlisp_core::parser::parse;
use std::cell::RefCell;
use std::future::Future;
use std::panic::{UnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;
use std::sync::{OnceLock, mpsc};
use std::thread;

type TestJob = Box<dyn FnOnce() + Send>;

fn run_on_gc_thread<Fut>(test: impl FnOnce() -> Fut + Send + UnwindSafe + 'static)
where
    Fut: Future<Output = ()>,
{
    // Keep the thread that initializes Boehm GC alive for the whole test binary.
    // Only the job crosses threads. The future and its DLisp values stay on the worker.
    static GC_THREAD: OnceLock<mpsc::Sender<TestJob>> = OnceLock::new();
    let jobs = GC_THREAD.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<TestJob>();
        thread::Builder::new()
            .name("stdlib-gc".into())
            .spawn(move || {
                dlisp_runtime::dlisp_gc_init();
                for job in receiver {
                    job();
                }
            })
            .expect("start stdlib GC thread");
        sender
    });

    let (result_sender, result_receiver) = mpsc::channel();
    jobs.send(Box::new(move || {
        let result = catch_unwind(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build stdlib test runtime")
                .block_on(test());
        });
        let _ = result_sender.send(result);
    }))
    .expect("submit stdlib test");

    if let Err(payload) = result_receiver.recv().expect("receive stdlib test result") {
        // Libtest captures output per test, so report the worker's message here.
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied());
        if let Some(message) = message {
            eprintln!("{message}");
        }
        resume_unwind(payload);
    }
}

macro_rules! stdlib_test {
    ($name:ident, $test:expr) => {
        #[test]
        fn $name() {
            run_on_gc_thread(|| $test);
        }
    };
}

fn setup() -> (
    dlisp_core::interpreter::Interpreter,
    Rc<RefCell<dlisp_core::environment::Environment>>,
) {
    (default_interpreter(), default_env())
}

async fn eval_str(
    src: &str,
    interpreter: &mut dlisp_core::interpreter::Interpreter,
    env: &mut Rc<RefCell<dlisp_core::environment::Environment>>,
) -> Value {
    // Load the bundled stdlib first; `require` caches, so repeats are free.
    let pre = parse("(require \"core\")").unwrap();
    for expr in pre {
        interpreter.eval(expr, env).await.unwrap();
    }
    let exprs = parse(src).unwrap();
    let mut result = Value::Nil;
    for expr in exprs {
        result = interpreter.eval(expr, env).await.unwrap();
    }
    result
}

fn list_of(nums: &[i64]) -> Value {
    Value::List(nums.iter().map(|n| Value::Integer(*n)).collect())
}

stdlib_test!(test_member_and_distinct, async {
    let (mut i, mut e) = setup();
    assert_eq!(
        eval_str("(member? 2 '(1 2 3))", &mut i, &mut e).await,
        Value::Bool(true)
    );
    // `some` yields nil when no element matches.
    assert_eq!(
        eval_str("(member? 9 '(1 2 3))", &mut i, &mut e).await,
        Value::Nil
    );
    assert_eq!(
        eval_str("(distinct '(1 2 1 3 2))", &mut i, &mut e).await,
        list_of(&[1, 2, 3])
    );
});

stdlib_test!(collection_loops_stop_and_keep_first_occurrences, async {
    check_core_expression(
        r#"(let ((seen (atom [])) (keys-seen (atom [])))
             [(find-index (lambda (x)
                            (reset! seen (conj (deref seen) x))
                            (if (= x :stop) true (if (= x :late) (throw x) false)))
                          '(nil false 0 :stop :late))
              (deref seen) (find-index nil (list)) (count-while nil [])
              (distinct-by (lambda (x) (reset! keys-seen (conj (deref keys-seen) x)) (abs x))
                           '(1 -1 -2 2))
              (deref keys-seen) (distinct-by nil nil) (distinct-by nil (list)) (distinct-by nil [])
              (match {:k false} (({:k v} :when true) v) (_ (throw :unexpected)))])"#,
        &["find-index", "count-while", "distinct-by"],
        "[3 [nil false 0 :stop] nil 0 (1 -2) [1 -1 -2 2] nil () [] false]",
    )
    .await;
});

stdlib_test!(
    find_index_handles_zero_and_stops_at_the_first_match,
    async {
        check_core_expression(
            "[(find-index identity [true false]) (find-index identity '(nil false true))
          (find-index identity [false nil]) (count-while identity [true true false])]",
            &["find-index", "count-while"],
            "[0 2 nil 2]",
        )
        .await;
    }
);

stdlib_test!(collection_callbacks_keep_the_callers_loop, async {
    let (mut i, mut e) = setup();
    // A recur crossing a function boundary is interpreter-only.
    let result = eval_str(
        r#"(require "clojure")
           [(loop [x 0] (if x :found (find-index (lambda (v) (recur 1)) [5])))
            (loop [x 0] (if x :stopped (reduce (lambda (a v) (recur 1)) 0 '(5))))
            (loop [x 0] (if x :lazy (reduce (lambda (a v) (recur 1)) 0 (lazy-seq [5]))))
            (loop [x 0] (if x :filtered (first (filter (lambda (v) (recur 1)) (lazy-seq [5])))))
            (loop [x 0] (if x :mapped (first (sequence (map (lambda (v) (recur 1))) [5]))))]"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(
        result,
        parse("[:found :stopped :lazy :filtered :mapped]")
            .unwrap()
            .remove(0)
    );
});

stdlib_test!(collection_traversal_survives_rebound_arithmetic, async {
    let (mut i, mut e) = setup();
    let result = eval_str(
        r#"(defun + (i delta) i)
           (let ((seen (atom [])))
             [(find-index (lambda (x)
                            (when (member? x (deref seen)) (throw :duplicate))
                            (reset! seen (conj (deref seen) x)) false) [1 2])
              (deref seen)])"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(result, parse("[nil [1 2]]").unwrap().remove(0));
    let (mut i, mut e) = setup();
    let result = eval_str(
        r#"(require "clojure")
           (defun inc (x) (identity x))
           (reduce (lambda (acc x)
                     (if (member? x acc) (throw :duplicate) (conj acc x)))
                   [] [1 2])"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(result, parse("[1 2]").unwrap().remove(0));
    assert_eq!(
        eval_str("(find-index identity [false true])", &mut i, &mut e).await,
        Value::Integer(1)
    );
});

stdlib_test!(range_prepends_before_advancing, async {
    let (mut i, mut e) = setup();
    let result = eval_str(
        r#"(defun cons (x acc) (throw :prepend))
           (try (range 9223372036854775806 9223372036854775807 2)
                (catch e (error-value e)))"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(result, parse(":prepend").unwrap().remove(0));
});

stdlib_test!(test_frequencies, async {
    let (mut i, mut e) = setup();
    assert_eq!(
        eval_str("(get (frequencies '(a b a c a)) 'a)", &mut i, &mut e).await,
        Value::Integer(3)
    );
    assert_eq!(
        eval_str("(get (frequencies '(x y)) 'z)", &mut i, &mut e).await,
        Value::Nil
    );
});

stdlib_test!(group_by_preserves_order_and_calls_once_per_item, async {
    let source = r#"
      (defun grouped ()
        (let* ((seen (atom []))
               (groups (group-by (lambda (x)
                                   (reset! seen (conj (deref seen) x))
                                   (if (= (% x 2) 0) nil :odd))
                                 [5 2 3 4 1 3])))
          [(get groups :odd) (get groups nil) (deref seen)
           (get (group-by (lambda (x) :all) '(nil false 0)) :all)
           (get (group-by identity [2 1 3]) 1)
           (count (group-by (lambda (x) (throw :unexpected)) nil))
           (try (group-by (lambda (x) (throw x)) [7 8])
                (catch e (error-value e)))]))"#;
    let expected = parse("[(5 3 1 3) (2 4) [5 2 3 4 1 3] (nil false 0) (1) 0 7]")
        .unwrap()
        .remove(0);
    for compiled in [false, true] {
        let (mut i, mut e) = setup();
        eval_str(source, &mut i, &mut e).await;
        for name in ["group-by", "grouped"] {
            let mut f = e.borrow().get(name).unwrap();
            let Value::UserFunc { jit_code, body, .. } = &mut f else {
                panic!("{name} must be a function");
            };
            assert!(jit_code.is_some(), "{name} must compile");
            if compiled {
                body.clear();
            } else {
                *jit_code = None;
            }
            e.borrow_mut().set(name.into(), f);
        }
        assert_eq!(eval_str("(grouped)", &mut i, &mut e).await, expected);
    }
});

stdlib_test!(test_merge_with, async {
    let (mut i, mut e) = setup();
    assert_eq!(
        eval_str(
            "(get (merge-with (lambda (x y) (+ x y)) {:a 1 :b 2} {:b 10 :c 3}) :b)",
            &mut i,
            &mut e
        )
        .await,
        Value::Integer(12)
    );
    assert_eq!(
        eval_str(
            "(get (merge-with (lambda (x y) (+ x y)) {:a 1} {:c 3}) :c)",
            &mut i,
            &mut e
        )
        .await,
        Value::Integer(3)
    );
});

stdlib_test!(test_get_in_assoc_in_update_in, async {
    let (mut i, mut e) = setup();
    assert_eq!(
        eval_str("(get-in {:a {:b 7}} [:a :b])", &mut i, &mut e).await,
        Value::Integer(7)
    );
    assert_eq!(
        eval_str("(get-in {} [:a :b])", &mut i, &mut e).await,
        Value::Nil
    );
    assert_eq!(
        eval_str("(get-in (assoc-in {} [:a :b] 5) [:a :b])", &mut i, &mut e).await,
        Value::Integer(5)
    );
    // update-in walks through an explicitly created nested map.
    assert_eq!(
        eval_str(
            "(get-in (update-in {:counter 41} [:counter] inc) [:counter])",
            &mut i,
            &mut e
        )
        .await,
        Value::Integer(42)
    );
});

stdlib_test!(nested_updates_reject_empty_paths, async {
    let (mut i, mut e) = setup();
    eval_str("nil", &mut i, &mut e).await;
    // Bound recursion even if the guard disappears.
    i.max_eval_depth = 36;
    for name in ["assoc-in", "assoc-in-at", "update-in", "update-in-at"] {
        let mut function = e.borrow().get(name).unwrap();
        let Value::UserFunc { jit_code, .. } = &mut function else {
            panic!("expected {name} function");
        };
        assert!(jit_code.is_some(), "{name} must compile");
        *jit_code = None;
        e.borrow_mut().set(name.into(), function);
    }
    for (name, value) in [("assoc-in", "1"), ("update-in", "inc")] {
        let code = format!("(try ({name} {{}} [] {value}) (catch e (error-value e)))");
        assert_eq!(
            eval_str(&code, &mut i, &mut e).await,
            Value::String(format!("{name} requires a non-empty path"))
        );
    }
});

stdlib_test!(partition_rejects_invalid_sizes_before_iterating, async {
    let (mut i, mut e) = setup();
    eval_str("nil", &mut i, &mut e).await;
    let mut partition = e.borrow().get("partition").unwrap();
    let Value::UserFunc { jit_code, .. } = &mut partition else {
        panic!("expected partition function");
    };
    assert!(jit_code.is_some());
    let expected = Value::String("partition requires a positive integer size".into());
    // Empty input also exercises the compiled check without risking a loop.
    assert_eq!(
        eval_str(
            "(try (partition 0 []) (catch e (error-value e)))",
            &mut i,
            &mut e
        )
        .await,
        expected
    );

    // Guard the interpreter case against an infinite loop if the check regresses.
    *jit_code = None;
    e.borrow_mut().set("partition".into(), partition);
    eval_str(
        "(defun drop (n xs) (throw :unexpected-drop))",
        &mut i,
        &mut e,
    )
    .await;
    for width in ["0", "-1", "1.5", "nil"] {
        let code = format!("(try (partition {width} [1]) (catch e (error-value e)))");
        assert_eq!(eval_str(&code, &mut i, &mut e).await, expected, "{width}");
    }
});

stdlib_test!(test_partition, async {
    let (mut i, mut e) = setup();
    assert_eq!(
        eval_str("(partition 2 '(1 2 3 4 5))", &mut i, &mut e).await,
        Value::list(vec![list_of(&[1, 2]), list_of(&[3, 4]), list_of(&[5])])
    );
    assert_eq!(
        eval_str("(partition 3 '())", &mut i, &mut e).await,
        Value::Nil
    );
});

stdlib_test!(stdlib_interleave_supports_vectors_and_lists, async {
    let (mut i, mut e) = setup();
    eval_str("nil", &mut i, &mut e).await;
    let original = e.borrow().get("interleave").unwrap();
    for compiled in [false, true] {
        let mut function = original.clone();
        let Value::UserFunc { jit_code, body, .. } = &mut function else {
            panic!("expected interleave function");
        };
        assert!(jit_code.is_some());
        if compiled {
            body.clear();
        } else {
            *jit_code = None;
        }
        e.borrow_mut().set("interleave".into(), function);
        for (source, expected) in [
            ("(interleave [1 2] [3 4])", list_of(&[1, 3, 2, 4])),
            ("(interleave [1 2] '(3))", list_of(&[1, 3])),
            ("(interleave '(3) [1 2])", list_of(&[3, 1])),
            ("(interleave [1] [])", Value::Nil),
        ] {
            assert_eq!(
                eval_str(source, &mut i, &mut e).await,
                expected,
                "compiled={compiled} {source}"
            );
        }
    }
});

stdlib_test!(test_interleave, async {
    let (mut i, mut e) = setup();
    assert_eq!(
        eval_str("(interleave '(1 2 3) '(a b c))", &mut i, &mut e).await,
        Value::list(vec![
            Value::Integer(1),
            Value::Symbol("a".to_string()),
            Value::Integer(2),
            Value::Symbol("b".to_string()),
            Value::Integer(3),
            Value::Symbol("c".to_string()),
        ])
    );
    // Stops at the shorter collection.
    assert_eq!(
        eval_str("(interleave '(1 2) '(x))", &mut i, &mut e).await,
        Value::list(vec![Value::Integer(1), Value::Symbol("x".to_string())])
    );
});

stdlib_test!(test_match_literals_and_bindings, async {
    let (mut i, mut e) = setup();
    // Literal patterns use structural `=` equality.
    assert_eq!(
        eval_str("(match 42 (42 :answer) (_ :other))", &mut i, &mut e).await,
        Value::Keyword("answer".to_string())
    );
    assert_eq!(
        eval_str(
            r#"(match "hi" ("hi" :greeting) (_ :other))"#,
            &mut i,
            &mut e
        )
        .await,
        Value::Keyword("greeting".to_string())
    );
    assert_eq!(
        eval_str("(match :ok (:ok :fine) (_ :other))", &mut i, &mut e).await,
        Value::Keyword("fine".to_string())
    );
    // A plain symbol pattern binds the scrutinee; `_` matches without binding.
    assert_eq!(
        eval_str("(match 7 (n (* n n)) (_ nil))", &mut i, &mut e).await,
        Value::Integer(49)
    );
    // No matching clause yields nil.
    assert_eq!(
        eval_str("(match :nope (1 :one) ([a b] :pair))", &mut i, &mut e).await,
        Value::Nil
    );
});

stdlib_test!(test_match_guards_fall_through, async {
    let (mut i, mut e) = setup();
    assert_eq!(
        eval_str(
            "(let ((x 42)) (match {:v 1} (({:v x} :when false) :a) (_ x)))",
            &mut i,
            &mut e
        )
        .await,
        Value::Integer(42)
    );
    // A failed guard must fall through to later clauses.
    assert_eq!(
        eval_str(
            "(match 8 ((x :when (> x 10)) :big) ((x :when (> x 5)) :medium) (x :small))",
            &mut i,
            &mut e
        )
        .await,
        Value::Keyword("medium".to_string())
    );
    assert_eq!(
        eval_str(
            "(match 2 ((x :when (> x 10)) :big) ((x :when (> x 5)) :medium) (x :small))",
            &mut i,
            &mut e
        )
        .await,
        Value::Keyword("small".to_string())
    );
});

stdlib_test!(
    stdlib_match_binds_the_entire_sequence_for_a_leading_rest,
    async {
        let (mut i, mut e) = setup();
        eval_str(
            "(defun collect-rest (s) (match s ([&rest xs] xs) (_ :miss)))",
            &mut i,
            &mut e,
        )
        .await;
        let mut function = e.borrow().get("collect-rest").unwrap();
        let Value::UserFunc { jit_code, body, .. } = &mut function else {
            panic!("expected collect-rest function");
        };
        assert!(jit_code.is_some());
        body.clear();
        e.borrow_mut().set("collect-rest".into(), function);
        for input in ["[1 2 3]", "'(1 2)", "[]", "'()"] {
            let expected = eval_str(input, &mut i, &mut e).await;
            let source = format!("(collect-rest {input})");
            assert_eq!(eval_str(&source, &mut i, &mut e).await, expected, "{input}");
        }
    }
);

stdlib_test!(test_match_sequence_patterns, async {
    let (mut i, mut e) = setup();
    // Fixed-length sequence over lists and vectors.
    assert_eq!(
        eval_str("(match [1 2] ([a b] (+ a b)))", &mut i, &mut e).await,
        Value::Integer(3)
    );
    assert_eq!(
        eval_str("(match '(1 2) ([a b] (+ a b)))", &mut i, &mut e).await,
        Value::Integer(3)
    );
    // Wrong length must not match.
    assert_eq!(
        eval_str(
            "(match '(1 2 3) ([a b] :two) ([a b c] :three))",
            &mut i,
            &mut e
        )
        .await,
        Value::Keyword("three".to_string())
    );
    // `&rest` captures the tail.
    assert_eq!(
        eval_str("(match [1 2 3 4] ([a b &rest r] r))", &mut i, &mut e).await,
        Value::vector(vec![Value::Integer(3), Value::Integer(4)])
    );
});

stdlib_test!(test_match_map_and_nested_patterns, async {
    let (mut i, mut e) = setup();
    // Every key in the map pattern must be present.
    assert_eq!(
        eval_str("(match {:x 2 :y 3} ({:x x :y y} (+ x y)))", &mut i, &mut e).await,
        Value::Integer(5)
    );
    // A missing key means no match.
    assert_eq!(
        eval_str(
            "(match {:x 1} ({:x x :y y} :both) (_ :fallback))",
            &mut i,
            &mut e
        )
        .await,
        Value::Keyword("fallback".to_string())
    );
    // Nested composition: sequence of map and guard patterns.
    assert_eq!(
        eval_str(
            "(match [{:kind :add} 5] ([{:kind k} v] (list k v)))",
            &mut i,
            &mut e
        )
        .await,
        Value::list(vec![Value::Keyword("add".to_string()), Value::Integer(5),])
    );
    // The scrutinee is evaluated exactly once (side effects happen once).
    assert_eq!(
        eval_str(
            "(defvar calls (atom 0)) (defvar once (lambda () (reset! calls (+ (deref calls) 1)) 9)) \
             (match (once) (9 :nine)) (deref calls)",
            &mut i,
            &mut e
        )
        .await,
        Value::Integer(1)
    );
});

stdlib_test!(map_helpers_preserve_the_former_sentinel, async {
    let source = r#"(defun stdlib-map-probe ()
      (vector
        (merge-with (lambda (x y) (list x y)) {:k :dlisp-missing} {:k 1})
        (merge-with (lambda (x y) (list x y)) {:k nil} {:k 1})
        (merge-with (lambda (x y) (+ x y)) nil {:k 1})
        (merge-with (lambda (x y) (+ x y)) {:k 2} nil)
        (get-in {:k :dlisp-missing} [:k])
        (get-in {:k [nil :dlisp-missing]} [:k 1])
        (get-in {:k [nil :dlisp-missing]} [:k 2])))"#;
    let expected = r#"[(hash-map :k (list :dlisp-missing 1)) (hash-map :k (list nil 1))
                        {:k 1} {:k 2} :dlisp-missing :dlisp-missing nil]"#;

    for compiled in [false, true] {
        let (mut i, mut e) = setup();
        eval_str(source, &mut i, &mut e).await;
        for name in ["stdlib-map-probe", "merge-with", "get-in", "get-in-at"] {
            let mut function = e.borrow().get(name).unwrap();
            let Value::UserFunc { jit_code, .. } = &mut function else {
                panic!("{name} must be a user function");
            };
            assert!(jit_code.is_some(), "{name} must compile");
            if !compiled {
                *jit_code = None;
                e.borrow_mut().set(name.into(), function);
            }
        }
        let result = i
            .eval(parse("(stdlib-map-probe)").unwrap().remove(0), &mut e)
            .await
            .unwrap();
        let expected = i
            .eval(parse(expected).unwrap().remove(0), &mut e)
            .await
            .unwrap();
        assert_eq!(result, expected, "compiled={compiled}");
    }
});

stdlib_test!(test_module_assertions_match_in_interpreter_and_jit, async {
    for compiled in [false, true] {
        let (mut interpreter, mut env) = setup();
        let source = r#"(require "test")
            (defun probe ()
              [(assert-eq [1] [1.0])
               (try (assert-eq 1 2) (catch e (error-value e)))
               (try (assert-eq 1 "1") (catch e (error-value e)))
               (assert-throws (throw nil))
               (try (assert-throws false) (catch e (error-value e)))])"#;
        for form in parse(source).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for name in ["assert-eq", "probe"] {
            let mut function = env.borrow().get(name).unwrap();
            let Value::UserFunc { jit_code, .. } = &mut function else {
                panic!()
            };
            assert!(jit_code.is_some(), "{name} must compile");
            if !compiled {
                *jit_code = None;
                env.borrow_mut().set(name.into(), function);
            }
        }
        let result = interpreter
            .eval(parse("(probe)").unwrap().remove(0), &mut env)
            .await
            .unwrap();
        assert_eq!(
            result,
            Value::vector(vec![
                Value::Bool(true),
                Value::String("expected 1, got 2".into()),
                Value::String("expected 1 (integer), got 1 (string)".into()),
                Value::Bool(true),
                Value::String("expected an exception".into())
            ])
        );
    }
});

stdlib_test!(
    sequence_transforms_compile_and_match_the_interpreter,
    async {
        let source = r#"
      (defun transform-sample ()
        (let ((positive (lambda (x) (> x 0)))
              (seen (atom 0)))
          [(keep (lambda (x) x) [nil false 0 (list) 2])
           (keep-indexed (lambda (i x) (if x i nil)) '(true false true))
           (remove positive '(1 0 -2 3))
           (take-while positive [2 3 0 4])
           (drop-while positive '(2 3 0 4))
           (split-with (lambda (x) (reset! seen (+ (deref seen) 1)) (> x 0)) [2 3 0 4])
           (deref seen)
           (count-while positive nil)
           (get (zipmap [:a :b :a :c] '(1 nil 3)) :a)
           (contains? (zipmap [:a :b] [1 nil]) :b)
           (count (zipmap nil []))]))"#;
        let expected =
            parse("[[false 0 () 2] (0 2) (0 -2) [2 3] (0 4) [[2 3] [0 4]] 3 0 3 true 0]")
                .unwrap()
                .remove(0);
        for compiled in [false, true] {
            let (mut i, mut e) = setup();
            eval_str(source, &mut i, &mut e).await;
            for name in [
                "keep",
                "keep-indexed",
                "remove",
                "count-while",
                "take-while",
                "drop-while",
                "split-with",
                "zipmap",
                "transform-sample",
            ] {
                let mut function = e
                    .borrow()
                    .get(name)
                    .unwrap_or_else(|| panic!("missing {name}"));
                let Value::UserFunc { jit_code, .. } = &mut function else {
                    panic!("expected function {name}");
                };
                assert!(jit_code.is_some(), "{name} must compile");
                if !compiled {
                    *jit_code = None;
                    e.borrow_mut().set(name.into(), function);
                }
            }
            assert_eq!(
                eval_str("(transform-sample)", &mut i, &mut e).await,
                expected,
                "compiled={compiled}"
            );
        }
    }
);

stdlib_test!(agent_data_helpers_match_with_and_without_jit, async {
    let source = r#"
      (defun data-sample ()
        (let ((x :outer) (seen (atom 0)) (tested (atom 0)))
          [(if-let (x 0) :wrong x)
           (if-some [x false] x :wrong)
           (if-some (x nil) :wrong x)
           (when-some (y (do (reset! seen (+ (deref seen) 1)) 0)) (inc y))
           (deref seen)
           (some->> [1 2 3] (map inc) (filter positive?) sum)
           (some->> nil inc)
           (get-in-or {:rows [{:a nil}]} [:rows 0 :a] :missing)
           (get-in-or {:rows []} [:rows 0 :a] :missing)
           (get-in-or false [] :missing)
           (get (index-by abs [-1 1 2]) 1)
           (get (frequencies-by abs [-1 1 2]) 1)
           (distinct-by abs [-1 1 2 -2])
           (distinct-by identity '(nil false 0 nil false))
           (sum nil)
           (sum-by abs [-2 3])
           (find-index (lambda (v) (reset! tested (+ (deref tested) 1)) (= v 0)) [0 1])
           (deref tested)
           (find-index positive? [-1 0])
           (split-at 2 [1 2 3])
           (not-empty [])
           (not-empty "hi")
           (string-blank? "　 ")
           (string-blank? nil)
           (string-join "・" ["a" 0 false "猫"])
           (string-join "," nil)
           (try (sum-by (lambda (x) (throw x)) [42]) (catch e (error-value e)))]))"#;
    let expected = parse(r#"[:outer false :outer 1 1 9 nil nil :missing false 1 2 [-1 2] (nil false 0) 0 5 0 1 nil [[1 2] [3]] nil "hi" true true "a・0・false・猫" "" 42]"#).unwrap().remove(0);
    for compiled in [false, true] {
        let (mut i, mut e) = setup();
        eval_str(source, &mut i, &mut e).await;
        for name in [
            "get-in-or",
            "index-by",
            "frequencies-by",
            "distinct-by",
            "sum",
            "sum-by",
            "find-index",
            "split-at",
            "not-empty",
            "string-blank?",
            "string-join",
            "data-sample",
        ] {
            let mut function = e
                .borrow()
                .get(name)
                .unwrap_or_else(|| panic!("missing {name}"));
            let Value::UserFunc { jit_code, .. } = &mut function else {
                panic!("{name}")
            };
            assert!(jit_code.is_some(), "{name} must compile");
            if !compiled {
                *jit_code = None;
                e.borrow_mut().set(name.into(), function);
            }
        }
        assert_eq!(
            eval_str("(data-sample)", &mut i, &mut e).await,
            expected,
            "compiled={compiled}"
        );
    }
});

stdlib_test!(evaluated_presence_macros_use_definition_scope, async {
    let (mut i, mut e) = setup();
    let result = eval_str(
        "(let ((nil? (lambda (x) true)))
           (eval '[(some->> 1 inc) (if-some [x 1] x :missing) (when-some [x 0] x)]))",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(result, parse("[2 1 0]").unwrap().remove(0));
});

stdlib_test!(json_lines_helpers_compile_and_preserve_each_value, async {
    for compiled in [false, true] {
        let (mut i, mut e) = setup();
        eval_str(r#"(defun line-sample ()
                     [(json-lines-parse "")
                      (json-lines-parse (json-lines-stringify [nil false 0 "猫" [1]]))
                      (json-lines-stringify [])
                      (try (json-lines-parse "1

2")
                           (catch e (string-starts-with? (error-value e) "json-lines-parse line 2:")))])"#,
            &mut i, &mut e).await;
        for name in [
            "read-lines",
            "json-lines-parse",
            "json-lines-stringify",
            "read-json-lines",
            "write-json-lines",
            "line-sample",
        ] {
            let mut function = e
                .borrow()
                .get(name)
                .unwrap_or_else(|| panic!("missing {name}"));
            let Value::UserFunc { jit_code, .. } = &mut function else {
                panic!("{name}")
            };
            assert!(jit_code.is_some(), "{name} must compile");
            if !compiled {
                *jit_code = None;
                e.borrow_mut().set(name.into(), function);
            }
        }
        let expected = parse(r#"[[] [nil false 0 "猫" [1]] "" true]"#)
            .unwrap()
            .remove(0);
        assert_eq!(
            eval_str("(line-sample)", &mut i, &mut e).await,
            expected,
            "compiled={compiled}"
        );
    }
});

stdlib_test!(json_lines_stringify_uses_lf_even_with_crlf_source, async {
    let (mut i, mut e) = setup();
    let source = dlisp_stdlib::get_module("core")
        .unwrap()
        .replace("\r\n", "\n")
        .replace('\n', "\r\n");
    for form in parse(&source).unwrap() {
        i.eval(form, &mut e).await.unwrap();
    }
    let expr = parse("(json-lines-stringify [1 false nil])")
        .unwrap()
        .remove(0);
    assert_eq!(
        i.eval(expr, &mut e).await.unwrap(),
        Value::String("1\nfalse\nnull\n".into())
    );
});

stdlib_test!(
    storage_and_supervision_helpers_compile_and_run_without_jit,
    async {
        let (mut interpreter, mut env) = setup();
        eval_str(
            r#"(require "db") (require "supervisor")"#,
            &mut interpreter,
            &mut env,
        )
        .await;
        for name in [
            "call-with-db",
            "db-query-one",
            "queue-init!",
            "enqueue!",
            "queue-claim!",
            "queue-ack!",
            "queue-nack!",
            "queue-finish!",
            "retry",
            "supervisor-loop",
            "supervisor-attempt",
            "supervise",
            "supervisor-start",
            "supervisor-stop",
            "supervisor-status",
        ] {
            let mut helper = env.borrow().get(name).unwrap();
            let Value::UserFunc { jit_code, .. } = &mut helper else {
                panic!("expected {name}")
            };
            assert!(jit_code.is_some(), "{name} must compile");
            *jit_code = None;
            env.borrow_mut().set(name.into(), helper);
        }
        // Fail after the first launch, independent of map iteration order.
        // The failing child is never added to the cleanup group.
        assert_eq!(
            eval_str(
                r#"(defvar launched (atom 0)) (defvar stopped (atom 0))
                    (defun supervise (opts f &rest args)
                        (reset! launched (+ (deref launched) 1))
                        (if (= (deref launched) 2) (throw :launch) :running))
                    (defun supervisor-stop (group) (reset! stopped (count group)))
                    (defvar original-cdr cdr)
                    (defun cdr (xs) (throw :tail))
                    (try (supervisor-start {:a [{} +] :b [{} +]})
                         (catch e (defun cdr (xs) (original-cdr xs))
                                  (if (= (error-value e) :launch) (deref stopped) -1)))"#,
                &mut interpreter,
                &mut env
            )
            .await,
            Value::Integer(1)
        );
        assert_eq!(
            eval_str(
                r#"(with-db (db ":memory:")
       (queue-init! db)
       (enqueue! db "job" {"amount" 21})
       (let ((j (queue-claim! db 3000)))
         (queue-ack! db j)
         (retry {:retry? (lambda (err) false)} * 2 (get (get j :payload) "amount"))))"#,
                &mut interpreter,
                &mut env
            )
            .await,
            Value::Integer(42)
        );
    }
);

stdlib_test!(cluster_helpers_compile_and_run_without_jit, async {
    let (mut interpreter, mut env) = setup();
    eval_str(r#"(require "cluster")"#, &mut interpreter, &mut env).await;
    for name in [
        "cluster-update!",
        "service-registry",
        "service-register!",
        "service-live",
        "service-discover",
        "service-remove!",
        "rpc-dispatch",
        "rpc-result",
        "discovery-methods",
        "cluster-handler",
        "counter-add!",
        "metric-update!",
        "metrics",
    ] {
        let mut helper = env.borrow().get(name).unwrap();
        let Value::UserFunc { jit_code, .. } = &mut helper else {
            panic!("expected {name}")
        };
        assert!(jit_code.is_some(), "{name} must compile");
        *jit_code = None;
        env.borrow_mut().set(name.into(), helper);
    }
    assert_eq!(
        eval_str(
            r#"(let ((r (service-registry)) (m (metrics)))
       (service-register! r "svc" "http://host" 30000)
       (counter-add! m "n" 41)
       (let ((reply (rpc-dispatch (discovery-methods r)
          {"jsonrpc" "2.0" "method" "service.discover" "id" 1 "params" {"name" "svc"}})))
         (counter-add! m "n" (count (rpc-result 1 reply)))))"#,
            &mut interpreter,
            &mut env
        )
        .await,
        Value::Integer(42)
    );
});

async fn check_core_expression(body: &str, helpers: &[&str], expected: &str) {
    check_expression("core", body, helpers, expected).await;
}

async fn check_expression(module: &str, body: &str, helpers: &[&str], expected: &str) {
    // Return a boolean so a result that may contain a closure never needs
    // to cross the JIT boundary. Empty the fallback body on the compiled run.
    // A user-defined reducer or method can also throw a closure. Confine
    // exceptions to the compiled frame so the bridge only sees a bool.
    let source = format!(
        r#"(require "{module}") (defun sample () (try (= {body} '{expected}) (catch err false)))"#
    );
    for compiled in [false, true] {
        let (mut i, mut e) = setup();
        eval_str(&source, &mut i, &mut e).await;
        for name in helpers.iter().copied().chain(["sample"]) {
            let Some(Value::UserFunc { jit_code, .. }) = e.borrow().get(name) else {
                panic!("expected function {name}");
            };
            assert!(jit_code.is_some(), "{name} must compile");
        }
        for (name, value) in &mut e.borrow_mut().values {
            if let Value::UserFunc { jit_code, body, .. } = value {
                if !compiled {
                    *jit_code = None;
                } else if name == "sample" {
                    body.clear();
                }
            }
        }
        assert_eq!(
            eval_str("(sample)", &mut i, &mut e).await,
            Value::Bool(true),
            "compiled={compiled}: {source}"
        );
    }
}

stdlib_test!(clojure_function_combinators, async {
    check_core_expression(
        r#"(let* ((seen (atom []))
                  (f (partial vector (do (reset! seen (conj (deref seen) :prefix)) :a) :b))
                  (g (juxt (lambda (x) (reset! seen (conj (deref seen) :first)) (inc x))
                           (lambda (x) (reset! seen (conj (deref seen) :second)) (dec x))))
                  (defaults (fnil vector 1 2 3)))
             [((comp) false) ((comp +) 2 3) ((comp inc abs -) 2 7)
              (f) (f :c :d) ((partial +) 1 2)
              ((complement <) 3 2) ((complement identity) 0)
              (g 5) (deref seen) ((juxt + * -) 5 3)
              (defaults nil false 0 nil) (defaults nil nil)
              (get (update {} :n (fnil + 0) 7) :n)
              (try (defaults nil) (catch e :arity))
              (try (fnil + 1 2 3 4) (catch e :defaults))
              (try ((comp inc (lambda (x) (throw x))) :stop) (catch e (error-value e)))])"#,
        &["comp", "partial", "complement", "juxt", "fnil"],
        "[false 5 6 [:a :b] [:a :b :c :d] 3 true true [6 4] [:prefix :first :second] [8 15 2] [1 false 0 nil] [1 2] 7 :arity :defaults :stop]",
    ).await;
});

stdlib_test!(clojure_combinators_preserve_nested_callback_writes, async {
    let (mut i, mut e) = setup();
    eval_str(
        "(defun through-comp ()
           (let ((g (local-cell nil)))
             (((comp identity (lambda () (lambda () (g (lambda () 5)))))))
             (g)))
         (defun through-juxt ()
           (let ((g (local-cell nil)))
             ((nth ((juxt (lambda () (lambda () (g (lambda () 6)))))) 0))
             (g)))",
        &mut i,
        &mut e,
    )
    .await;
    for name in ["through-comp", "through-juxt"] {
        assert!(matches!(
            e.borrow().get(name),
            Some(Value::UserFunc {
                jit_code: Some(_),
                ..
            })
        ));
    }
    assert_eq!(
        eval_str("[((through-comp)) ((through-juxt))]", &mut i, &mut e).await,
        parse("[5 6]").unwrap().remove(0)
    );
});

stdlib_test!(clojure_threading_orders_tests_and_effects, async {
    check_core_expression(
        r#"(let ((trace (atom [])) (n 10))
             [(cond-> (do (reset! trace (conj (deref trace) :start)) n)
                (do (reset! trace (conj (deref trace) :a)) false) (+ (throw :skipped))
                (do (reset! trace (conj (deref trace) :b)) true) (- 3)
                true inc)
              (deref trace) (cond->> 3 true (- 10) true dec)
              (cond-> nil true (list 1)) (cond->> false) (cond-> 0)
              (deref (doto (do (reset! trace (conj (deref trace) :once)) (atom 2))
                       (swap! + 1) (swap! * 4)))
              (deref trace) (doto n) (doto n inc dec)])"#,
        &["expand-conditional-thread"],
        "[8 [:start :a :b] 6 (nil 1) false 0 12 [:start :a :b :once] 10 10]",
    )
    .await;
});

stdlib_test!(
    clojure_macros_reject_invalid_clauses_before_evaluation,
    async {
        let (mut i, mut e) = setup();
        eval_str("(defvar seen (atom false))", &mut i, &mut e).await;
        for (expr, message) in [
            ("(cond-> (reset! seen true) true)", "test/form pairs"),
            ("(cond->> 1 false inc true)", "test/form pairs"),
            ("(for [] 1)", "binding pairs"),
            ("(doseq [x] x)", "binding pairs"),
            ("(for [:when true x [1]] x)", "binding pairs"),
            (
                "(for [x (reset! seen true) :bad true] x)",
                "unknown comprehension modifier",
            ),
            ("(doseq [x [] :let [y]] y)", ":let requires"),
            ("(for [[x 1] []] x)", "vector of names"),
        ] {
            let error = i
                .eval(parse(expr).unwrap().remove(0), &mut e)
                .await
                .unwrap_err();
            let diagnostic = error.diagnostic("Error", i.last_error.take().as_ref());
            assert!(diagnostic.contains(message), "{expr}: {diagnostic}");
        }
        assert_eq!(
            eval_str("(deref seen)", &mut i, &mut e).await,
            Value::Bool(false)
        );
    }
);

stdlib_test!(
    clojure_comprehensions_keep_builtin_bindings_in_eval,
    async {
        let (mut i, mut e) = setup();
        for name in [
            "conj",
            "nth",
            "get",
            "map?",
            "set?",
            "keys",
            "set-items",
            "local-cell",
        ] {
            let source = format!(
                "(let (({name} (lambda (&rest args) :wrong)))
               (eval '(for [[k v] {{:a 3}} x #{{1}}] [k v x])))"
            );
            assert_eq!(
                eval_str(&source, &mut i, &mut e).await,
                parse("[[:a 3 1]]").unwrap().remove(0),
                "{name}"
            );
        }
    }
);

stdlib_test!(clojure_comprehensions_scope_modifiers_per_binding, async {
    check_core_expression(
        r#"(let ((seen (atom [])) (calls (atom 0)) (x :outer))
            [(for [x [1 2 3] :when (/= x 2)
                   y (do (reset! calls (inc (deref calls))) (range 5))
                   :while (< y x) :let [a (+ x y) b (inc a)] :when (> b 2)]
               [x y b])
             (deref calls) x (for [v '(nil false 0)] v) (for [v nil] (throw v))
             (let ((get nil) (conj nil) (nth nil) (keys nil) (map? nil))
               (for [[k v] {:a 3}] [k v]))
             (sort (for [n #{2 3 2}] n))
             (doseq [x '(1 2) y [0 1 2] :when y :while (< y 2)]
               (reset! seen (conj (deref seen) [x y])) false)
             (deref seen)
             (try (for [v [1 2 3]] (if (= v 2) (throw v) v)) (catch e (error-value e)))])"#,
        &["expand-comprehension"],
        "[[[3 0 4] [3 1 5] [3 2 6]] 2 :outer [nil false 0] [] [[:a 3]] [2 3] nil [[1 1] [2 1]] 2]",
    )
    .await;
});

stdlib_test!(
    clojure_comprehensions_allow_recur_to_the_enclosing_loop,
    async {
        check_core_expression(
            "(loop [x 0]
           (for [i [1 2] :while (< i 2)] (when (< x 2) (recur (+ x i))))
           (doseq [i [2 3]] (when (< x 4) (recur (+ x i))))
           x)",
            &[],
            "4",
        )
        .await;
    }
);

stdlib_test!(lazy_sequences_memoize_without_reading_ahead, async {
    check_expression(
        "clojure",
        r#"(let* ((seen (atom []))
                  (xs (lazy-seq (reset! seen (conj (deref seen) :start))
                                (cons nil (lazy-seq (reset! seen (conj (deref seen) :end)) [false 0]))))
                  (ys (map inc (filter positive? (iterate inc -2)))))
             [(realized? xs) (take 0 xs) (deref seen) (first xs) (first xs) (realized? xs)
              (take 1 xs) (deref seen) (first (next xs)) (doall xs) (deref seen)
              (seq (lazy-seq nil)) (first (lazy-seq [])) (rest (lazy-seq nil))
              (take 3 ys) (first (drop 15 ys)) (take 2 (repeat nil))
              (doall (repeat 2 false)) (doall (repeatedly 2 (constantly 0)))
              (try (first (lazy-seq (throw :delayed))) (catch e (error-value e)))])"#,
        &["make-lazy-step", "seq-step", "lazy-cons", "lazy-map", "lazy-filter", "iterate", "first", "rest", "next", "take", "drop"],
        "[false [] [] nil nil true [nil] [:start] false [nil false 0] [:start :end] nil nil nil [2 3 4] 17 [nil nil] [false false] [0 0] :delayed]",
    ).await;
});

stdlib_test!(lazy_cells_retry_and_keep_lexical_values, async {
    check_expression(
        "clojure",
        r#"(let* ((calls (atom 0))
                  (xs (lazy-seq
                        (reset! calls (inc (deref calls)))
                        (if (= (deref calls) 1)
                            (throw :retry)
                            [(lambda () (deref calls))])))
                  (xf (comp (drop 1) (take 1)))
                  (a (xf (completing conj)))
                  (b (xf (completing conj))))
             [(try (first xs) (catch err (error-value err)))
              (realized? xs) ((first xs)) (realized? xs)
              (do (reset! calls 9) ((first xs)))
              (a [] :skip) (unreduced (a [] :a)) (unreduced (a [] :extra))
              (b [] :skip) (unreduced (b [] :b)) (deref calls)])"#,
        &["make-lazy-step", "taking", "dropping"],
        "[:retry false 2 true 9 [] [:a] [] [] [:b] 9]",
    )
    .await;
});

stdlib_test!(transducers_are_reusable_and_finish_once, async {
    check_expression(
        "clojure",
        r#"(let* ((emitted (atom 0)) (finished (atom 0))
                  (xs (repeatedly (lambda () (reset! emitted (inc (deref emitted))))))
                  (xf (comp (drop 1) (filter (lambda (x) (= (% x 2) 0))) (take 2) (map inc)))
                  (out (sequence xf xs))
                  (rf (completing + (lambda (v) (reset! finished (inc (deref finished))) (* 2 v)))))
             [(deref emitted) (first out) (first out) (deref emitted) (doall out) (deref emitted)
              (into [] xf [1 2 3 4 5 6]) (transduce xf rf [1 2 3 4 5 6]) (deref finished)
              (transduce xf rf 3 []) (deref finished) (into [] (comp (take 2) (take 2)) xs)
              (reduce (lambda (acc x) (if (= x 3) (reduced acc) (+ x acc))) 0 (iterate inc 0))
              (reduce (lambda (acc x) (reduced false)) true [1 2])
              (unreduced (ensure-reduced (reduced nil)))
              (reduce + []) (reduce + [5]) (reduce + [1 2 3])])"#,
        &[
            "sequence",
            "into",
            "mapping",
            "filtering",
            "taking",
            "dropping",
            "transduce",
            "seq-reduce",
            "completing",
        ],
        "[0 3 3 2 [3 5] 4 [3 5] 16 1 6 2 [1 2] 3 false nil 0 5 6]",
    )
    .await;
});

stdlib_test!(
    sequence_drains_buffer_and_completes_before_reading_again,
    async {
        check_expression(
            "clojure",
            r#"(let* ((seen (atom []))
                 (xf (lambda (rf)
                       (completing (lambda (acc x)
                                     (reset! seen (conj (deref seen) x))
                                     (if (= x 2) (reduced [nil false]) []))
                                   (lambda (out) (conj out :end)))))
                 (xs (sequence xf [1 2 3])))
            [(deref seen) (first xs) (deref seen) (doall xs) (deref seen) (doall xs)
             (reduce (lambda (acc x) (reduced x)) 0
                     (lazy-seq (cons false (lazy-seq (throw :read-ahead)))))
             (reduce (lambda (acc x) (if (= x 2) (reduced nil) (throw x))) 0 '(2 3))])"#,
            &["sequence", "lazy-pull", "seq-reduce"],
            "[[] nil [1 2] [nil false :end] [1 2] [nil false :end] false nil]",
        )
        .await;
    }
);

stdlib_test!(clojure_preserves_eager_collection_shapes, async {
    check_expression(
        "clojure",
        r#"(let ((f (lambda (x) (> x 1))))
             [(map inc nil) (map inc '(1 2)) (map inc [1 2])
              (filter f nil) (filter f '(1 2)) (filter f [1 2])
              (take 1 '(1 2)) (take 2 [1 2 3]) (take 1 nil)
              (drop 1 '(1 2)) (drop 1 [1 2]) (drop 1 nil)
              (cons 1 nil) (cons 1 2) (reduce + 3 nil)
              (try (take -1 []) (catch e :negative))
              (try (drop 0 :bad) (catch e :type))
              (let ((take (lambda (x) (+ 7 x)))) (take 2))])"#,
        &["take", "drop", "cons"],
        "[nil (2 3) [2 3] nil (2) [2] (1) [1 2] nil (2) [2] nil (1) (1 2) 3 :negative :type 9]",
    )
    .await;
});

stdlib_test!(protocol_and_multifn_tables_work_inside_jit, async {
    check_expression(
        "clojure",
        r#"(let* ((p (make-protocol '[[label 1]]))
                  (label (protocol-fn p 'label))
                  (seen (atom 0))
                  (m (make-multifn (lambda (x y) (reset! seen (inc (deref seen))) [x y]) :default (constantly {})))
                  (invoke (get m :invoke)))
             (extend-type :bool p (label [x] (if x :yes :no)))
             ((get m :install) [1 2] +)
             ((get m :install) :default -)
             [(satisfies? p false) (satisfies? p 0) (label false)
              (try (label nil) (catch e :absent))
              (try (extend-type :bool p (label [x y] x)) (catch e :arity))
              (label true) (invoke 1 2) (invoke 4 2) (deref seen)
              (do ((get m :remove) [1 2]) (invoke 1 2)) (deref seen)])"#,
        &["make-protocol", "protocol-fn", "make-multifn", "protocol-type", "satisfies?"],
        "[true false :no :absent :arity :yes 3 2 2 -1 3]",
    ).await;
});

stdlib_test!(
    clojure_macro_helpers_do_not_capture_caller_bindings,
    async {
        check_expression(
            "clojure",
            r#"(let ((seq-step (lambda (x) nil))
                (seq-map (lambda (f xs) :wrong))
                (seq-filter (lambda (f xs) :wrong))
                (seq-reduce (lambda (rf init xs) :wrong))
                (mapping (lambda (f) :wrong)))
             [(doall (lazy-seq [1 2])) (map inc [1 2]) (filter positive? [0 1])
              (reduce + 0 [1 2]) (into [] (map inc) [1 2])])"#,
            &[],
            "[[1 2] [2 3] [1] 3 [2 3]]",
        )
        .await;
    }
);

stdlib_test!(
    stateful_sequence_failures_cannot_turn_into_end_of_input,
    async {
        check_expression(
            "clojure",
            r#"(let* ((calls (atom 0))
                  (xf (comp (take 1) (map (lambda (x) (reset! calls (inc (deref calls))) (throw :failed)))))
                  (fail-step (sequence xf [2 3]))
                  (fail-end (sequence (lambda (rf) (completing rf (lambda (x) (throw :end)))) []))
                  (attempt (lambda (xs) (try (first xs) (catch err (error-value err))))))
             [(attempt fail-step) (attempt fail-step) (deref calls) (realized? fail-step)
              (attempt fail-end) (attempt fail-end) (realized? fail-end)])"#,
            &["lazy-pull", "sequence"],
            "[:failed :failed 1 false :end :end false]",
        )
        .await;
    }
);

stdlib_test!(underive_does_not_insert_missing_children, async {
    let (mut i, mut e) = setup();
    let result = eval_str(
        r#"(require "clojure")
           (derive :cat :animal)
           (defun unlink (x) (underive x :animal))
           [(unlink :absent) (unlink (lambda () 42))
            (count (*hierarchy*)) (isa? :cat :animal)]"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(result, parse("[nil nil 1 true]").unwrap().remove(0));
});

stdlib_test!(clojure_macros_keep_definition_scope_in_eval, async {
    let (mut i, mut e) = setup();
    eval_str(
        r#"(require "clojure")
           (defprotocol Label (label [x]))
           (defmulti dispatch identity)
           (defmethod dispatch :key [x] :ok)"#,
        &mut i,
        &mut e,
    )
    .await;
    for name in [
        "get", "list", "append", "cdr", "cons", "hash-map", "mapping", "seq-step",
    ] {
        let source = format!(
            "(let (({name} (constantly nil)))
                (eval '(do (extend-type :integer Label (label [x] :int))
                           [(map inc [1 2]) (filter positive? [-1 1])
                            (reduce + 0 [1 2]) (into [] (map inc) (lazy-seq [2]))
                            (isa? :a :a) (label 3) ((get-method dispatch :key) :key)])))"
        );
        assert_eq!(
            eval_str(&source, &mut i, &mut e).await,
            parse("[[2 3] [1] 3 [3] true :int :ok]").unwrap().remove(0),
            "{name}"
        );
    }
});

stdlib_test!(
    compiled_clojure_values_cross_calls_and_observe_updates,
    async {
        let (mut i, mut e) = setup();
        eval_str(
            r#"
        (require "clojure")
        (defmulti classify identity)
        (defmethod classify :parent [x] :matched)
        (defmethod classify :default [x] :other)
        (defun attach () (derive :child :parent))
        (defun detach () (underive :child :parent))
        (defun inspect () [(classify :child) (isa? :child :parent)
                           ((get-method classify :child) :child) (count (methods classify))])
        (defun source (n) (iterate inc n))
        (defun escape (n) (throw (partial + n)))
        (defvar xs (make-registry))
        (defun reset-source () (xs (source 40)) nil)
        (reset-source)
    "#,
            &mut i,
            &mut e,
        )
        .await;
        // Force collection while the only reference to the sequence is
        // the slot written by generated code. The initial binding is nil.
        unsafe extern "C" {
            fn GC_gcollect();
        }
        unsafe { GC_gcollect() };
        for name in [
            "reset-source",
            "attach",
            "detach",
            "inspect",
            "source",
            "escape",
            "partial",
            "iterate",
        ] {
            let mut env = e.borrow_mut();
            let Some(Value::UserFunc { jit_code, body, .. }) = env.values.get_mut(name) else {
                panic!("expected {name}");
            };
            assert!(jit_code.is_some(), "{name} must compile");
            body.clear();
        }
        let v = eval_str(
            r#"
        (defvar add (try (escape 40) (catch err (error-value err))))
        [(inspect) (do (attach) (inspect)) (do (detach) (inspect))
         (take 3 (xs)) (take 2 (source 5)) (add 2) ((partial + 39) 3)]
    "#,
            &mut i,
            &mut e,
        )
        .await;
        assert_eq!(
            v.to_string(),
            "[[:other false :other 2] [:matched true :matched 2] [:other false :other 2] [40 41 42] [5 6] 42 42]"
        );
    }
);

stdlib_test!(
    existing_and_reactivated_callbacks_use_current_bindings,
    async {
        let (mut i, mut e) = setup();
        let v = eval_str(
            r#"
        (defun helper (x) (+ x 1))
        (require "clojure")
        (defmulti action identity)
        (defmethod action :x [x] (helper 10))
        (defvar xs (lazy-seq (list (helper 10))))
        (defun helper (x) (+ x 2))
        (defun again (x) (+ x 1))
        (defvar ys (lazy-seq (list (again 10))))
        (defun again (x) (eval x))
        (defun again (x) (+ x 2))
        (defun a (x) (+ x 1))
        (defun b (x) (a x))
        (defun c (x) (b x))
        (defun a (x) (eval x))
        [(helper 10) (action :x) (first xs) (again 10) (first ys)
         (a 10) (b 10) (c 10) (let ((x 10)) (b x))]
    "#,
            &mut i,
            &mut e,
        )
        .await;
        assert_eq!(v.to_string(), "[12 12 12 12 12 10 10 10 10]");
        for name in ["helper", "again"] {
            assert!(matches!(
                e.borrow().get(name),
                Some(Value::UserFunc {
                    jit_code: Some(_),
                    ..
                })
            ));
        }
    }
);

stdlib_test!(
    partition_and_distinct_keep_shapes_and_numeric_equality,
    async {
        let cases = [
            ("(partition 2 [nil false 0 1 2])", "([nil false] [0 1] [2])"),
            ("(partition 1 '(4 1 2))", "((4) (1) (2))"),
            ("(partition 2 '(4 1 2 5))", "((4 1) (2 5))"),
            ("(partition 9223372036854775807 [7])", "([7])"),
            (
                "[(partition 2 nil) (partition 2 []) (partition 2 {}) (distinct nil) (distinct [])]",
                "[nil nil nil nil nil]",
            ),
            ("(distinct [3.0 1 1.0 3 -0.0 0 2 2.0])", "(3.0 1 -0.0 2)"),
            (
                "(distinct [9007199254740993 9007199254740992.0 9007199254740992 9007199254740993])",
                "(9007199254740993 9007199254740992.0)",
            ),
            (
                "(distinct '(nil false :a nil false :a [1] [1.0] (2.0) (2)))",
                "(nil false :a [1] (2.0))",
            ),
        ];
        for compiled in [false, true] {
            let (mut i, mut e) = setup();
            eval_str("nil", &mut i, &mut e).await;
            for name in ["partition", "distinct"] {
                let mut f = e.borrow().get(name).unwrap();
                let Value::UserFunc { jit_code, body, .. } = &mut f else {
                    panic!("missing {name}")
                };
                assert!(jit_code.is_some(), "{name} must compile");
                if compiled {
                    body.clear();
                } else {
                    *jit_code = None;
                }
                e.borrow_mut().set(name.into(), f);
            }
            assert_eq!(
                eval_str(
                    "(not (/= *distinct-ops* {[= member? + get assoc] true}))",
                    &mut i,
                    &mut e
                )
                .await,
                parse("true").unwrap().remove(0),
                "default operators must use the indexed path, JIT={compiled}"
            );
            for (src, want) in cases {
                let expected = parse(want).unwrap().remove(0);
                assert_eq!(
                    eval_str(src, &mut i, &mut e).await,
                    expected,
                    "{src}, JIT={compiled}"
                );
            }
        }
    }
);

#[test]
fn bundled_libraries_do_not_assign_bindings() {
    fn assigns(expr: &Value) -> bool {
        match expr {
            Value::List(items) | Value::Vector(items) => items.iter().any(assigns),
            Value::MapLiteral(entries) => entries.iter().any(|(k, v)| assigns(k) || assigns(v)),
            Value::Map(entries) => entries.iter().any(|(k, v)| assigns(k) || assigns(v)),
            Value::Set(items) => items.iter().any(assigns),
            Value::Symbol(name) => name == "setq",
            _ => false,
        }
    }

    // Walk quoted templates too, including the code emitted by for/doseq.
    for name in dlisp_stdlib::module_names() {
        let forms = parse(dlisp_stdlib::get_module(name).unwrap()).unwrap();
        assert!(!forms.iter().any(assigns), "assignment in {name}");
    }
}

stdlib_test!(local_cells_preserve_lexical_values_and_identity, async {
    check_core_expression(
        r#"(let* ((a (local-cell nil)) (b (local-cell nil))
                  (alias a) (calls (local-cell 0))
                  (fs (for [x [1 2]] (lambda () (+ x (calls))))))
             [(a) (contains? (hash-map a true) b) (get (hash-map a true) alias) (alias false) (a)
              (do (a (nth fs 0)) (calls 4) ((alias))) ((nth fs 1))
              (try (a 1 2) (catch e :arity)) ((a))])"#,
        &[],
        "[nil false true false false 5 6 :arity 5]",
    )
    .await;
});

stdlib_test!(escaped_local_cells_keep_live_evaluator_callbacks, async {
    for setup_slot in [
        "(defun make-slot () (local-cell nil)) (defvar slot (make-slot))",
        "(defun make-slot () ((nth [local-cell] 0) nil)) (defvar slot (make-slot))",
        "(defvar store (local-cell nil)) (defun save () (store (local-cell nil)) nil) (save) (defvar slot (store))",
    ] {
        let (mut i, mut e) = setup();
        eval_str(setup_slot, &mut i, &mut e).await;
        let v = eval_str(
            "(defun plus () (+ 5 3))
             (defun read-slot (s) ((s)))
             (slot plus)
             (defun + (x y) (- x y))
             [(plus) ((slot)) (read-slot slot) (do (slot 4) (slot))]",
            &mut i,
            &mut e,
        )
        .await;
        assert_eq!(v.to_string(), "[2 2 2 4]", "{setup_slot}");
    }
});

stdlib_test!(clojure_cells_keep_sibling_and_indirect_calls_live, async {
    let (mut i, mut e) = setup();
    let v = eval_str(
        r#"(require "clojure")
           (defvar pair (let ((c (local-cell nil))) [c (lambda () ((c)))]))
           (defvar slot (let ((x nil)) (local-cell x)))
           (defvar compiled-slot (make-registry))
           (defvar global-slot (make-registry))
           (defun store-global (f) (global-slot f) nil)
           (defun plus () (+ 5 3))
           (defun write (s f) (s f) nil)
           (defun show (s) ((s)))
           ((nth pair 0) plus)
           (write slot plus)
           (write compiled-slot plus)
           (store-global plus)
           (defun + (x y) (- x y))
           [(((nth pair 0))) ((nth pair 1)) ((slot)) (show slot) (show compiled-slot) (show global-slot)]"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(v.to_string(), "[2 2 2 2 2 2]");
});

stdlib_test!(clojure_registry_accepts_interpreted_dispatch, async {
    let (mut i, mut e) = setup();
    let v = eval_str(
        r#"(require "clojure")
           (defmulti ordinary identity)
           (defmethod ordinary 1 [x] :one)
           (defun lookup () ((get-method ordinary 1) 1))
           (defmulti special (lambda (v) (eval v)))
           (defmethod special 2 [x] :two)
           [(ordinary 1) (special 2) (lookup) (count (methods special))]"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(v.to_string(), "[:one :two :one 1]");
});

stdlib_test!(local_cell_cycles_release_evaluator_captures, async {
    let (mut i, mut e) = setup();
    eval_str("nil", &mut i, &mut e).await;
    let before = Rc::strong_count(&e);
    eval_str(
        "(let ((slot (local-cell nil))) (slot [(lambda () (slot))]) nil)",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(Rc::strong_count(&e), before);
});

stdlib_test!(
    compiled_local_cell_keeps_then_releases_evaluator_capture,
    async {
        let (mut i, mut e) = setup();
        eval_str(
            r#"(require "clojure") (defvar slot (make-registry))"#,
            &mut i,
            &mut e,
        )
        .await;
        assert!(matches!(e.borrow().get("slot"), Some(Value::Compiled(_))));
        let before = Rc::strong_count(&e);
        eval_str(
            "(let ((x 42)) (slot (lambda () (eval x))) nil)",
            &mut i,
            &mut e,
        )
        .await;
        unsafe extern "C" {
            fn GC_gcollect();
        }
        unsafe { GC_gcollect() };
        let v = eval_str("(list ((slot)) (slot nil) (slot))", &mut i, &mut e).await;
        assert_eq!(v.to_string(), "(42 nil nil)");
        assert_eq!(Rc::strong_count(&e), before);
    }
);

stdlib_test!(
    compiled_registry_rejects_incompatible_method_before_update,
    async {
        let (mut i, mut e) = setup();
        let v = eval_str(
            r#"(require "clojure")
               (defmulti ordinary identity)
               (defmethod ordinary 1 [x] :one)
               (defprotocol Label (label [x]))
               (extend-type :integer Label (label [x] :int))
               [(try (defmethod ordinary 2 [x] (eval x)) (catch e :rejected))
                (try (extend-type :integer Label (label [x] (eval x))) (catch e :rejected))
                (try (ordinary 1) (catch e :broken)) (try (label 1) (catch e :broken))]"#,
            &mut i,
            &mut e,
        )
        .await;
        assert_eq!(v.to_string(), "[:rejected :rejected :one :int]");
    }
);

stdlib_test!(dosync_separates_snapshots_from_proposed_values, async {
    check_core_expression(
        r#"(let ((a (ref 10)) (b (ref 3)))
             [(dosync ((x a write) (y b))
                (write (- x y))
                (write (+ (write) 1))
                [x (write) y])
              (dosync ((x a) (y b)) [x y])
              (try (dosync ((x a write)) (write 99) (throw :abort))
                   (catch e (error-value e)))
              (deref a)])"#,
        &["transact-refs!"],
        "[[10 8 3] [8 3] :abort 8]",
    )
    .await;
});

stdlib_test!(dosync_does_not_invoke_syntax_named_like_a_cell, async {
    check_core_expression(
        r#"(let ((a (ref 7)) (b (ref 8)))
             [(dosync ((x a do) (y b and)) [x y])
              (deref a) (deref b)])"#,
        &[],
        "[[7 8] 7 8]",
    )
    .await;
});

stdlib_test!(compiled_methods_deref_live_atoms_and_refs, async {
    let (mut i, mut e) = setup();
    eval_str(
        r#"(require "clojure")
           (defvar state (atom 10))
           (defvar stock (ref 4))
           (defmulti action identity)
           (defmethod action :read [x] (deref state))
           (defmethod action :inc [x]
             (reset! state (inc (deref state)))
             (deref state))
           (defmethod action :stock [x] (deref stock))
           (defmethod action :swap [x] (swap! state inc) (deref state))
           (defun run-action (k) (action k))"#,
        &mut i,
        &mut e,
    )
    .await;
    for key in [":read", ":inc", ":stock", ":swap"] {
        assert!(matches!(
            eval_str(&format!("(get-method action {key})"), &mut i, &mut e).await,
            Value::Compiled(_)
        ));
    }
    {
        let mut root = e.borrow_mut();
        let Some(Value::UserFunc { jit_code, body, .. }) = root.values.get_mut("run-action") else {
            panic!("missing caller");
        };
        assert!(jit_code.is_some());
        body.clear();
    }
    let result = eval_str(
        r#"[(run-action :read) (run-action :inc) (deref state)
            (reset! state 41) (run-action :inc) (action :read)
            (run-action :stock) (dosync ((x stock write)) (write (+ x 3))) (action :stock) (run-action :swap)]"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(result.to_string(), "[10 11 11 41 42 42 4 7 7 43]");
});

stdlib_test!(method_deref_never_publishes_temporary_callbacks, async {
    let (mut i, mut e) = setup();
    eval_str(
        r#"(require "clojure")
           (defvar op (atom reset!))
           (defvar late-writer nil)
           (defvar sink (atom nil))
           (defun fail-helper (x) (throw reset!))
           (defun write-helper (g out f) (g out f))
           (defmulti save (lambda (k f) k))
           (defmethod save :run [k f] :original)"#,
        &mut i,
        &mut e,
    )
    .await;
    for body in [
        "(deref sink) (late-writer sink f)",
        "((deref op) sink f)",
        "(let ((writer (deref op))) (writer sink f))",
        "(apply (deref op) [sink f])",
        "(deref op) (reset! sink (lambda () 42))",
    ] {
        let got = eval_str(
            &format!("(try (defmethod save :run [k f] {body}) (catch e :rejected))"),
            &mut i,
            &mut e,
        )
        .await;
        assert_eq!(got.to_string(), ":rejected", "{body}");
    }
    let got = eval_str(
        "(defun late-writer (a x) (reset! a x)) [(save :run 42) (deref sink)]",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(got.to_string(), "[:original nil]");
    let got = eval_str(
        r#"(defun plus () (+ 5 3))
           (defvar number (atom 1))
           (defvar nested (atom {:writer [reset!]}))
           (defmethod save :read [k f] (deref op))
           (defmethod save :operator [k f] (deref number) inc)
           (defmethod save :return [k f] (deref number) f)
           (defmethod save :throw [k f] (deref number) (throw f))
           (defmethod save :fail [k f] (fail-helper (deref number)))
           (defmethod save :swap [k f] (deref number) (swap! sink (constantly f)))
           (defmethod save :via [k f] (write-helper (deref op) sink f))
           (defmethod save :nested [k f] (deref nested))
           (defmethod save :write [k f] (deref number) (reset! sink f))
           (defmethod save :wrapped [k f] (reset! sink [f (deref number)]))
           (defun via (f) ((save :read nil) sink f))
           (defun store-result (f) (reset! sink (save :return f)))
           (defun store-error (f) (try (save :throw f) (catch e (reset! sink (error-value e)))))
           [(try (save :operator nil) (catch e :blocked))
            (try (store-result plus) (catch e :blocked))
            (string? (store-error plus))
            (reset! sink nil)
            (try (via plus) (catch e :blocked))
            (try (try (save :fail nil) (catch e ((error-value e) sink plus))) (catch e :blocked))
            (try (save :swap plus) (catch e :blocked))
            (try (save :via plus) (catch e :blocked))
            (try (save :nested nil) (catch e :blocked))
            (try (save :write plus) (catch e :blocked))
            (try (save :wrapped plus) (catch e :blocked))
            (deref sink) (save :write 42) (deref sink)]"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(
        got.to_string(),
        "[:blocked :blocked true nil :blocked :blocked :blocked :blocked :blocked :blocked :blocked nil 42 42]"
    );
});

stdlib_test!(method_deref_reloads_bindings_and_lexical_handles, async {
    let (mut i, mut e) = setup();
    let got = eval_str(
        r#"(require "clojure")
           (defvar state (atom 5))
           (defmulti read-it identity)
           (defun bump (v) (inc v))
           (defmethod read-it :bump [k] (bump (deref state)))
           (defmethod read-it :inc [k] (inc (deref state)))
           (defmethod read-it :global [k] (+ (deref state) 2))
           (let ((state (atom 13)))
             (defmethod read-it :one [k] (deref state))
             (reset! state 14))
           (let ((state (atom 23))) (defmethod read-it :two [k] (deref state)))
           (defvar first-read [(read-it :inc) (read-it :global) (read-it :one) (read-it :two)])
           (defun + (x y) (- x y))
           (defvar after-add [(read-it :inc) (read-it :bump)])
           (defun inc (x) 42)
           (defvar second-read [(read-it :inc) (read-it :bump) (read-it :global)])
           (defun deref (x) 71)
           [first-read after-add second-read (read-it :global) (read-it :one)]"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(got.to_string(), "[[6 7 14 23] [4 4] [42 42 3] 69 71]");
});

stdlib_test!(method_deref_keeps_iteration_values_and_live_atoms, async {
    let (mut i, mut e) = setup();
    let got = eval_str(
        r#"(require "clojure")
           (defvar state (atom 11))
           (defmulti action identity)
           (dotimes (i 3) (defmethod action i [k] [(deref state) i]))
           (dolist (x [4 5]) (defmethod action x [k] [(deref state) x]))
           (loop [n 6]
             (defmethod action n [k] [(deref state) n])
             (if (< n 7) (recur (+ n 1))))
           (reset! state 12)
           [(action 0) (action 1) (action 2) (action 4) (action 5) (action 6) (action 7)]"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(
        got.to_string(),
        "[[12 0] [12 1] [12 2] [12 4] [12 5] [12 6] [12 7]]"
    );
});

stdlib_test!(
    atom_arguments_keep_the_body_and_follow_live_bindings,
    async {
        let (mut i, mut e) = setup();
        eval_str(
            r#"(require "clojure")
           (defvar sink (atom nil))
           (defvar count-writes (atom 0))
           (defun plus () (+ 5 3))
           (defun helper (x) (+ x 3))
           (defun middle (x) (helper x))
           (defun through () (middle 5))
           (defun via (f)
             (reset! count-writes (inc (deref count-writes)))
             (reset! sink f))
           (defun box-it (f) (atom f))
           (defun wide (a b c d e f g h callback) (atom callback))
           (defun read-it (a) ((deref a)))"#,
            &mut i,
            &mut e,
        )
        .await;
        for name in ["via", "box-it", "wide", "read-it"] {
            let mut root = e.borrow_mut();
            let Some(Value::UserFunc { jit_code, body, .. }) = root.values.get_mut(name) else {
                panic!("missing {name}");
            };
            assert!(jit_code.is_some(), "{name}");
            body.clear();
        }
        let got = eval_str(
            r#"(defvar returned (via plus))
           (defvar boxed (box-it through))
           (defvar other (wide 0 1 2 3 4 5 6 7 (lambda () (+ 6 4))))
           (defvar before [(returned) ((deref sink)) (read-it boxed) (read-it other)])
           (defun + (x y) (- x y))
           (defvar changed [(plus) ((deref sink)) (read-it sink) (read-it boxed) (read-it other)])
           (defun plus () 99)
           (defun helper (x) 77)
           [before changed (plus) (read-it sink) (read-it boxed) (deref count-writes)]"#,
            &mut i,
            &mut e,
        )
        .await;
        assert_eq!(got.to_string(), "[[8 8 8 10] [2 2 2 2 2] 99 2 77 1]");
    }
);

stdlib_test!(atom_arguments_forwarding_and_keys, async {
    let (mut i, mut e) = setup();
    eval_str(
        r#"(require "clojure")
           (defvar sink (atom nil))
           (defvar second-sink (atom nil))
           (defvar third-sink (atom nil))
           (defun plus () (+ 5 3))
           (defun via (dest f) (reset! dest f))
           (defun forward (g) (via sink g))
           (defun global-writer () (via second-sink plus))
           (defun invoke-writer (writer f) (writer third-sink f))
           (defun read-it (a) ((deref a)))
           (defun lookup (a f) (get {f :ok} (deref a) :lost))
           (defvar saved-keys {plus :ok})"#,
        &mut i,
        &mut e,
    )
    .await;
    for name in ["via", "read-it", "lookup"] {
        let mut root = e.borrow_mut();
        let Some(Value::UserFunc { jit_code, body, .. }) = root.values.get_mut(name) else {
            panic!("missing {name}");
        };
        assert!(jit_code.is_some(), "{name}");
        body.clear();
    }
    let got = eval_str(
        r#"(forward plus)
           (global-writer)
           (invoke-writer via plus)
           (defvar copied (atom (deref sink)))
           (defvar updated (atom nil))
           (defvar check [(lookup sink plus)
                          (get saved-keys (deref sink) :lost)
                          (get saved-keys (reset! updated (deref sink)) :lost)
                          (get saved-keys (deref updated) :lost)])
           (defun + (x y) (- x y))
           [check (read-it sink) (read-it second-sink) (read-it third-sink)
                  (read-it copied) (read-it updated)]"#,
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(got.to_string(), "[[:ok :ok :ok :ok] 2 2 2 2 2]");
});
