//! Parity golden tests: every bundled example must produce equivalent output
//! under the interpreter/JIT path and the AOT-compiled path.
//!
//! Examples excluded here are covered elsewhere:
//! - `error.lisp` / `syntax_error.lisp`: expected-failure fixtures
//!   (`test_compile_error`, parse error tests).
//!
//! `spawn.lisp` is compared order-insensitively: spawned tasks map to OS
//! threads in compiled code, so concurrent stdout writes may interleave
//! between the text and its newline. Line content itself must still match.

use assert_cmd::cargo_bin_cmd;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const GOLDEN_EXAMPLES: &[&str] = &[
    "closure_indirect_test.lisp",
    "clojure.lisp",
    "agent_tools.lisp",
    "agent_report.lisp",
    "collection_pipeline.lisp",
    "convert_records.lisp",
    "concurrency.lisp",
    "error_handling.lisp",
    "factorial.lisp",
    "fib.lisp",
    "hello.lisp",
    "higher_order_aot_test.lisp",
    "json_lines.lisp",
    "stream_json_lines.lisp",
    "stream_delimited.lisp",
    "keyword_aot_test.lisp",
    "loop_recur.lisp",
    "macros.lisp",
    "main_entry.lisp",
    "map_aot_test.lisp",
    "match.lisp",
    "mutual_recursion.lisp",
    "no_main.lisp",
    "order_totals.lisp",
    "path_parity.lisp",
    "stdlib_range.lisp",
    "stdlib_collections.lisp",
    "vector.lisp",
];

const CONCURRENT_EXAMPLES: &[&str] = &["spawn.lisp"];

fn example_dir() -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop(); // root
    path.push("example-lisp");
    path
}

struct RunResult {
    stdout: String,
    code: i32,
}

