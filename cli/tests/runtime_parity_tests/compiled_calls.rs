use super::*;

fn parity(body: &str, expected: &str) {
    run_case_in_modes(
        body,
        expected,
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn nested_throws_skip_writes_and_later_operands() {
    parity(
        r#"
        (let ((x (atom 0)))
          (print (try (do (reset! x 1) (reset! x (throw :assign)) (reset! x 3)) (catch e (error-value e))))
          (print (deref x)))
        (print (try (loop [i 1 j 2] (recur (throw :loop) (print :never))) (catch e (error-value e))))
        (print (try (not (throw :negate)) (catch e (error-value e))))
        (print (try (hash-map (throw :key) (print :never)) (catch e (error-value e))))
        (print (try (hash-map :k (throw :value) :later (print :never)) (catch e (error-value e))))
        (print (try (throw (print :never) (print :never)) (catch e (error-value e))))"#,
        ":assign\n1\n:loop\n:negate\n:key\n:value\nthrow requires exactly 1 argument\n",
    );
}

#[test]
fn map_calls_accept_multiple_pairs_and_report_arity_at_runtime() {
    parity(
        r#"
        (let ((m {:x 0}))
          (let ((n (assoc m :x 1 :y 2 :x 3)))
            (print [(get m :x) (get n :x) (get n :y)])))
        (print (= (assoc nil :x 1 :y 2) (apply assoc [nil :x 1 :y 2])))
        (print (try (assoc nil :x (print :evaluated) :y) (catch e (error-value e))))
        (print (try (assoc 1 :x 2 :y (throw :first)) (catch e (error-value e))))
        (print (try (hash-map :a) (catch e (error-value e))))
        (print (try (get {}) (catch e (error-value e))))
        (print (try (keys) (catch e (error-value e))))"#,
        concat!("[0 3 2]\ntrue\n:evaluated\nassoc requires a map and even number of key/value pairs\n",
            ":first\nhash-map requires an even number of arguments\nget requires 2 or 3 arguments\nkeys requires 1 argument\n"),
    );
}

#[test]
fn direct_calls_validate_values_and_use_the_same_type_names_as_apply() {
    parity(
        r#"
        (print (try (first 1) (catch e (error-value e))))
        (print (try (rest []) (catch e (error-value e))))
        (print (try (error-value :bad) (catch e (error-value e))))
        (print (try (deref nil) (catch e (error-value e))))
        (print (try (reset! true 1) (catch e (error-value e))))
        (print (try (recv true) (catch e (error-value e))))
        (print [(car nil) (cdr (list)) (first (list 5))])
        (print (type-of true))
        (print (type-of (list 1)))
        (print (type-of (lambda (x) x)))
        (print (= (type-of true) (apply type-of [true])))"#,
        concat!("car requires a list argument\ncdr requires a list argument\n",
            "error-value requires an Error type\nderef requires an atom as argument 1, got nil\n",
            "reset! requires an atom as argument 1, got boolean\nrecv requires a channel as argument 1, got boolean\n",
            "[nil nil 5]\nbool\nlist\nfunction\ntrue\n"),
    );
}

#[test]
fn empty_directory_is_a_list_for_destructuring() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().to_str().unwrap();
    parity(
        &format!(
            r#"(let ((files (list-dir {path:?})))
          (print (type-of files))
          (print (try (let (((x) files)) x) (catch e :failed))))"#
        ),
        "list\nnil\n",
    );
}

#[test]
fn empty_binding_bodies_still_evaluate_initializers() {
    parity(
        r#"(print (let ((x (print 1)))))
        (print (let* ((x 2) (y (print x)))))
        (print (try (let) (catch e (error-value e))))
        (print (try (let* 42 (print :never)) (catch e (error-value e))))"#,
        "1\nnil\n2\nnil\nlet requires at least a list of bindings\nlet* bindings must be a list\n",
    );
}

#[test]
fn binding_checks_precede_later_initializers_and_preserve_scope() {
    parity(
        r#"
        (print (try (let (((x) 4) (y (print :never))) x) (catch e (error-value e))))
        (print (try (let* (((x (y)) (list 1 2)) (z (print :never))) y) (catch e :nested)))
        (print (try (let (((x) nil)) x) (catch e :nil)))
        (print (try (let (((x) [1])) x) (catch e :vector)))
        (let ((x 10))
          (print (let (((x &rest xs) (list 1 2 3)) (y x)) [x xs y]))
          (print (let* (((x) (list 2)) (y x)) [x y])))
        (print (let (((x y) (list 1))) [x y]))
        (print (let (((&rest xs) (list))) (nil? xs)))"#,
        "destructuring bind expects a list value\n:nested\n:nil\n:vector\n[1 (2 3) 10]\n[2 2]\n[1 nil]\ntrue\n",
    );
}

#[test]
fn ordinary_calls_evaluate_arguments_but_special_forms_check_arity_first() {
    parity(
        r#"
        (print (try (count (print :once) 2) (catch e (error-value e))))
        (print (try (nth (throw :before)) (catch e (error-value e))))
        (print (try (string-length 1 2) (catch e (error-value e))))
        (print (try (sleep) (catch e (error-value e))))
        (print (try (apply char-at []) (catch e (error-value e))))
        (print (try (not) (catch e (error-value e))))
        (print (try (-) (catch e (error-value e))))
        (print (try (/ 1) (catch e (error-value e))))
        (print (try (map (print :never)) (catch e (error-value e))))
        (print (try (reduce (print :never)) (catch e (error-value e))))
        (print (try (update (print :never)) (catch e (error-value e))))"#,
        concat!(":once\ncount requires exactly 1 argument\n:before\nstring-length requires exactly 1 argument\n",
            "sleep requires exactly one argument (milliseconds)\nchar-at requires exactly 2 arguments (string index)\n",
            "not requires exactly 1 argument\nExpected at least one argument\n/ requires at least 2 arguments\n",
            "map requires exactly 2 arguments: (map func list)\nreduce requires exactly 3 arguments: (reduce func init list)\n",
            "update requires at least 3 arguments: (update map key func arg1 ...)\n"),
    );
}
