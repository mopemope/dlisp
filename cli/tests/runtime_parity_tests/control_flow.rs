use super::run_case_in_modes;

fn parity(body: &str, expected: &str) {
    run_case_in_modes(
        body,
        expected,
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn recur_aborts_the_enclosing_expression_and_skips_all_later_writes() {
    parity(
        r#"
        (print (loop [x 0] (if (= x 0) (setq x (recur 1)) x)))
        (print (loop [x 0] (if (= x 0) (not (recur 2)) x)))
        (print (loop [x 0] (if (= x 0) (hash-map (recur 3) (print :never)) x)))
        (print (loop [x 0] (if (= x 0) (hash-map :k (recur 4)) x)))
        (print (loop [x 0] (if (= x 0) (let ((a x)) (recur 5) (print :never)) x)))
        (print (loop [x 0] (if (= x 0) (recur (recur 6)) x)))
        (print (loop [i 0 a 7 b 8] (if (= i 0) (recur 1 b a) [a b])))"#,
        "1\n2\n3\n4\n5\n6\n[8 7]\n",
    );
}

#[test]
fn recur_arity_is_checked_by_the_target_loop_after_evaluation() {
    parity(r#"
        (print (try (loop [x 1] (try (recur (print :a) (print :b)) (catch e :wrong))) (catch e (error-value e))))
        (print (loop [x 0] (try (recur (throw :argument) (print :never)) (catch e (error-value e)))))
        (print (loop [x 2] (if false (recur) x)))
        (print (loop [x 3] (try (loop [y 0] (try (recur) (catch e :wrong))) (catch e x))))
        (print (try (loop [x 0] (try (throw :v) (catch inner (recur)))) (catch e (error-value e))))"#,
        ":a\n:b\nrecur expects 1 argument(s), got 2\n:argument\n2\n3\nrecur expects 1 argument(s), got 0\n");
}

#[test]
fn loop_headers_are_checked_before_any_initializer() {
    parity(r#"
        (print (try (loop [x (print :never)]) (catch e (error-value e))))
        (print (try (loop [x (print :never) 2 3] x) (catch e (error-value e))))
        (print (try (loop [x] 1) (catch e (error-value e))))
        (print (try (loop 1 2) (catch e (error-value e))))
        (print (try (dotimes (n (print :never) 3) 1) (catch e (error-value e))))
        (print (try (dolist (1 (print :never)) 2) (catch e (error-value e))))
        (print (try (dolist) (catch e (error-value e))))"#,
        concat!("loop requires bindings and a body: (loop [name init ...] body...)\n",
        "loop binding name must be a symbol\nloop bindings must contain an even number of name/init forms\n",
        "loop bindings must be a list or vector of name/init pairs\ndotimes binding must be (var count)\n",
        "dolist variable must be a symbol\ndolist requires at least a binding form (var list-expr)\n"));
}

#[test]
fn only_reached_cond_clauses_and_control_forms_raise_errors() {
    parity(r#"
        (print (cond (true :ok) 42))
        (print (try (cond ((progn (print :tested) false) 1) () (true :never)) (catch e (error-value e))))
        (print (try (cond (false 1) 2) (catch e (error-value e))))
        (print (try (if (print :never)) (catch e (error-value e))))
        (print (try (when) (catch e (error-value e))))
        (print (try (unless) (catch e (error-value e))))
        (print (try (while) (catch e (error-value e))))
        (print (try (try (print :never) (catch)) (catch e (error-value e))))
        (print (try (try (print :never) (catch 42 :never)) (catch e (error-value e))))
        (print (try (quote 1 2) (catch e (error-value e))))"#,
        concat!(":ok\n:tested\ncond clause must be a non-empty list\ncond clause must be a list\n",
        "if requires at least condition and then-branch\nwhen requires at least a condition\n",
        "unless requires at least a condition\nwhile requires at least 1 argument (condition)\n",
        "catch requires a variable name\ncatch variable must be a symbol\nquote requires exactly 1 argument\n"));
}

#[test]
fn malformed_bindings_preserve_prior_effects_and_restore_scopes() {
    parity(r#"
        (let ((x 7))
          (print (try (let* ((x 42) (y (print x)) (z)) :never) (catch e [x (error-value e)])))
          (print (try (setq x (print :never) x) (catch e (error-value e))))
          (print (try (setq x 8 42 (print :never)) (catch e x))))
        (print (try (let (1) :never) (catch e (error-value e))))
        (print (try (let (((x &rest) (list 1)) (y (print :never))) x) (catch e (error-value e))))
        (print (try (let (((x &rest y z) (list 1))) x) (catch e (error-value e))))
        (print (try (let (((x &rest) nil)) x) (catch e (error-value e))))
        (print (try (let ((:bad (print :init))) :never) (catch e (error-value e))))"#,
        concat!("42\n[7 let* binding must be a list of two elements: (pattern value)]\n",
        "setq requires pairs of (symbol value) arguments\n8\nlet binding must be a list\n",
        "&rest must be followed by a variable\n&rest must be the last element in destructuring pattern\n",
        "destructuring bind expects a list value\n:init\ninvalid destructuring pattern\n"));
}

#[test]
fn empty_lambda_returns_lisp_nil_and_bad_parameters_are_catchable() {
    parity(r#"
        (print (nil? ((lambda ()))))
        (print (type-of ((lambda (x)) (print :evaluated))))
        (print (try (lambda) (catch e (error-value e))))
        (print (try (lambda (1) :never) (catch e (error-value e))))
        (print (try (lambda (x &rest r y) :never) (catch e (error-value e))))"#,
        "true\n:evaluated\nnil\nlambda requires argument list\nlambda arg must be a symbol\n&rest parameter must be last in the parameter list\n");
}

#[test]
fn malformed_forms_in_lambdas_do_not_capture_unreachable_names() {
    parity(
        r#"
        (print ((lambda () (try (try 1 (catch)) (catch e (error-value e))))))
        (print ((lambda () (try (let ((a)) a) (catch e :let)))))
        (print ((lambda () (try (loop [x dangling]) (catch e :loop)))))
        (print ((lambda () (try (cond 42 (true missing)) (catch e :cond)))))
        (print ((lambda () (try (dotimes missing missing) (catch e :count)))))
        (print ((lambda () (try (dolist 1 missing) (catch e :list)))))"#,
        "catch requires a variable name\n:let\n:loop\n:cond\n:count\n:list\n",
    );
}

#[test]
fn invalid_syntax_skips_name_resolution_but_preserves_earlier_dependencies() {
    parity(
        r#"
        (let ((x 1))
          (print ((lambda () (try (setq x 2 3 missing) (catch e x)))))
          (print x))
        (print (try (setq missing) (catch e :setq)))
        (print (try (if missing) (catch e :if)))
        (print (try (lambda (1) missing) (catch e :lambda)))
        (print (try (try missing (catch 1 missing)) (catch e :catch)))
        (print (try (let (((a &rest) (list 1))) missing) (catch e :pattern)))
        (print (try (let 42 missing) (catch e :bindings)))
        (print (try (throw missing missing) (catch e :throw)))"#,
        "2\n2\n:setq\n:if\n:lambda\n:catch\n:pattern\n:bindings\n:throw\n",
    );
}