fn run_interpreted(path: &Path) -> RunResult {
    let out = cargo_bin_cmd!("dlisp")
        .arg(path)
        .output()
        .expect("failed to run dlisp interpreter");
    RunResult {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

fn run_compiled(source: &Path, dir: &TempDir, name: &str) -> RunResult {
    // Copy the source into a temp dir so compile artifacts (*.o) never
    // litter example-lisp/, and parallel tests cannot collide.
    let local_source = dir.path().join(name);
    fs::copy(source, &local_source).expect("failed to copy example");

    let binary = dir.path().join("prog");
    let compile = cargo_bin_cmd!("dlisp")
        .arg("compile")
        .arg(&local_source)
        .arg("-o")
        .arg(&binary)
        .output()
        .expect("failed to run dlisp compile");
    assert!(
        compile.status.success(),
        "AOT compile failed for {}: {}",
        name,
        String::from_utf8_lossy(&compile.stderr)
    );

    let out = Command::new(&binary)
        .current_dir(dir.path())
        .output()
        .expect("failed to run compiled program");
    RunResult {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

fn sorted_lines(stdout: &str) -> Vec<String> {
    let mut lines: Vec<_> = stdout
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    lines.sort_unstable();
    lines
}

#[test]
fn concurrent_output_comparison_preserves_duplicate_counts() {
    assert_ne!(sorted_lines("item\nitem\n"), sorted_lines("item\n"));
    assert_eq!(sorted_lines("b\na\na\n"), sorted_lines("a\nb\na\n"));
}

fn assert_parity(name: &str, interpreted: &RunResult, compiled: &RunResult) {
    if CONCURRENT_EXAMPLES.contains(&name) {
        assert_eq!(
            sorted_lines(&interpreted.stdout),
            sorted_lines(&compiled.stdout),
            "output lines diverge between interpreter and AOT for {name}"
        );
    } else {
        assert_eq!(
            interpreted.stdout, compiled.stdout,
            "stdout diverges between interpreter and AOT for {name}"
        );
    }
    assert_eq!(
        interpreted.code, compiled.code,
        "exit status diverges between interpreter and AOT for {name}"
    );
}

#[test]
fn core_comprehensions_and_computed_calls_keep_lexical_scope() {
    let dir = tempfile::tempdir().unwrap();
    let name = "comprehensions.lisp";
    let source = dir.path().join(name);
    fs::write(
        &source,
        r#"(require "core")
           (defun make ()
             (let ((saved (local-cell nil)))
               (((lambda () (lambda () (saved (lambda () 42))))))
               (saved)))
           (defun main ()
             (print ((make)))
             (let ((slot (local-cell false)))
               (print [(slot) (slot nil) (do (slot (lambda () 7)) ((slot)))
                       (try (slot 1 2) (catch e :arity))]))
             (print (loop [x 0]
                      (for [i [1 2] :while (< i 2)] (when (< x 2) (recur (+ x i))))
                      (doseq [i [2 3]] (when (< x 4) (recur (+ x i))))
                      x))
             (let ((fs (for [i [1 2 3]] (lambda () i))))
               (print (map (lambda (f) (f)) fs)))
             (print (try ((throw :head) (print :skipped)) (catch e (error-value e)))))"#,
    )
    .unwrap();
    let interpreted = run_interpreted(&source);
    let compiled = run_compiled(&source, &tempfile::tempdir().unwrap(), name);
    assert_parity(name, &interpreted, &compiled);
    assert_eq!(compiled.code, 0);
    assert_eq!(
        compiled.stdout,
        "42\n[false nil 7 :arity]\n4\n[1 2 3]\n:head\n"
    );
}

#[test]
fn closure_arguments_match_cli_and_aot_output() {
    let source_dir = tempfile::tempdir().expect("failed to create source directory");
    let name = "closure_argument.lisp";
    let source = source_dir.path().join(name);
    fs::write(
        &source,
        r#"(defun pass-through (x) x)
           (defun pass-branch (x) (let ((v (local-cell nil))) (if true (v x) nil) (v)))
           (defun make-probe () (print "once") (pass-branch (lambda () 7)))
           (defun call-it (f x) (f x))
           (defun make-indirect () (call-it pass-through (lambda () 13)))
           (defun make-local ()
             (let ((pass (lambda (x) x))) (pass (lambda () 17))))
           (defun pass-control (x)
             (loop [a nil b nil n 0]
               (when (< n 2) (recur x a (+ n 1)))
               (cond (b))))
           (defun raise-control (x) (throw x))
           (defun make-control ()
             (try (raise-control (pass-control (lambda () 19))) (catch err err)))
           (let ((f (make-probe))) (print (f)))
           (let ((f (make-indirect))) (print (f)))
           (let ((f (make-local))) (print (f)))
           (let ((f (error-value (make-control)))) (print (f)))
           (let ((ch (chan)))
             (spawn (lambda ()
               (send ch (try (let ((f (make-indirect))) (f))
                             (catch e (error-value e))))))
             (print (recv ch)))
           (print (try (throw (pass-through 23)) (catch e (error-value e))))"#,
    )
    .unwrap();
    let interpreted = run_interpreted(&source);
    let tempdir = tempfile::tempdir().expect("failed to create AOT directory");
    let compiled = run_compiled(&source, &tempdir, name);
    assert_parity(name, &interpreted, &compiled);
    assert_eq!(compiled.stdout, "once\n7\n13\n17\n19\n13\n23\n");
    assert_eq!(compiled.code, 0);
}

#[test]
fn cli_returns_closure_from_updated_capture() {
    let dir = tempfile::tempdir().expect("failed to create source directory");
    let source = dir.path().join("updated_capture.lisp");
    fs::write(
        &source,
        r#"(defun make ()
             (print "once")
             (let* ((x (local-cell nil)) (read-x (lambda () (x))))
               (x (lambda () 7))
               (read-x)))
           (let ((f (make))) (print (f)))"#,
    )
    .unwrap();
    cargo_bin_cmd!("dlisp")
        .arg(&source)
        .assert()
        .success()
        .stdout("once\n7\n");
}

#[test]
fn map_uses_callback_before_evaluating_input() {
    let dir = tempfile::tempdir().expect("failed to create source directory");
    let name = "map_callback_order.lisp";
    let source = dir.path().join(name);
    fs::write(
        &source,
        r#"(defun make ()
             (let ((f (local-cell (lambda (x) (lambda () 7)))))
               (map (f) (progn (print "once") (f (lambda (x) x)) [1]))))
           (let ((g (nth (make) 0))) (print (g)))"#,
    )
    .unwrap();
    let aot_dir = tempfile::tempdir().expect("failed to create AOT directory");
    let compiled = run_compiled(&source, &aot_dir, name);
    assert_eq!(compiled.stdout, "once\n7\n");
    assert_eq!(compiled.code, 0);
    cargo_bin_cmd!("dlisp")
        .arg(&source)
        .assert()
        .success()
        .stdout("once\n7\n");
}

#[test]
fn merge_with_uses_call_arguments_once() {
    let dir = tempfile::tempdir().expect("failed to create source directory");
    let name = "merge_with_argument_order.lisp";
    let source = dir.path().join(name);
    fs::write(
        &source,
        r#"(require "core")
           (defun make ()
             (let ((f (local-cell 0)) (tmp (local-cell (lambda () 7))) (src (local-cell (lambda () 7))))
               (merge-with (progn (print "callback") (f (tmp)) (src 0) (lambda (a b) a))
                           (progn (print "input") (tmp (src)) {:k 1})
                           {:k 2})
               (f)))
           (let ((g (make))) (print (g)))"#,
    )
    .unwrap();
    let aot_dir = tempfile::tempdir().expect("failed to create AOT directory");
    let compiled = run_compiled(&source, &aot_dir, name);
    assert_eq!(compiled.stdout, "callback\ninput\n7\n");
    assert_eq!(compiled.code, 0);
    cargo_bin_cmd!("dlisp")
        .arg(&source)
        .assert()
        .success()
        .stdout("callback\ninput\n7\n");
}

#[test]
fn examples_match_interpreter_and_aot_output() {
    let dir = example_dir();
    assert!(
        dir.is_dir(),
        "example-lisp directory not found at {}",
        dir.display()
    );

    for name in GOLDEN_EXAMPLES
        .iter()
        .copied()
        .chain(CONCURRENT_EXAMPLES.iter().copied())
    {
        let source = dir.join(name);
        assert!(source.exists(), "missing example: {}", name);

        let interpreted = run_interpreted(&source);
        let tempdir = tempfile::tempdir().expect("failed to create tempdir");
        let compiled = run_compiled(&source, &tempdir, name);
        assert_parity(name, &interpreted, &compiled);
        if name == "agent_report.lisp" {
            assert_eq!(compiled.code, 0);
            assert_eq!(
                compiled.stdout,
                "a, b, c\n4\n2\n0\nmissing score at row 3\n"
            );
        }
        if name == "agent_tools.lisp" {
            assert_eq!(compiled.code, 0);
            assert_eq!(compiled.stdout, "(:b :a :c)\n7\n8\n:missing\n");
        }
        if name == "collection_pipeline.lisp" {
            assert_eq!(compiled.code, 0);
            assert_eq!(compiled.stdout, "[0 2]\n[3 nil 0]\n3\n");
        }
        if name == "order_totals.lisp" {
            assert_eq!(compiled.code, 0);
            assert_eq!(compiled.stdout, "A 190\nC 50\n[2 240]\n");
        }
        if name == "clojure.lisp" {
            assert_eq!(compiled.code, 0);
            assert_eq!(
                compiled.stdout,
                "[[2 3 4] 21]\n[1 2 3 4]\nnumber 42\nOK\nunknown\n"
            );
        }
        if name == "json_lines.lisp" {
            assert_eq!(compiled.code, 0);
            assert_eq!(
                compiled.stdout,
                "[\"report\",\"csv\",\"run=42\"]\n[\"notes\",null,\"todo\"]\n"
            );
        }
        if name == "convert_records.lisp" {
            assert_eq!(compiled.code, 0);
            assert_eq!(
                compiled.stdout,
                "dlisp convert_records.lisp from to input output [header]\n"
            );
        }
        if name == "stream_delimited.lisp" {
            assert_eq!(compiled.code, 0);
            assert_eq!(
                compiled.stdout,
                "dlisp stream_delimited.lisp csv|tsv input output\n"
            );
        }
        if name == "stream_json_lines.lisp" {
            assert_eq!(compiled.code, 0);
            assert_eq!(
                compiled.stdout,
                "dlisp stream_json_lines.lisp input.jsonl scores.jsonl\n"
            );
        }
        if name == "stdlib_collections.lisp" {
            assert!(compiled
                .stdout
                .contains("(:dlisp-missing 1)\n:dlisp-missing\n"));
        }
        if name == "match.lisp" {
            assert!(compiled
                .stdout
                .lines()
                .any(|line| line == "[42 1 1 1 :present :present 2 nil 2 nil 1 0]"));
            assert!(compiled
                .stdout
                .lines()
                .any(|line| line == "[[:ok 1] [7 1] [:ok :ok :ok 0] [3 12] :key-error]"));
            assert!(compiled.stdout.lines().any(|line| line == "[1 42 42]"));
            assert!(compiled.stdout.lines().any(|line| line == "[42 43]"));
            assert!(compiled.stdout.lines().any(|line| line == ":wide-ok"));
            assert_eq!(compiled.code, 0);
        }
        if name == "path_parity.lisp" {
            assert_eq!(interpreted.stdout, "11\n:neg\n");
            assert_eq!(interpreted.code, 0);
        }
    }
}

#[test]
fn group_by_many_keys_preserves_singletons_duplicates_and_shared_maps() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("groups.lisp");
    fs::write(
        &source,
        r#"(require "core")
           (defun main ()
             (let* ((xs (range 1024))
                    (many (group-by (lambda (x) (% x 1023)) xs))
                    (pairs (group-by (lambda (x) (% x 512)) xs))
                    (changed (map-vals reverse pairs)))
               (print [(count many) (get many 0) (get many 1022)
                       (count pairs) (get pairs 511) (get changed 511)])))"#,
    )
    .unwrap();
    let expected = "[1023 (0 1023) (1022) 512 (511 1023) (1023 511)]\n";
    cargo_bin_cmd!("dlisp")
        .arg("--explain-jit")
        .arg(&source)
        .assert()
        .success()
        .stdout(expected)
        .stderr(predicates::str::contains("JIT main: compiled\n"))
        .stderr(predicates::str::contains("JIT group-by: compiled\n"));
    let compiled = run_compiled(&source, &dir, "many-keys.lisp");
    assert_eq!(compiled.code, 0);
    assert_eq!(compiled.stdout, expected);
}

#[test]
fn collection_pipeline_skips_missing_and_null_scores_but_keeps_zero() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("rows.json");
    fs::write(&input, r#"[{"score":null},{"score":5},{"score":0},{}]"#).unwrap();
    let source = example_dir().join("collection_pipeline.lisp");
    cargo_bin_cmd!("dlisp")
        .arg("--explain-jit")
        .arg(source)
        .arg(input)
        .assert()
        .success()
        .stdout("[1 2]\n[nil 5 0]\n5\n")
        .stderr(predicates::str::contains("JIT main: compiled\n"));
}

#[test]
fn clojure_dispatch_and_lazy_completion_match_aot() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("dispatch.lisp");
    fs::write(
        &source,
        r#"
        (defun counter (start)
          (let ((cell (atom start)))
            [(lambda (delta) (reset! cell (+ (deref cell) delta)))
             (lambda () (deref cell))]))
        (let ((a (counter 1)) (b (counter 20)))
          (print [((nth a 0) 3) ((nth a 1)) ((nth b 1))]))
        (require "clojure")
        (print (try (do (partition 2 (lazy-seq [1 2 3])) :accepted) (catch e :unsupported)))
        (defprotocol Show (show [x] [x y]))
        (extend-protocol Show
          :integer (show [x] x) (show [x y] (+ x y))
          :string (show [x] x) (show [x y] (str x y)))
        (print [(show 4 6) (show "hi" "!") (satisfies? Show nil)
                (try (extend-type :integer Show (show [x] 0)) (catch err :bad))
                (show 5)])
        (defvar counter-state (atom 0))
        (defmulti counter-method identity)
        (defmethod counter-method :inc [k]
          (reset! counter-state (inc (deref counter-state)))
          (deref counter-state))
        (defmethod counter-method :read [k] (deref counter-state))
        (print [(counter-method :inc) (reset! counter-state 41)
                (counter-method :inc) (counter-method :read)])
        (defmulti describe identity :default :unknown)
        (defmethod describe :animal [x] :animal)
        (defmethod describe :cat [x] :cat)
        (defmethod describe :pet [x] :pet)
        (defmethod describe :unknown [x] :unknown)
        (derive :cat :animal)
        (derive :kitten :cat)
        (print [(describe :kitten) (describe :other) (isa? :kitten :animal)
                (try (derive :animal :kitten) (catch err :cycle))])
        (derive :kitten :pet)
        (print (try (describe :kitten) (catch err :ambiguous)))
        (prefer-method describe :cat :pet)
        (print (describe :kitten))
        (underive :kitten :cat)
        (defmulti pair vector)
        (defmethod pair [:animal :pet] [x y] [y x])
        (print [(pair :cat :kitten) (describe :kitten)])
        (remove-method describe :pet)
        (print [((get-method describe :kitten) nil) (count (methods describe))])
        (remove-method describe :unknown)
        (print (try (describe :kitten) (catch e :missing)))
        (let* ((seen (atom 0))
               (xf (comp (map inc) (take 2)))
               (xs (sequence xf (repeatedly (lambda () (reset! seen (inc (deref seen))))))))
          (print [(deref seen) (first xs) (first xs) (deref seen) (doall xs) (deref seen)]))
        (let ((xs (sequence (comp (take 1) (map (lambda (x) (throw :failed)))) [2 3])))
          (print [(try (first xs) (catch e (error-value e)))
                  (try (first xs) (catch e (error-value e))) (realized? xs)]))
        (let ((get nil) (hash-map nil) (isa-in? nil) (mapping nil) (seq-step nil))
          (extend-type :bool Show (show [x] :bool) (show [x y] y))
          (print [(show false) ((get-method describe :cat) :cat) (isa? :cat :animal)
                  (into [] (map inc) (lazy-seq [1 2]))]))
    "#,
    )
    .unwrap();
    let interpreted = run_interpreted(&source);
    let compiled = run_compiled(&source, &dir, "dispatch-copy.lisp");
    assert_parity("dispatch.lisp", &interpreted, &compiled);
    assert_eq!(compiled.code, 0);
    assert_eq!(
        compiled.stdout,
        concat!(
            "[4 4 20]\n:unsupported\n[10 hi! false :bad 5]\n",
            "[1 41 42 42]\n",
            "[:cat :unknown true :cycle]\n:ambiguous\n:cat\n",
            "[[:kitten :cat] :pet]\n[:unknown 3]\n:missing\n",
            "[0 2 2 1 [2 3] 2]\n[:failed :failed false]\n",
            "[:bool :cat true [2 3]]\n"
        )
    );
}

#[test]
fn partition_distinct_and_numeric_folds_match_in_jit_and_aot() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("collections.lisp");
    fs::write(
        &source,
        r#"(require "core")
        (defun main ()
          (let ((xs (distinct [3.0 1 1.0 3 -0.0 0 9007199254740993 9007199254740992.0
                               9007199254740992 9007199254740993])))
            (print xs)
            (print (map type-of xs)))
          (print (range 3))
          (print (partition 3 [nil false 0 2 5 7 1]))
          (print (partition 2 '(2 1 0)))
          (print (try (partition 2 "x") (catch e (error-value e))))
          (print [(+ 0 42) (+ -0.0 -0.0) (apply + '(0 35 7))
                  (try (+ 9223372036854775807 1) (catch e :overflow))
                  (try (+ 0 :key) (catch e :type))]))"#,
    )
    .unwrap();
    let expected = "(3 1 -0 9007199254740993 9007199254740992)\n\
                    (float integer float integer float)\n\
                    (0 1 2)\n\
                    ([nil false 0] [2 5 7] [1])\n\
                    ((2 1) (0))\n\
                    drop second argument must be a list or vector\n\
                    [42 0 42 :overflow :type]\n";
    cargo_bin_cmd!("dlisp")
        .arg("--explain-jit")
        .arg(&source)
        .assert()
        .success()
        .stdout(expected)
        .stderr(predicates::str::contains("JIT main: compiled\n"))
        .stderr(predicates::str::contains("JIT partition: compiled\n"))
        .stderr(predicates::str::contains("JIT distinct: compiled\n"));
    let compiled = run_compiled(&source, &dir, "compiled-collections.lisp");
    assert_eq!(compiled.code, 0);
    assert_eq!(compiled.stdout, expected);
}

#[test]
fn collection_helpers_survive_rebound_map_operations() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("map-ops.lisp");
    fs::write(
        &source,
        r#"(require "core")
        (defun get (m k) nil)
        (print (distinct [1 2 1]))
        (defun contains? (m k) true)
        (print (distinct [1 2 1]))
        (print (partition 2 [1 2 3]))
        (print (try (partition 2.0 [1]) (catch e :size)))
        (defun contains? (m k) false)
        (print (partition 2 [1 2 3]))"#,
    )
    .unwrap();
    let interpreted = run_interpreted(&source);
    let compiled = run_compiled(&source, &dir, "map-ops-copy.lisp");
    assert_parity("map-ops.lisp", &interpreted, &compiled);
    assert_eq!(compiled.code, 0);
    assert_eq!(
        compiled.stdout,
        "(1 2)\n(1 2)\n([1 2] [3])\n:size\n([1 2] [3])\n"
    );
}

#[test]
fn partition_and_distinct_respect_rebound_functions() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("rebound.lisp");
    fs::write(
        &source,
        r#"(defun hash-map (&rest xs) (throw :unexpected))
        (require "core")
        (print (distinct [1 2 1]))
        (defun + (a b) (- a b))
        (print (partition 2 [1 2 3]))
        (defun = (a b) true)
        (print (try (partition 2.0 [1 2 3]) (catch e :size)))
        (print (try (partition 2.0 []) (catch e :size)))
        (print (partition 2 [1 2 3]))
        (print (distinct [1 2 3]))
        (defun = (a b) (throw :compared))
        (print (try (distinct [1 2]) (catch e (error-value e))))
        (defun member? (x seen) false)
        (print (distinct [1 1 1]))"#,
    )
    .unwrap();
    let expected = "(1 2)\n([1 2] [3])\n:size\n:size\n([1 2] [3])\n(1)\n:compared\n(1 1 1)\n";
    cargo_bin_cmd!("dlisp")
        .arg(&source)
        .assert()
        .success()
        .stdout(expected);
    let compiled = run_compiled(&source, &dir, "rebound-compiled.lisp");
    assert_eq!(compiled.code, 0);
    assert_eq!(compiled.stdout, expected);
}

#[test]
fn distinct_uses_the_active_comparison_even_if_changed_before_require() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("early.lisp");
    fs::write(
        &source,
        r#"(defun = (a b) true)
        (require "core")
        (print (distinct [1 2 3]))"#,
    )
    .unwrap();
    cargo_bin_cmd!("dlisp")
        .arg(&source)
        .assert()
        .success()
        .stdout("(1)\n");
    let compiled = run_compiled(&source, &dir, "early-compiled.lisp");
    assert_eq!(compiled.code, 0);
    assert_eq!(compiled.stdout, "(1)\n");
}

#[test]
fn distinct_respects_function_definition_before_require() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("conditional.lisp");
    fs::write(
        &source,
        r#"(defun = (a b) true)
        (require "core")
        (print (distinct [1 2]))
        (defun = (a b) (+ a b))"#,
    )
    .unwrap();
    cargo_bin_cmd!("dlisp")
        .arg(&source)
        .assert()
        .success()
        .stdout("(1)\n");
    let compiled = run_compiled(&source, &dir, "conditional-compiled.lisp");
    assert_eq!(compiled.code, 0);
    assert_eq!(compiled.stdout, "(1)\n");
}

#[test]
fn vector_search_mapping_and_reduction_match_in_jit_and_aot() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("sequences.lisp");
    fs::write(
        &source,
        concat!(
            include_str!("../../core/tests/fixtures/sequence_paths.lisp"),
            "\n(print (probe))\n",
            "(defun + (x y) (- x y))\n",
            "(print (reduce + 0 [2 4]))\n"
        ),
    )
    .unwrap();
    let expected =
        "[nil nil [nil] [3] :hit 4 5 false 6 [4 5] (3 5) 0 6 4.5 8 :overflow :type]\n-6\n";
    cargo_bin_cmd!("dlisp")
        .arg("--explain-jit")
        .arg(&source)
        .assert()
        .success()
        .stdout(expected)
        .stderr(predicates::str::contains("JIT probe: compiled\n"));
    let compiled = run_compiled(&source, &dir, "compiled-sequences.lisp");
    assert_eq!(compiled.code, 0);
    assert_eq!(compiled.stdout, expected);
}

#[test]
fn atom_function_arguments_follow_redefined_builtins() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("atom-arguments.lisp");
    fs::write(
        &source,
        r#"(require "clojure")
           (defvar sink (atom nil))
           (defun plus () (+ 5 3))
           (defun save (f) (reset! sink f))
           (defun box-it (f) (atom f))
           (save plus)
           (defvar other (box-it plus))
           (print [(plus) ((deref sink)) ((deref other))])
           (defun + (x y) (- x y))
           (print [(plus) ((deref sink)) ((deref other))])"#,
    )
    .unwrap();
    let interpreted = run_interpreted(&source);
    let compiled = run_compiled(&source, &TempDir::new().unwrap(), "atom-arguments.lisp");
    assert_parity("atom-arguments", &interpreted, &compiled);
    assert_eq!(compiled.stdout, "[8 8 8]\n[2 2 2]\n");
    assert_eq!(compiled.code, 0);
}
