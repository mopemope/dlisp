//! Execute runtime regressions in child processes: a broken FFI must fail
//! an assertion here rather than aborting the test harness.
use assert_cmd::{cargo_bin_cmd, Command};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

fn run_case(body: &str, expected: &str) {
    run_case_status(body, expected, 0);
}

fn run_case_status(body: &str, expected: &str, status: i32) {
    run_case_in_modes(
        body,
        expected,
        status,
        &["interpreter", "jit", "aot", "aot-release"],
    );
}

fn program_command(body: &str, mode: &str, dir: &TempDir) -> Command {
    let source = dir.path().join("probe.lisp");
    let program = if mode == "interpreter" {
        body.to_string()
    } else {
        format!("(defun main () {body})")
    };
    fs::write(&source, program).unwrap();
    source_command(&source, mode, dir)
}

fn source_command(source: &Path, mode: &str, dir: &TempDir) -> Command {
    if mode.starts_with("aot") {
        let binary = dir.path().join("probe");
        let mut compile = cargo_bin_cmd!("dlisp");
        compile
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .arg("compile")
            .arg(source)
            .arg("-o")
            .arg(&binary);
        if mode == "aot-release" {
            compile.arg("--release");
        }
        compile
            .timeout(Duration::from_secs(60))
            .assert()
            .success()
            .stderr("");
        Command::new(binary)
    } else {
        let mut cmd = cargo_bin_cmd!("dlisp");
        if mode == "checked-jit" {
            cmd.arg("--explain-jit");
        }
        cmd.arg(source);
        cmd
    }
}

fn run_case_in_modes(body: &str, expected: &str, status: i32, modes: &[&str]) {
    for &mode in modes {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("data"), "hello").unwrap();
        fs::write(dir.path().join("nul"), b"a\0b").unwrap();
        fs::create_dir(dir.path().join("folder")).unwrap();
        fs::write(dir.path().join("folder/item"), "item").unwrap();
        let mut command = program_command(body, mode, &dir);
        let output = command
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(status),
            "{mode}: {output:?}\n{body}"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "{mode}: {body}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        if mode == "checked-jit" {
            assert_eq!(stderr, "JIT main: compiled\n", "{body}");
        } else if status == 0 {
            assert_eq!(stderr, "", "{mode}: {body}");
        } else {
            assert!(stderr.contains("Error"), "{mode}: {stderr}");
            assert!(!stderr.contains("panicked"), "{mode}: {stderr}");
        }
        if body.contains("(delete-file \"folder\")") {
            assert!(!dir.path().join("folder").exists(), "{mode}");
        }
    }
}

#[test]
fn recv_delivers_nil_on_an_open_channel() {
    run_case(
        "(let ((ch (chan)))
           (print (send ch nil))
           (print (recv ch))
           (send ch nil)
           (send ch 42)
           (close ch)
           (print [(recv ch) (recv ch) (recv ch)]))",
        "true\nnil\n[nil 42 nil]\n",
    );
}

#[test]
fn argument_throws_stop_arithmetic_and_sh_without_running_later_arguments() {
    run_case(
        r#"(try (% (throw "first") (progn (print "never") 1))
                (catch e (print (error-value e))))
           (try (mod 1 (throw "second")) (catch e (print (error-value e))))
           (try (+ 1 (throw "last")) (catch e (print (error-value e))))
           (try (sh (throw "command") (progn (print "never") "arg"))
                (catch e (print (error-value e))))"#,
        "first\nsecond\nlast\ncommand\n",
    );
}

#[test]
fn uncaught_runtime_errors_exit_one_without_panicking() {
    run_case_status("(print (/ 1 0))", "", 1);
    run_case_status("(print (read-file 1))", "", 1);
}

fn run_stdlib_case(body: &str, expected: &str) {
    for mode in ["jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("collections.lisp");
        fs::write(&source, format!("(require \"core\")\n{body}")).unwrap();
        source_command(&source, mode, &dir)
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(5))
            .assert()
            .success()
            .stdout(expected.to_owned())
            .stderr("");
    }
}

#[test]
fn stdlib_interleave_supports_vectors_and_lists() {
    run_stdlib_case(
        r#"(print (interleave [1 2] [3 4]))
           (print (interleave [1 2 3] '(4 5)))
           (print (interleave '(1) [3 4]))
           (print (interleave [] [1]))
           (print (interleave [nil false] [1 2]))"#,
        "(1 3 2 4)\n(1 4 2 5)\n(1 3)\nnil\n(nil 1 false 2)\n",
    );
}

#[test]
fn stdlib_nested_updates_reject_empty_paths_before_calling_the_callback() {
    run_stdlib_case(
        r#"(defun check-updates ()
             (print (try (assoc-in {} [] 1) (catch e (error-value e))))
             (print (try (update-in {} [] (lambda (x) (print :unexpected) x))
                         (catch e (error-value e))))
             (print (try (assoc-in {} :bad 3) (catch e (error-value e))))
             (print (try (update-in {} :bad inc) (catch e (error-value e))))
             (print (get-in (assoc-in {} [:a :b] 5) [:a :b]))
             (print (get-in (update-in {:n 4} [:n] inc) [:n])))
           (check-updates)"#,
        concat!(
            "assoc-in requires a non-empty path\nupdate-in requires a non-empty path\n",
            "nth: expected collection, got :bad\nnth: expected collection, got :bad\n5\n5\n"
        ),
    );
}

#[test]
fn stdlib_match_binds_the_entire_sequence_for_a_leading_rest() {
    run_stdlib_case(
        r#"(print (match [1 2 3] ([&rest xs] xs) (_ :miss)))
           (print (match '(1 2) ([&rest xs] xs) (_ :miss)))
           (print (match [] ([&rest xs] xs) (_ :miss)))
           (print (match '() ([&rest xs] xs) (_ :miss)))
           (print (match 7 ([&rest xs] xs) (_ :miss)))
           (print (match [1 2] ([h &rest xs] xs) (_ :miss)))"#,
        "[1 2 3]\n(1 2)\n[]\n()\n:miss\n[2]\n",
    );
}

#[test]
fn stdlib_partition_errors_are_catchable() {
    run_stdlib_case(
        "(print (try (partition 0 []) (catch e (error-value e))))
         (print (partition 2 [1 2 3]))",
        "partition requires a positive integer size\n([1 2] [3])\n",
    );
}

#[test]
fn collection_get_uses_default_only_for_missing_entries() {
    run_case(
        r#"(print (get [1] 2 99))
           (print (get [1] -1 99))
           (print (get [1] :key 99))
           (print (get [1] 0.0 99))
           (print (get [nil] 0 (progn (print "default") 99)))
           (print (get [] 0))
           (print (get nil 0 99))
           (print (get (list 1) 0 99))
           (print (get {:key nil} :key 99))"#,
        "99\n99\n99\n99\ndefault\nnil\nnil\n99\nnil\nnil\n",
    );
}

#[test]
fn collection_nth_errors_are_caught_without_replaying_side_effects() {
    run_case(
        r#"(print (nth nil 0))
           (print (nth [1] 2))
           (print (nth (list 1) 2))
           (print (nth (list 1 2) 1))
           (try (nth nil (progn (print "before") -1))
                (print "never")
                (catch e (print (error-value e))))
           (try (nth [1] :key) (catch e (print (error-value e))))
           (try (nth 42 0) (catch e (print (error-value e))))
           (print "after")"#,
        concat!(
            "nil\nnil\nnil\n2\nbefore\nnth: index cannot be negative\n",
            "nth: index must be integer, got :key\nnth: expected collection, got 42\n",
            "after\n",
        ),
    );
}

#[test]
fn collection_lookup_argument_errors_skip_remaining_arguments() {
    run_case(
        r#"(try (get (throw "collection") (print "never") (print "never"))
                (catch e (print (error-value e))))
           (try (get [1] (throw "key") (print "never"))
                (catch e (print (error-value e))))
           (try (get [1] 0 (throw "default"))
                (catch e (print (error-value e))))
           (try (nth (throw "nth") (print "never"))
                (catch e (print (error-value e))))"#,
        "collection\nkey\ndefault\nnth\n",
    );
}

#[test]
fn collection_lookups_treat_empty_list_as_nil() {
    run_case(
        r#"(print (get (list) 0 99))
           (print (nth (list) 0))
           (try (nth [1] (list)) (catch e (print (error-value e))))"#,
        "99\nnil\nnth: index must be integer, got nil\n",
    );
}

#[test]
fn collection_lookup_literal_arguments_propagate_errors() {
    run_case(
        r#"(try (get [(throw "vector") (print "never")] 0 99)
                (catch e (print (error-value e))))
           (try (get {(throw "map-key") (print "never")} :key 99)
                (catch e (print (error-value e))))
           (try (get {:key (throw "map-value")} :key 99)
                (catch e (print (error-value e))))
           (print "after")"#,
        "vector\nmap-key\nmap-value\nafter\n",
    );
}

#[test]
fn collection_lookup_list_arguments_evaluate_left_to_right() {
    run_case(
        r#"(try (get (list (nth [1] -1) (print "never")) 0 99)
                (catch e (print (error-value e))))
           (print (list (progn (print "first") 1) (progn (print "second") 2)))"#,
        "nth: index cannot be negative\nfirst\nsecond\n(1 2)\n",
    );
    run_case(
        r#"(try (get (list (throw "list") (print "never")) 0 99)
                (catch e (print (error-value e))))"#,
        "list\n",
    );
}

fn run_string_case(body: &str, expected: &str) {
    run_case_in_modes(
        body,
        expected,
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn substring_rejects_bad_indices_and_types_without_losing_side_effects() {
    run_string_case(
        r#"(print (substring "a東京" 1 3))
           (print (= (substring "abc" 3 3) ""))
           (print (try (substring "abc" 2 4) (catch e (error-value e))))
           (print (try (substring "abc" 2 1) (catch e :range)))
           (print (try (substring "a" -1 0) (catch e (error-value e))))
           (print (try (substring "a" 0 -1) (catch e (error-value e))))
           (print (try (substring 7 0 1) (catch e (error-value e))))
           (print (try (substring "a" nil 1) (catch e (error-value e))))
           (print (try (substring "a" 0 1.0) (catch e (error-value e))))
           (print (try (substring "a" (print 0)) (catch e :arity)))
           (print (try (substring "a" (throw :stop) (print :skipped)) (catch e (error-value e))))"#,
        concat!(
            "東京\ntrue\nsubstring index out of bounds: start=2, end=4, length=3\n:range\n",
            "substring start must be non-negative\nsubstring end must be non-negative\n",
            "substring first argument must be a string\nsubstring start must be an integer\n",
            "substring end must be an integer\n0\n:arity\n:stop\n"
        ),
    );
}

#[test]
fn string_append_checks_every_argument_after_evaluation() {
    run_string_case(
        r#"(print (try (string-append 42) (catch e (error-value e))))
           (print (try (string-append "a" 2 (print "once")) (catch e :type)))
           (print (try (string-append nil (throw :stop) (print :skipped)) (catch e (error-value e))))
           (print (= (string-append) ""))
           (print (string-append "東京"))
           (print (string-append "a" "b" "c"))"#,
        "string-append requires string arguments\nonce\n:type\n:stop\ntrue\n東京\nabc\n",
    );
}

#[test]
fn str_converts_and_concatenates_values_in_order() {
    run_string_case(
        r#"(print (str [1 2]))
           (print (str {:k (list :a [true nil])}))
           (print (= (str) ""))
           (print (str "n=" 3 ", " :東京 " " nil))
           (print (str (progn (print "first") "first") (progn (print "second") "second")))
           (print (try (str "before" (throw :stop) (print :skipped)) (catch e (error-value e))))"#,
        "[1 2]\n{:k (:a [true nil])}\ntrue\nn=3, :東京 nil\nfirst\nsecond\nfirstsecond\n:stop\n",
    );
}

#[test]
fn string_type_errors_are_catchable_without_replaying_arguments() {
    run_string_case(
        r#"(print (try (string-length 2) (catch e (error-value e))))
           (print (try (string-split 7 ",") (catch e (error-value e))))
           (print (try (string-replace "x" "x" nil) (catch e (error-value e))))
           (print (try (char-at "a" -1) (catch e (error-value e))))
           (print (try (char-at "a" 0.1) (catch e (error-value e))))
           (print [(try (string-upper nil) (catch e :upper))
                   (try (string-lower 2) (catch e :lower))
                   (try (string-trim 2) (catch e :trim))
                   (try (string-trim-left 2) (catch e :left))
                   (try (string-trim-right 2) (catch e :right))
                   (try (string->number false) (catch e :parse))
                   (try (number->string true) (catch e :number))])
           (print [(try (string-starts-with? "" nil) (catch e :prefix))
                   (try (string-ends-with? nil "") (catch e :suffix))
                   (try (string-contains? "" nil) (catch e :contains))
                   (try (string-index-of nil "") (catch e :index))])
           (print (try (string-replace nil (print :once) (throw :stop)) (catch e (error-value e))))
           (print [(string-length "東京") (char-at "東京" 2) (string->number "abc")])"#,
        concat!(
            "string-length requires a string argument\nstring-split first arg must be a string\n",
            "string-replace third arg must be a string\nchar-at index must be non-negative\n",
            "char-at second arg must be an integer\n[:upper :lower :trim :left :right :parse :number]\n",
            "[:prefix :suffix :contains :index]\n:once\n:stop\n[2 nil nil]\n"
        ),
    );
}

#[test]
fn print_accepts_any_arity_and_returns_nil() {
    run_string_case(
        r#"(print (print 1))
           (print (print))
           (print (print "text" [1 2] :done nil))
           (print (lambda () 1))
           (print (print :first) (print :second))
           (print (try (print :skip (throw :stop)) (catch e (error-value e))))"#,
        "1\nnil\n\nnil\ntext [1 2] :done nil\nnil\n<user-func>\n:first\n:second\nnil nil\n:stop\n",
    );
}

#[test]
fn string_split_preserves_earlier_elements_across_collections() {
    let input = (0..10_000)
        .map(|i| format!("p{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let body = format!(
        r#"(let ((parts (string-split "{input}" ",")))
             (print (count parts))
             (print (= (first parts) "p0"))
             (print (= (nth parts 5000) "p5000"))
             (print (= (last parts) "p9999")))
           (print (= (string-split "aaa" "aa") (list "" "a")))"#
    );
    run_case(&body, "10000\ntrue\ntrue\ntrue\ntrue\n");
}

#[test]
fn collection_nth_uncaught_errors_exit_one() {
    run_case_status(
        r#"(print "once") (nth nil :key) (print "never")"#,
        "once\n",
        1,
    );
}

#[test]
fn dotimes_counts_and_shadowing_match_across_execution_modes() {
    run_case_in_modes(
        r#"(print (dotimes (i (progn (print "once") 3))
                    (print i) (let ((i 10)) (print i))))
           (print (dotimes (i 0) (print "never")))
           (try (dotimes (i -1) (print "never")) (catch e (print (error-value e))))
           (dolist (bad [1.5 nil "abc" false])
             (try (dotimes (i bad) (print "never")) (catch e (print (error-value e)))))
           (try (dotimes (i (if false 1)) (print "never")) (catch e (print (error? e))))
           (try (dotimes (i (throw "original")) (print "never")) (catch e (print (error-value e))))"#,
        concat!(
            "once\n0\n10\n1\n10\n2\n10\nnil\nnil\ndotimes count must be non-negative\n",
            "dotimes count must be an integer\ndotimes count must be an integer\n",
            "dotimes count must be an integer\ndotimes count must be an integer\n",
            "true\noriginal\n",
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn captured_loop_variables_keep_their_iteration_and_share_explicit_cells() {
    run_case_in_modes(
        r#"(try
             (do
               (dotimes (i 2)
                 (let* ((state (atom i)) (read-i (lambda () (deref state))))
                   (reset! state 5) (print (read-i))))
               (dolist (i [1 2])
                 (let* ((state (atom i)) (write-i (lambda () (reset! state 6))))
                   (write-i) (print (deref state))))
               (let ((saved (local-cell nil)))
                 (loop [i 0]
                   (if (= i 0)
                       (progn (saved (lambda () i)) (recur 1))
                       (print ((saved))))))
               (let ((saved (local-cell nil)))
                 (dotimes (i 2)
                   (if (= i 0) (saved (lambda () i)) (print ((saved))))))
               (let ((saved (local-cell nil)) (keys (local-cell {})))
                 (dolist (i [10 20 30])
                   (keys (assoc (keys) (lambda () i) i))
                   (if (= i 10) (saved (lambda () (lambda () i)))))
                 (print (((saved))) (count (keys))))
               (print (loop [i 0 f nil]
                 (if (= i 0) (recur 1 (lambda () i)) [(f) i])))
               nil)
             (catch e (print :unexpected)))"#,
        "5\n5\n6\n6\n0\n0\n10 3\n[0 1]\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn last_iteration_closure_releases_unused_atom_roots() {
    run_case_in_modes(
        "(defvar before (gc-root-count))
         (defvar last-reader
           (loop [i 0 last nil]
             (if (< i 2000)
                 (let ((unused (atom i))) (recur (+ i 1) (lambda () i)))
                 last)))
         (print (last-reader) (< (- (gc-root-count) before) 5))",
        "1999 true\n",
        0,
        &["interpreter"],
    );
}

#[test]
fn ordinary_calls_in_closures_release_unused_atom_roots() {
    run_case_in_modes(
        "(defun plus-one (n) (+ n 1))
         (defvar before (gc-root-count))
         (defvar reader
            (loop [i 0 last nil]
               (if (< i 2000)
                 (let ((unused (atom i))) (recur (+ i 1) (lambda () (if true (plus-one i) (+ i 2)))))
                 last)))
         (print (reader) (- (gc-root-count) before))",
        "2000 0\n",
        0,
        &["interpreter"],
    );
}

#[test]
fn dropping_a_chain_of_iteration_closures_is_stack_safe() {
    // Keep a real reference to the preceding closure. Exercise a compact
    // let, a dynamic scope, and a factory whose own parent is the root.
    for next in [
        "(let ((p previous) (k i)) (lambda () p k))",
        "(let ((p previous)) (lambda () (eval 'p)))",
        "(make previous)",
    ] {
        let program = format!(
            "(defvar make (lambda (old) (lambda () old)))
             (print (do
                (loop [i 0 previous nil]
                   (if (< i 20000) (recur (+ i 1) {next}) previous))
                5))"
        );
        let dir = tempfile::tempdir().unwrap();
        program_command(&program, "interpreter", &dir)
            .timeout(Duration::from_secs(60))
            .assert()
            .success()
            .stdout("5\n");
    }
}

#[test]
fn spawn_receives_each_iterations_argument_value() {
    run_case_in_modes(
        r#"(let ((q (chan)) (deliver (lambda (ch n) (send ch n))))
             (dotimes (i 4) (spawn deliver q i))
             (print (+ (recv q) (recv q) (recv q) (recv q))))"#,
        "6\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn spawn_accepts_builtin_values() {
    run_case_in_modes(
        "(spawn abs -1) (print 42)",
        "42\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn spawn_propagates_errors_before_starting_a_task() {
    run_case_in_modes(
        r#"(try (spawn (throw "callee")) (catch e (print (error-value e))))
           (let ((f (lambda (a b) (print "never"))))
             (try (spawn f (throw "arg") (print "never")) (catch e (print (error-value e)))))"#,
        "callee\narg\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn dotimes_uncaught_type_error_stops_before_the_body() {
    run_case_status(
        r#"(dotimes (i (progn (print "once") "invalid")) (print "never"))
           (print "never")"#,
        "once\n",
        1,
    );
}

#[test]
fn dolist_errors_and_iteration_match_across_execution_modes() {
    run_case(
        r#"(try (dolist (x (progn (print "input") 1)) (print "never"))
                (print "never")
                (catch e (print (error-value e))))
           (dolist (invalid ["" "abc" {} {:key 1} false])
             (try (dolist (x invalid) (print "never"))
                  (catch e (print (error? e)))))
           (try (dolist (x (progn (print "input") (throw "original")))
                  (print "never"))
                (catch e (print (error-value e))))
           (try (dolist (x (throw "direct")) (print "never"))
                (catch e (print (error-value e))))
           (print (dolist (x '(1 2)) (print x)))
           (print (dolist (x [3 4]) (print x)))
           (print (dolist (x '()) (print "never")))
           (print (dolist (x nil) (print "never")))
           (print (dolist (x (if false 1)) (print "never")))
           (print (empty? ""))
           (print (empty? {}))"#,
        concat!(
            "input\ndolist requires a list or vector to iterate over\n",
            "true\ntrue\ntrue\ntrue\ntrue\ninput\noriginal\ndirect\n",
            "1\n2\nnil\n3\n4\nnil\nnil\nnil\nnil\ntrue\ntrue\n",
        ),
    );
}

#[test]
fn dolist_uncaught_type_error_exits_one() {
    run_case_status(
        r#"(dolist (x (progn (print "once") false)) (print "never"))
           (print "never")"#,
        "once\n",
        1,
    );
}

#[test]
fn top_level_uncaught_dolist_error_skips_main() {
    for mode in ["interpreter", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("probe.lisp");
        fs::write(
            &source,
            r#"(dolist (x (progn (print "before") 1)) (print "never"))
               (print "never")
               (defun main () (print "main-ran"))"#,
        )
        .unwrap();
        source_command(&source, mode, &dir)
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(10))
            .assert()
            .code(1)
            .stdout("before\n");
    }
}

#[test]
fn top_level_caught_dolist_error_allows_main() {
    for mode in ["interpreter", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("probe.lisp");
        fs::write(
            &source,
            r#"(try (dolist (x (progn (print "before") 1)) (print "never"))
                    (catch e (print (error-value e))))
               (print "after")
               (defun main () (print "main-ran"))"#,
        )
        .unwrap();
        source_command(&source, mode, &dir)
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("before\ndolist requires a list or vector to iterate over\nafter\nmain-ran\n")
            .stderr("");
    }
}

#[test]
fn failed_io_is_not_replayed_by_interpreter_fallback() {
    run_case(
        r#"(try (sh "printf once >> marker; printf '\000'")
                (catch e (print (error? e))))
           (print (read-file "marker"))"#,
        "true\nonce\n",
    );
}

#[test]
fn json_round_trip_and_errors_preserve_output_order() {
    let body = r#"
        (let ((data (json-parse (read-stdin))))
          (print (json-stringify data))
          (print (= data (json-parse (json-stringify data)))))
        (try (json-parse (progn (print "once") "[-9223372036854775809]"))
             (print "never")
             (catch e (print (error? e))))
        (try (json-stringify (progn (print "once") {:invalid nil}))
             (print "never")
             (catch e (print (error? e))))
        (print "after")
    "#;
    let input = r#" {"$serde_json::private::Number":"1", "duplicate":0, "日本語":[null,true,false,9223372036854775807,-9223372036854775808,1.0,-0.0,5e-324,{"escaped":"\u96ea\ud83e\udd8a\n\""}], "duplicate":1} "#;
    let expected = r#"{"$serde_json::private::Number":"1","duplicate":1,"日本語":[null,true,false,9223372036854775807,-9223372036854775808,1.0,-0.0,5e-324,{"escaped":"雪🦊\n\""}]}"#;
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        program_command(body, mode, &dir)
            .write_stdin(input)
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout(format!("{expected}\ntrue\nonce\ntrue\nonce\ntrue\nafter\n"))
            .stderr("");
    }
}

#[test]
fn json_rejects_nul_invalid_unicode_and_excessive_nesting() {
    let body = r#"
        (let ((data (json-parse (read-line))))
          (print (string-length (json-stringify data)))
          (try (json-stringify [data]) (catch e (print (error? e)))))
        (dotimes (i 5)
          (try (json-parse (read-line)) (catch e (print (error? e)))))
    "#;
    let nested = |n: usize| format!("{}null{}\n", "[".repeat(n), "]".repeat(n));
    let input = format!(
        "{}{}{}\n{}\n{}\n{}\n",
        nested(128),
        nested(129),
        r#"["a\u0000b"]"#,
        r#"{"a\u0000b":1}"#,
        r#"{"duplicate":"\ud800","duplicate":1}"#,
        r#"{"duplicate":9223372036854775808,"duplicate":1}"#,
    );
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        program_command(body, mode, &dir)
            .write_stdin(input.as_bytes())
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("260\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\n")
            .stderr("");
    }
}

#[test]
fn json_forward_calls_respect_user_definitions() {
    let body = r#"
        (defun probe () (list (json-stringify (json-parse "null"))
                             (map json-parse ["0"])
                             (map json-stringify [true])))
        (defun main () (print (probe)))
        (defun json-parse (text) :user)
        (defun json-stringify (value) value)
    "#;
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("probe.lisp");
        fs::write(&source, body).unwrap();
        source_command(&source, mode, &dir)
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("(:user [:user] [true])\n")
            .stderr("");
    }
}

#[test]
fn json_function_values_preserve_shadowing_and_throw_propagation() {
    run_case(
        r#"(print (map json-parse ["1" "2"]))
           (print (type-of json-parse))
           (print json-parse)
           (print (map (let ((json-stringify (lambda (value) :local))) json-stringify) [1]))
           (let ((encode json-stringify))
             (print (encode [nil true]))
             (try (encode 0 1) (catch e (print (error-value e)))))
           (try (map json-parse ["bad"])
                (print "never")
                (catch e (print (error? e))))
           (try (reduce json-stringify 0 [1]) (catch e (print (error-value e))))
           (print "after")"#,
        "[1 2]\nfunction\n<native-func>\n[:local]\n[null,true]\njson-stringify requires exactly 1 argument\ntrue\njson-stringify requires exactly 1 argument\nafter\n",
    );
}

#[test]
fn json_map_rejects_invalid_collections() {
    run_case(
        "(try (print (map json-parse 1)) (catch e (print (error-value e))))",
        "map expects a list or vector as the second argument, got: 1\n",
    );
}

#[test]
fn json_map_keeps_every_result_during_large_conversions() {
    let body = "(print (json-stringify (map json-parse (json-parse (read-stdin)))))";
    let rows: Vec<_> = (0..5_000).map(|i| format!(r#"[{i},"row-{i}"]"#)).collect();
    let quoted: Vec<_> = rows
        .iter()
        .map(|row| format!(r#""{}""#, row.replace('"', "\\\"")))
        .collect();
    let input = format!("[{}]", quoted.join(","));
    let expected = format!("[{}]\n", rows.join(","));

    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let output = program_command(body, mode, &dir)
            .write_stdin(input.as_bytes())
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{mode}: {stderr}");
        assert!(stderr.is_empty(), "{mode}: {stderr}");
        assert!(
            output.stdout == expected.as_bytes(),
            "{mode}: output differs from the expected rows"
        );
    }
}

#[test]
fn spawning_a_json_function_without_arguments_reports_an_error() {
    for mode in ["jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        program_command(r#"(spawn json-parse) (print "after")"#, mode, &dir)
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("after\n")
            .stderr("Uncaught throw in spawned task\n");
    }
}

#[test]
fn script_io_shares_stdin_and_preserves_application_arguments() {
    let body = r#"
        (print (= (script-args) (list "" "two words" "--" "--help" "compile")))
        (print (= (read-line) "line"))
        (print (= (read-line) ""))
        (print (read-stdin))
        (print (= (read-stdin) ""))
        (print (read-line))
    "#;
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let mut command = program_command(body, mode, &dir);
        if !mode.starts_with("aot") {
            command.arg("--");
        }
        command
            .args(["", "two words", "--", "--help", "compile"])
            .write_stdin(b"line\r\n\r\nrest\r\ntail\r")
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("true\ntrue\ntrue\nrest\r\ntail\r\ntrue\nnil\n")
            .stderr("");
    }
}

#[test]
fn script_io_stdin_errors_are_catchable_and_consumed_once() {
    let body = r#"
        (try (read-line) (print "never") (catch e (print (error-value e))))
        (print (read-line))
        (try (read-stdin) (print "never") (catch e (print (error-value e))))
        (print (= (read-stdin) ""))
        (print (read-line))
    "#;
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        program_command(body, mode, &dir)
            .write_stdin(b"a\x00b\r\nnext\r\nx\x00y")
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout(
                "read-line result contains NUL\nnext\nread-stdin result contains NUL\ntrue\nnil\n",
            )
            .stderr("");
    }
}

#[cfg(unix)]
#[test]
fn startup_recovers_only_recorded_unlocked_slots_before_user_code() {
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let parent = dir.path().join("external");
        let state = dir.path().join("recovery");
        let registry = state.join("dlisp/pending-writes");
        fs::create_dir_all(&registry).unwrap();
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(&parent).unwrap();
        let slot = parent.join(format!(".dlisp-write-{}", "a".repeat(24)));
        fs::create_dir(&slot).unwrap();
        fs::set_permissions(&slot, fs::Permissions::from_mode(0o700)).unwrap();
        let lock = fs::File::open(&slot).unwrap();
        lock.lock().unwrap();
        let meta = lock.metadata().unwrap();
        let record = |ino| {
            registry.join(format!(
                "{}-{}-{}",
                meta.dev(),
                ino,
                slot.file_name().unwrap().to_str().unwrap()
            ))
        };
        let data = slot.join(format!("data-{}", meta.ino()));
        fs::write(&data, "pending").unwrap();
        let stderr = if mode == "checked-jit" {
            "JIT main: compiled\n"
        } else {
            ""
        };
        let probe = || {
            let mut cmd = program_command(
                &format!(
                    r#"(print (file-exists? "external/{}/data-{}"))"#,
                    slot.file_name().unwrap().to_str().unwrap(),
                    meta.ino()
                ),
                mode,
                &dir,
            );
            cmd.current_dir(dir.path())
                .env("HOME", dir.path())
                .env("XDG_STATE_HOME", dir.path().join("new"))
                .env("DLISP_RECOVERY_STATE_DIRS", &state)
                .timeout(Duration::from_secs(10));
            cmd
        };
        let upgraded = registry.join(format!(
            "{}-{}-p{}-{}",
            meta.dev(),
            meta.ino(),
            parent.metadata().unwrap().ino(),
            slot.file_name().unwrap().to_str().unwrap()
        ));
        let legacy = record(meta.ino());
        symlink(&parent, &legacy).unwrap();
        // Do not replace a conflicting entry during migration.
        fs::write(&upgraded, "keep").unwrap();
        probe().assert().success().stderr(stderr).stdout("true\n");
        assert_eq!(fs::read_to_string(&upgraded).unwrap(), "keep");
        assert!(legacy.is_symlink());
        fs::remove_file(&upgraded).unwrap();

        probe().assert().success().stderr(stderr).stdout("true\n");
        assert_eq!(fs::read_link(&upgraded).unwrap(), parent);
        assert!(!legacy.is_symlink());
        // A crash after adding the new key can leave both versions.
        symlink(&parent, &legacy).unwrap();
        probe().assert().success().stderr(stderr).stdout("true\n");
        assert!(!legacy.is_symlink());
        assert!(upgraded.is_symlink());

        let saved = dir.path().join("saved");
        fs::rename(&parent, &saved).unwrap();
        fs::create_dir(&parent).unwrap();
        probe().assert().success().stderr(stderr).stdout("false\n");
        assert!(upgraded.is_symlink());
        fs::remove_dir(&parent).unwrap();
        fs::rename(saved, &parent).unwrap();
        drop(lock);
        fs::remove_file(&upgraded).unwrap();
        symlink(&parent, record(meta.ino() + 1)).unwrap();
        probe().assert().success().stderr(stderr).stdout("true\n");
        assert!(record(meta.ino() + 1).is_symlink());
        // Legacy records lack a parent inode. At least retain them if
        // the device at the mount point is different and the slot absent.
        let other_device = registry.join(format!(
            "{}-{}-.dlisp-write-{}",
            meta.dev() ^ 1,
            meta.ino(),
            "b".repeat(24)
        ));
        symlink(&parent, &other_device).unwrap();
        let absent = registry.join(format!(
            "{}-{}-.dlisp-write-{}",
            meta.dev(),
            meta.ino(),
            "c".repeat(24)
        ));
        symlink(&parent, &absent).unwrap();
        // Older writers recorded the same slot in both state directories.
        let home = dir.path().join(".local/state/dlisp/pending-writes");
        fs::create_dir_all(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&parent, home.join(upgraded.file_name().unwrap())).unwrap();
        symlink(&parent, home.join(legacy.file_name().unwrap())).unwrap();
        symlink(&parent, &legacy).unwrap();
        probe().assert().success().stderr(stderr).stdout("false\n");
        assert!(other_device.is_symlink());
        assert!(absent.is_symlink());
        assert_eq!(fs::read_dir(home).unwrap().count(), 0);
        assert!(!upgraded.is_symlink());
        assert!(!slot.exists());
        assert!(!record(meta.ino()).is_symlink());
    }
}

#[cfg(unix)]
#[test]
fn script_io_atomic_replacement_outside_requests() {
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("target");
        fs::write(&target, "old").unwrap();
        let original = fs::File::open(&target).unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("alias")).unwrap();
        program_command(
            r#"(print (write-file "target" "new"))
               (try (write-file "alias" "wrong") (catch e (print (error? e))))
               (print (read-file "target"))"#,
            mode,
            &dir,
        )
        .current_dir(dir.path())
        .timeout(Duration::from_secs(10))
        .assert()
        .success()
        .stdout("true\ntrue\nnew\n")
        .stderr("");
        assert_eq!(std::io::read_to_string(original).unwrap(), "old", "{mode}");
        assert_eq!(fs::read_to_string(target).unwrap(), "new", "{mode}");
    }
}

#[cfg(unix)]
#[test]
fn script_io_untrusted_storage_rejects_before_staging() {
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("target");
        fs::write(&target, "old").unwrap();
        let mut cmd = program_command(
            r#"(try (write-file "target" "new") (catch e (print (error-value e))))
               (try (write-file "missing" "new") (catch e (print (error-value e))))
               (try (generate-json-lines abs 1 "target") (catch e (print (error-value e))))
               (try (generate-csv (lambda (i) [i]) 1 "target") (catch e (print (error-value e))))
               (try (map-tsv (lambda (row) row) "target" "missing") (catch e (print (error-value e))))
               (try (convert-records :csv :json-lines "target" "target") (catch e (print (error-value e))))"#,
            mode,
            &dir,
        );
        cmd.current_dir(dir.path()).timeout(Duration::from_secs(10));
        let registry = dir.path().join("devices.json");
        fs::write(&registry, "{").unwrap();
        for (key, value) in [
            ("DLISP_TRUSTED_WRITE_DEVICES", ""),
            ("DLISP_TRUSTED_WRITE_DEVICES", "relative:/dev/null:/missing"),
            ("DLISP_TRUSTED_WRITE_REGISTRY", ""),
            ("DLISP_TRUSTED_WRITE_REGISTRY", "relative.json"),
            ("DLISP_TRUSTED_WRITE_REGISTRY", "/missing"),
            ("DLISP_TRUSTED_WRITE_REGISTRY", registry.to_str().unwrap()),
        ] {
            cmd.env_remove("DLISP_TRUSTED_WRITE_DEVICES")
                .env_remove("DLISP_TRUSTED_WRITE_REGISTRY")
                .env(key, value)
                .assert()
                .success()
                .stdout("write-file error: untrusted storage\n".repeat(6))
                .stderr(if mode == "checked-jit" {
                    "JIT main: compiled\n"
                } else {
                    ""
                });
            assert_eq!(fs::read_to_string(&target).unwrap(), "old");
            assert!(!dir.path().join("missing").exists());
        }
    }
}

#[test]
fn script_io_write_errors_stop_later_side_effects() {
    let body = r#"
        (print (write-file (progn (print "path") "output")
                           (progn (print "content") "first")))
        (print (write-file "output" "second"))
        (try (write-file (throw "path failed") (write-file "unexpected" "content"))
             (catch e (print (error-value e))))
        (try (write-file "output" (throw "content failed"))
             (catch e (print (error-value e))))
        (try (write-file "missing/file" (progn (print "once") "content"))
             (write-file "unexpected" "content")
             (catch e (print (error? e))))
        (try (write-file (progn (print "only") "output"))
             (catch e (print (error-value e))))
    "#;
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        program_command(body, mode, &dir)
            .current_dir(dir.path())
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout(concat!(
                "path\ncontent\ntrue\ntrue\npath failed\ncontent failed\nonce\ntrue\n",
                "only\nwrite-file requires exactly 2 arguments (path content)\n",
            ))
            .stderr("");
        assert_eq!(fs::read(dir.path().join("output")).unwrap(), b"second");
        assert!(!dir.path().join("unexpected").exists());
    }
}

#[test]
fn script_io_waits_for_stdin_without_blocking_local_tasks() {
    for (read, reader_is_spawned) in [
        ("read-line", false),
        ("read-stdin", false),
        ("read-line", true),
        ("read-stdin", true),
    ] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("probe.lisp");
        let program = if reader_is_spawned {
            r#"(defun input (started finished)
                 (send started 1)
                 (print (receive))
                 (send finished 1))
               (defvar started (chan))
               (defvar finished (chan))
               (spawn input started finished)
               (recv started)
               (print "ready")
               (recv finished)"#
        } else {
            r#"(defun announce () (print "ready"))
               (defun input () (print (receive)))
               (spawn announce)
               (input)"#
        };
        fs::write(&source, format!("(defun receive () ({read}))\n{program}")).unwrap();
        let mut child = ProcessCommand::new(env!("CARGO_BIN_EXE_dlisp"))
            .arg(source)
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (announce, ready) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut line = String::new();
            stdout.read_line(&mut line).unwrap();
            announce.send(line).unwrap();
            let mut rest = String::new();
            stdout.read_to_string(&mut rest).unwrap();
            rest
        });
        let first_line = ready.recv_timeout(Duration::from_secs(5));
        if first_line.as_deref() != Ok("ready\n") {
            let _ = child.kill();
            child.wait().unwrap();
            let _ = reader.join();
            panic!("{read}, spawned reader {reader_is_spawned}: expected readiness, got {first_line:?}");
        }
        child.stdin.take().unwrap().write_all(b"input\n").unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{read}: {output:?}");
        assert!(output.stderr.is_empty(), "{read}: {output:?}");
        assert_eq!(
            reader.join().unwrap(),
            if read == "read-line" {
                "input\n"
            } else {
                "input\n\n"
            },
        );
    }
}

#[cfg(unix)]
#[test]
fn script_io_fifo_read_allows_local_writer_to_run() {
    for reader in ["load-fifo", "indirect", "through read-file"] {
        let dir = TempDir::new().unwrap();
        assert!(ProcessCommand::new("mkfifo")
            .arg(dir.path().join("fifo"))
            .status()
            .unwrap()
            .success());
        let source = dir.path().join("probe.lisp");
        fs::write(
            &source,
            format!(
                r#"
           (defun load-fifo (path) (read-file path))
           (defun indirect (path) (load-fifo path))
           (defun through (f path) (f path))
           (defun writer () (write-file "fifo" "ready"))
           (spawn writer)
           (print ({reader} "fifo"))"#
            ),
        )
        .unwrap();
        source_command(&source, "jit", &dir)
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(5))
            .assert()
            .success()
            .stdout("ready\n")
            .stderr("");
    }
}

#[cfg(unix)]
#[test]
fn script_io_writes_to_a_pipe_without_blocking_local_tasks() {
    let dir = TempDir::new().unwrap();
    assert!(ProcessCommand::new("mkfifo")
        .arg(dir.path().join("fifo"))
        .status()
        .unwrap()
        .success());
    let source = dir.path().join("probe.lisp");
    fs::write(
        &source,
        r#"(defun drain (result) (send result (read-file "fifo")))
           (defun write () (print (write-file "fifo" "data from fifo")))
           (defvar result (chan))
           (spawn drain result)
           (write)
           (print (recv result))"#,
    )
    .unwrap();
    source_command(&source, "jit", &dir)
        .current_dir(dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .stdout("true\ndata from fifo\n")
        .stderr("");
}

#[test]
fn script_io_forward_calls_respect_user_definitions() {
    for mode in ["jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("probe.lisp");
        fs::write(dir.path().join("output"), "original").unwrap();
        fs::write(
            &source,
            r#"(defun write-probe () (write-file "output" "overwritten"))
               (defun read-probe () (list (read-line) (read-stdin) (script-args)))
               (defun main () (print (write-probe)) (print (read-probe)))
               (defun write-file (path content) false)
               (defun read-line () :line)
               (defun read-stdin () :stdin)
               (defun script-args () :args)"#,
        )
        .unwrap();
        source_command(&source, mode, &dir)
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(5))
            .assert()
            .success()
            .stdout("false\n(:line :stdin :args)\n")
            .stderr("");
        assert_eq!(fs::read(dir.path().join("output")).unwrap(), b"original");
    }
}

#[test]
fn script_io_forward_declarations_preserve_existing_builtin_resolution() {
    for mode in ["jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("probe.lisp");
        fs::write(
            &source,
            r#"(defun announce () (print "ready"))
               (announce)
               (defun print (value) false)"#,
        )
        .unwrap();
        source_command(&source, mode, &dir)
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(5))
            .assert()
            .success()
            .stdout("ready\n")
            .stderr("");
    }
}

#[test]
fn script_io_pending_tasks_leave_pure_recursive_functions_compiled() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("probe.lisp");
    let definition = "(defun walk (n) (if (= n 0) 0 (+ 1 (walk (- n 1)))))";
    for program in [
        "(defun ping () 0) (spawn ping) (print (walk 1024))",
        "(defun walk-and-send (out) (send out (walk 1024)))
         (defvar result (chan))
         (spawn walk-and-send result)
         (print (recv result))",
    ] {
        fs::write(&source, format!("{definition}\n{program}")).unwrap();
        source_command(&source, "jit", &dir)
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(5))
            .assert()
            .success()
            .stdout("1024\n")
            .stderr("");
    }
}

#[test]
fn arithmetic_errors_escape_callbacks_and_nested_function_calls() {
    run_case(
        r#"(try (let ((f (lambda () (/ 1 0)))) (f)) (catch e (print (error-value e))))
           (try (map (lambda (x) (/ 1 x)) (list 0 1))
                (catch e (print (error-value e))))
           (try (try (/ 1 0)) (catch e (print (error-value e))))
           (print (+ 2 3))
           (try (throw "fresh") (catch e (print (error-value e))))"#,
        "Division by zero\nDivision by zero\nDivision by zero\n5\nfresh\n",
    );
}

#[test]
fn io_functions_work_inside_compiled_functions() {
    run_case(
        r#"(print (read-file "data"))
           (print (file-exists? "data")) (print (is-file? "data"))
           (print (is-dir? "folder"))
           (print (= (list-dir "folder") (list "item")))
           (print (read-file "missing")) (print (file-exists? "missing"))
           (print (is-file? "missing")) (print (is-dir? "missing"))
           (print (delete-file "folder")) (print (delete-file "folder"))"#,
        "hello\ntrue\ntrue\ntrue\ntrue\nnil\nfalse\nfalse\nfalse\ntrue\nfalse\n",
    );
}

#[test]
fn sh_returns_a_map_and_evaluates_arguments_left_to_right() {
    run_case(
        r#"(let ((r (sh (progn (print "command") "printf")
                         (progn (print "format") "%s")
                         (progn (print "value") "ok"))))
              (print (type-of r)) (print (get r :status))
              (print (get r :stdout)) (print (get r :stderr)))
           (let ((r (sh "printf shell; printf err >&2; exit 7")))
              (print (get r :status)) (print (get r :stdout))
              (print (get r :stderr)))
           (print (get (sh "dlisp-no-such-command-78123" "arg") :status))"#,
        "command\nformat\nvalue\nmap\n0\nok\n\n7\nshell\nerr\n-1\n",
    );
}

#[test]
fn io_errors_are_caught_and_do_not_poison_later_calls() {
    run_case(
        r#"(try (read-file "folder") (catch e (print (error? e))))
           (try (list-dir "data") (catch e (print (error? e))))
           (try (read-file 1) (catch e (print (error? e))))
           (try (file-exists? 1) (catch e (print (error? e))))
           (try (is-dir? 1) (catch e (print (error? e))))
           (try (is-file? 1) (catch e (print (error? e))))
           (try (list-dir 1) (catch e (print (error? e))))
           (try (delete-file 1) (catch e (print (error? e))))
           (try (sh 1) (catch e (print (error? e))))
           (print (read-file "data"))
           (try (throw "later") (catch e (print (error-value e))))"#,
        "true\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\nhello\nlater\n",
    );
}

#[test]
fn nul_io_results_are_catchable_errors() {
    run_case(
        r#"(try (read-file "nul") (catch e (print (error? e))))
           (try (sh "printf 'a\000b'") (catch e (print (error? e))))
           (try (sh "printf 'a\000b' >&2") (catch e (print (error? e))))"#,
        "true\ntrue\ntrue\n",
    );
}

#[test]
fn arithmetic_errors_are_caught_on_all_paths() {
    for expression in [
        "(+ 1 \"x\")",
        "(- \"x\")",
        "(* 1 \"x\")",
        "(/ 1 \"x\")",
        "(% 1 \"x\")",
        "(mod 1 \"x\")",
        "(+ \"x\")",
        "(* \"x\")",
    ] {
        run_case(
            &format!("(try {expression} (catch e (print (error-value e))))"),
            "Arguments must be numbers\n",
        );
    }
    for expression in [
        "(/ 1 0)",
        "(/ 1 0.0)",
        "(/ 1.0 0)",
        "(/ 1.0 -0.0)",
        "(% 1 0)",
        "(% 1 0.0)",
        "(mod 1.0 0)",
    ] {
        run_case(
            &format!("(try {expression} (catch e (print (error-value e))))"),
            "Division by zero\n",
        );
    }
}

#[test]
fn integer_overflow_is_catchable_on_all_paths() {
    for expression in [
        "(+ 9223372036854775807 1)",
        "(- -9223372036854775808 1)",
        "(* 9223372036854775807 2)",
        "(- -9223372036854775808)",
        "(/ -9223372036854775808 -1)",
        "(% -9223372036854775808 -1)",
        "(mod -9223372036854775808 -1)",
    ] {
        run_case(
            &format!("(try {expression} (catch e (print (error-value e))))"),
            "Integer overflow\n",
        );
    }
}

#[test]
fn arithmetic_evaluates_arguments_once_before_reporting_errors() {
    run_case(
        r#"(try (+ (progn (print "first") 1) "x" (progn (print "last") 2))
                (catch e (print (error-value e))))
           (try (+ (progn (print "before") 1) (throw "stop") (progn (print "never") 2))
                (catch e (print (error-value e))))
           (print (+)) (print (*)) (print (+ 2)) (print (* 3)) (print (- 4))
           (print (/ 100 2 5)) (print (+ 1 2.5))"#,
        "first\nlast\nArguments must be numbers\nbefore\nstop\n0\n1\n2\n3\n-4\n10\n3.5\n",
    );
}

#[test]
fn addition_preserves_interpreter_signed_zero_semantics() {
    run_case("(print (+ -0.0)) (print (+ -0.0 -0.0))", "0\n0\n");
}

#[test]
fn compiled_map_operations_preserve_values_and_argument_order() {
    run_case(
        r#"(let ((m (hash-map true nil nil :nil [1] :int [1.0] :float)))
             (print (contains? m true))
             (print (get m nil :absent))
             (print (get m [1] :absent))
             (print (get m [1.0] :absent))
             (print (= true true))
             (print (= {:x nil} {:x nil}))
             (print (contains? (select-keys m [true]) true))
             (print (contains? (dissoc m true) true))
             (print (contains? m true))
             (print (vals nil))
             (print (vals {:x nil}))
             (print (merge))
             (print (get (merge (progn (print "first") m)
                                (progn (print "second") nil)
                                (progn (print "third") {true :new})) true))
             (try (merge 1 (progn (print "last") {}))
                  (catch e (print (error-value e))))
             (try (dissoc m (throw "stopped") (print "never"))
                  (catch e (print (error-value e))))
             (try (vals nil (print "extra"))
                  (catch e (print (error-value e))))
             (try (contains? nil) (catch e (print (error-value e))))
             (try (select-keys {}) (catch e (print (error-value e))))
             (try (dissoc) (catch e (print (error-value e)))))"#,
        concat!(
            "true\n:nil\n:int\n:float\ntrue\ntrue\ntrue\nfalse\ntrue\n()\n(nil)\n{}\n",
            "first\nsecond\nthird\n:new\nlast\nmerge arguments must be maps or nil\n",
            "stopped\nextra\nvals requires 1 argument\ncontains? requires 2 arguments\n",
            "select-keys requires exactly 2 arguments\ndissoc requires at least 1 argument\n",
        ),
    );
}

#[test]
fn closures_see_global_updates_without_losing_shadowed_locals() {
    for mode in ["interpreter", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("globals.lisp");
        fs::write(
            &source,
            r#"(defvar v (atom 3))
               (let ((readv (lambda () (deref v))) (writev (lambda (x) (reset! v x))))
                 (reset! v 9)
                 (print (readv))
                 (writev 11)
                 (print (deref v))
                 (let* ((v 42)
                        (make (lambda () (lambda () v)))
                        (reader (make)))
                   (print (reader)))
                 (print (readv)))"#,
        )
        .unwrap();
        source_command(&source, mode, &dir)
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(5))
            .assert()
            .success()
            .stdout("9\n11\n42\n11\n")
            .stderr("");
    }
}

#[test]
fn map_names_can_be_shadowed_by_local_bindings() {
    run_case(
        r#"(print (let ((merge (lambda () 42))) (merge)))
           (print (let ((vals (lambda () 7))) (let ((f (lambda () (vals)))) (f))))
           (print (let ((map (lambda () 99))) (map (lambda (x) x) '(1))))
           (try (let ((contains? 3))
                  (contains? (progn (print "arg") {})))
                (catch e (print (error-value e))))
           (print (try (let ((merge (lambda (x) 42))) (merge)) (catch e :arity)))
           (print (try (let ((merge (lambda () 42)))
                         (merge (progn (print "extra") 0)))
                       (catch e (error-value e))))
           (print (let ((f (lambda (head &rest tail) (list head (count tail) (nil? tail)))))
                    (list (f 7) (f 7 8 9))))
           (print (try (let ((f (lambda (head &rest tail) head))) (f))
                       (catch e (error-value e))))"#,
        concat!(
            "42\n7\n(1)\narg\nValue is not a function\n:arity\nextra\n",
            "Function expects 0 arguments, got 1\n((7 0 true) (7 2 false))\n",
            "Function expects at least 1 arguments, got 0\n",
        ),
    );
}

#[test]
fn empty_list_results_remain_distinct_from_nil_map_keys() {
    run_case(
        r#"(let ((m (hash-map nil :nil (list) :list)))
             (print (get m (reverse (list))))
             (print (get m (take 0 '(1))))
             (print (get m (drop 1 '(1))))
             (print (get m (map (lambda (x) x) (list))))
             (print (get m (filter (lambda (x) false) '(1))))
             (print (get m (reverse nil)))
             (print (get m (cdr (list))))
             (print (get m (map (lambda (x) x) nil)))
             (print (get m (filter (lambda (x) true) nil)))
             (print (get m (append nil)))
             (print (get m (append)))
             (print (get (hash-map (list 1) :list [1] :vector) (append [1])))
             (dolist (x (vals {})) (print "never")))"#,
        ":list\n:list\n:list\n:list\n:list\n:nil\n:nil\n:nil\n:nil\n:list\n:list\n:list\n",
    );
}

#[test]
fn map_closure_keys_follow_body_and_environment_identity() {
    run_case(
        r#"(let ((f (lambda () 1)) (g (lambda () 1)) (h (lambda () 2)))
             (print (contains? (hash-map f 7) g))
             (print (contains? (hash-map f 7) h))
             (print (= f g)))
           (let ((make (lambda () (lambda () 1))))
             (let ((f (make)) (g (make)))
               (print (contains? (hash-map f 7) g))))
           (let ((n 1))
             (let ((f (lambda () n)) (g (lambda () n)))
               (print (contains? (hash-map f 7) g))))"#,
        "true\nfalse\nfalse\nfalse\ntrue\n",
    );
}

#[test]
fn map_lookup_compares_shared_key_subtrees_once() {
    // Compiled vectors can share children. The interpreter clones them.
    run_case_in_modes(
        r#"(loop [i 0 a 1 b 1 c 2]
             (if (< i 30)
               (recur (+ i 1) (vector a a) (vector b b) (vector c c))
               (let ((m (hash-map a 7)))
                 (print (get m b :absent))
                 (print (get m c :absent)))))"#,
        "7\n:absent\n",
        0,
        &["jit", "aot", "aot-release"],
    );
}

#[test]
fn forward_calls_use_the_declared_rest_signature() {
    for mode in ["jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("probe.lisp");
        fs::write(
            &source,
            r#"(defun caller () (list (pack 1) (pack 1 2) (pack 1 2 3)))
               (defun pack (h &rest xs) xs)
               (print (caller))"#,
        )
        .unwrap();
        let (mut command, diagnostics) = if mode == "jit" {
            let mut cmd = cargo_bin_cmd!("dlisp");
            cmd.arg("--explain-jit").arg(&source);
            (
                cmd,
                "JIT caller: compiled after retry\nJIT pack: compiled\n",
            )
        } else {
            (source_command(&source, mode, &dir), "")
        };
        command
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(5))
            .assert()
            .success()
            .stdout("(nil (2) (2 3))\n")
            .stderr(diagnostics);
    }
}

#[test]
fn aot_forward_function_values_use_the_declared_signature() {
    for mode in ["aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("probe.lisp");
        fs::write(
            &source,
            r#"(defun caller () (map inc [1 2]))
               (defun special-name () (map generate-json-lines [1 2]))
               (defun inc (x) (+ x 1))
               (defun generate-json-lines (n) (+ n 10))
               (print (caller))
               (print (special-name))"#,
        )
        .unwrap();
        source_command(&source, mode, &dir)
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(5))
            .assert()
            .success()
            .stdout("[2 3]\n[11 12]\n")
            .stderr("");
    }
}

#[test]
fn higher_order_invalid_collections_reach_catch() {
    run_case_in_modes(
        "(try (every (lambda (x) x) 42) (catch e (print (error-value e))))
         (try (some (lambda (x) x) 42) (catch e (print (error-value e))))
         (try (find (lambda (x) x) 42) (catch e (print (error-value e))))
         (try (for-each (lambda (x) x) 42) (catch e (print (error-value e))))
         (try (filter (lambda (x) x) 42) (catch e (print (error-value e))))
         (try (reduce (lambda (a x) a) 7 42) (catch e (print (error-value e))))",
        "every expects a list or vector as the second argument, got: 42\n\
         some expects a list or vector as the second argument, got: 42\n\
         find expects a list or vector as the second argument, got: 42\n\
         for-each expects a list or vector as the second argument, got: 42\n\
         filter expects a list or vector as the second argument, got: 42\n\
         reduce expects a list or vector as the third argument, got: 42\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn higher_order_empty_inputs_preserve_results_without_callbacks() {
    let mut body = String::new();
    for input in ["nil", "(list)", "[]"] {
        body.push_str(&format!(
            "(let ((xs {input}) (f (lambda (x) (throw 1))))
               (print [(every f xs) (some f xs) (find f xs) (for-each f xs)
                       (filter f xs) (reduce (lambda (a x) (throw 2)) 7 xs)]))\n"
        ));
    }
    run_case_in_modes(
        &body,
        "[true nil nil nil nil 7]\n[true nil nil nil () 7]\n[true nil nil nil [] 7]\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn higher_order_evaluation_order_and_callback_effects() {
    run_case_in_modes(
        r#"(try (reduce (progn (print "fn") (lambda (a x) (print "never")))
                        (progn (print "init") 0)
                        (progn (print "input") false))
                (print "never")
                (catch e (print (error-value e))))
           (print (every (lambda (x) (progn (print x) (< x 2))) [1 2 3]))
           (print (some (lambda (x) (progn (print x) (if (= x 2) 9 nil))) '(1 2 3)))
           (print (find (lambda (x) (progn (print x) (= x 2))) [1 2 3]))
           (try (for-each (lambda (x) (progn (print x) (if (= x 2) (throw 8) nil))) [1 2 3])
                (catch e (print (error-value e))))"#,
        "fn\ninit\ninput\nreduce expects a list or vector as the third argument, got: false\n\
         1\n2\nfalse\n1\n2\n9\n1\n2\n2\n1\n2\n8\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn map_literal_evaluates_all_pairs_once_in_source_order() {
    run_case_in_modes(
        r#"(let ((m {(progn (print "key") 1) (progn (print "first") 10)
                     (progn (print "key") 1) (progn (print "second") 20)
                     (+ 0 1) {:x (progn (print "inner") 30)}
                     1.0 40 "1" 50}))
             (print (get (get m 1) :x))
             (print (get m 1.0))
             (print (get m "1")))
           (try {(throw "key-stop") (print "never") :a (print "never")}
                (catch e (print (error-value e))))
           (try {:a (throw "value-stop") :a (print "never") (print "never") 0}
                (catch e (print (error-value e))))
           (print (= '{(print "never") [(throw 1) {:x 1}]} `{(print "never") [(throw 1) {:x 1}]}))
           (print (get {{:a 1 :b 2} 60} {:b 2 :a 1}))
           (print (json-stringify {"x" 1 "x" 2}))"#,
        "key\nfirst\nkey\nsecond\ninner\n30\n40\n50\nkey-stop\nvalue-stop\ntrue\n60\n{\"x\":2}\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn tcp_handles_and_errors_match_across_paths() {
    run_case_in_modes(
        r#"(let ((listener (tcp-listen "127.0.0.1:0")))
              (print (string-starts-with? (tcp-local-addr listener) "127.0.0.1:"))
              (try (tcp-read-line listener) (catch e (print (error? e))))
              (print (tcp-close listener))
              (try (tcp-close listener) (catch e (print (error? e))))
              (try (tcp-accept listener) (catch e (print (error? e)))))
            (try (tcp-listen "bad") (catch e (print (error? e))))
            (try (tcp-write 1) (catch e (print (error? e))))
            (try (string-byte-length 1) (catch e (print (error? e))))
            (print (string-byte-length "猫!"))"#,
        "true\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\n4\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

fn with_http_server(
    source: &Path,
    tls_files: &[&Path],
    check: impl Fn(&str, std::net::SocketAddr, &mut std::process::Child),
) {
    with_server_args(source, tls_files, &[], check)
}

fn with_server_args(
    source: &Path,
    tls_files: &[&Path],
    flags: &[&str],
    check: impl Fn(&str, std::net::SocketAddr, &mut std::process::Child),
) {
    use std::net::SocketAddr;
    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    for mode in ["jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let mut cmd = if mode == "jit" {
            let mut cmd = ProcessCommand::new(env!("CARGO_BIN_EXE_dlisp"));
            cmd.arg(source);
            cmd
        } else {
            let _ = source_command(source, mode, &dir);
            ProcessCommand::new(dir.path().join("probe"))
        };
        let mut server = Server(
            cmd.args(flags)
                // The server fixtures exercise the default process budget.
                .env_remove("DLISP_NATIVE_WORKERS")
                .arg("127.0.0.1:0")
                .args(tls_files)
                .current_dir(dir.path())
                .env("XDG_STATE_HOME", dir.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdout = server.0.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(BufReader::new(stdout).lines().next());
        });
        let addr: SocketAddr = rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap()
            .unwrap()
            .parse()
            .unwrap();
        assert!(addr.ip().is_loopback());
        check(mode, addr, &mut server.0);
    }
}

#[test]
fn http_server_handles_successive_connections() {
    use std::net::TcpStream;
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example-lisp/http_server.lisp");
    with_http_server(&source, &[], |mode, addr, _| {
        // A partial request must not block a second client.
        let mut slow = TcpStream::connect(addr).unwrap();
        slow.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        slow.write_all(b"GET / HTTP/1.1\r\n").unwrap();
        for (request, status, body) in [
            ("GET / HTTP/1.1\r\n", "400 Bad Request", "Bad Request"),
            (
                "GET /missing HTTP/1.1\r\nhost: localhost\r\nConnection: close\r\n",
                "404 Not Found",
                "Not Found",
            ),
            (
                "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n",
                "200 OK",
                "こんにちは、dlisp!",
            ),
        ] {
            let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            write!(stream, "{request}\r\n").unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            assert_eq!(response, format!("HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()),"{mode}");
        }
        slow.write_all(b"Host: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        slow.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{mode}");
        // A client may send the final empty line in a separate packet.
        // Responding early can reset the connection while it is still writing.
        let mut split = TcpStream::connect(addr).unwrap();
        split
            .set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        split
            .write_all(b"POST /echo HTTP/1.1\r\nHost: localhost\r\nExpect: 100-continue\r\n")
            .unwrap();
        let mut byte = [0];
        assert!(
            matches!(split.peek(&mut byte), Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock)),
            "{mode} replied before end of headers"
        );
        split.write_all(b"\r\n").unwrap();
        split
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reply = String::new();
        split.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 417 "), "{mode} {reply:?}");
        for (headers, status) in [
            ("", 411),
            ("Expect: 100-continue\r\n", 417),
            ("Content-Length : 0\r\n", 400),
            ("Content-Length: -1\r\n", 400),
            ("Content-Length: 2.0\r\n", 400),
            ("Content-Length: 65537\r\n", 413),
            ("Content-Length: 1\r\ncontent-length: 1\r\n", 400),
            ("Transfer-Encoding: chunked\r\nContent-Length: 0\r\n", 400),
            ("Content-Length: 4\r\n", 400),
        ] {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            write!(
                stream,
                "POST /echo HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{headers}\r\n"
            )
            .unwrap();
            stream.shutdown(std::net::Shutdown::Write).unwrap();
            let mut response = String::new();
            stream
                .read_to_string(&mut response)
                .unwrap_or_else(|err| panic!("{mode} {headers:?} {err} {response:?}"));
            assert!(
                response.starts_with(&format!("HTTP/1.1 {status} ")),
                "{mode} {headers:?} {response:?}"
            );
        }
        for body in [&b""[..], &b"\0\xff\r\nabc"[..], &[42; 65536][..]] {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = format!(
                "POST /echo HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .into_bytes();
            request.extend_from_slice(body);
            stream.write_all(&request).unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).unwrap();
            let prefix = format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());
            assert!(
                response.starts_with(prefix.as_bytes()),
                "{mode} {:?}",
                String::from_utf8_lossy(&response[..response.len().min(150)])
            );
            assert!(
                &response[prefix.len()..] == body,
                "{mode} length {}",
                body.len()
            );
        }
    });
}

#[test]
fn http_handler_errors_are_isolated_and_shutdown_stops_workers() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("custom.lisp");
    fs::write(
        &source,
        r#"
        (require "http")
        (defun main ()
          (let ((listener (tcp-listen "127.0.0.1:0")))
            (print (tcp-local-addr listener))
            (http-serve listener
              (lambda (request)
                (let ((path (get request :target)))
                  (cond
                    ((= path "/throw") (throw "oops"))
                    ((= path "/bad") (http-response 200 [256]))
                    (true (progn (tcp-close listener) (http-response 200 "bye")))))))))"#,
    )
    .unwrap();
    with_http_server(&source, &[], |mode, addr, child| {
        for (path, expected) in [
            ("/throw", "500 Internal Server Error"),
            ("/bad", "500 Internal Server Error"),
            ("/stop", "200 OK"),
        ] {
            let mut stream = std::net::TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            write!(
                stream,
                "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            assert!(
                response.starts_with(&format!("HTTP/1.1 {expected}\r\n")),
                "{mode} {response:?}"
            );
            assert_eq!(response.matches("HTTP/1.1").count(), 1);
        }
        let start = std::time::Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "{mode} {status}");
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "{mode} failed to stop"
            );
            thread::sleep(Duration::from_millis(10));
        }
    });
}

#[test]
fn closing_listener_interrupts_pending_accept() {
    for mode in ["jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("close.lisp");
        fs::write(
            &source,
            r#"
            (defun wait-client (listener started done)
              (send started true)
              (try (tcp-accept listener) (catch e (send done (error? e)))))
            (defun main ()
              (let ((listener (tcp-listen "127.0.0.1:0")) (started (chan)) (done (chan)))
                (spawn wait-client listener started done)
                (recv started)
                (sleep 50)
                (tcp-close listener)
                (print (recv done))))"#,
        )
        .unwrap();
        source_command(&source, mode, &dir)
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path())
            .timeout(Duration::from_secs(4))
            .assert()
            .success()
            .stdout("true\n");
    }
}

#[test]
fn tcp_byte_argument_errors_match_across_paths() {
    run_case_in_modes(
        r#"(try (tcp-read-bytes 0 -1) (catch e (print (error-value e))))
           (try (tcp-read-bytes 0 65537) (catch e (print (error-value e))))
           (try (tcp-write-bytes 0 [0 256]) (catch e (print (error-value e))))
           (try (tcp-write-bytes 0 [-1]) (catch e (print (error-value e))))
           (try (tcp-write-bytes 0 [1.5]) (catch e (print (error-value e))))"#,
        "tcp-read-bytes: length must be between 0 and 65536\ntcp-read-bytes: length must be between 0 and 65536\ntcp-write-bytes: invalid arguments\ntcp-write-bytes: invalid arguments\ntcp-write-bytes: invalid arguments\n",
        0, &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn http_persistent_pipeline() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example-lisp/http_server.lisp");
    with_http_server(&source, &[], |mode, addr, _| {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(b"POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: 3\r\n\r\na\0bGET / HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive, CLOSE\r\n\r\nGET / HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, concat!(
          "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 3\r\nConnection: keep-alive\r\n\r\na\0b",
          "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: 24\r\nConnection: close\r\n\r\nこんにちは、dlisp!").as_bytes(),"{mode}");
    });
}

#[test]
fn http_chunked_pipeline() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example-lisp/http_server.lisp");
    with_http_server(&source, &[], |mode, addr, _| {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(b"POST /echo HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: Chunked\r\n\r\n2;x=1\r\na\0\r\n1\r\nb\r\n0\r\nX-Trailer: ok\r\n\r\nGET /chunks HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, concat!(
          "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 3\r\nConnection: keep-alive\r\n\r\na\0b",
          "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n12\r\nこんにちは、\r\n6\r\ndlisp!\r\n0\r\n\r\n").as_bytes(),"{mode}");
        for (chunks, status) in [
            ("1\r\nx!!", 400),
            ("10001\r\n", 413),
            ("0\r\nContent-Length: 1\r\n\r\n", 400),
        ] {
            let mut stream = std::net::TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let request = format!("POST /echo HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n{chunks}GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
            stream.write_all(request.as_bytes()).unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            assert!(
                reply.starts_with(&format!("HTTP/1.1 {status} ")),
                "{mode} {reply:?}"
            );
            assert!(reply.contains("\r\nConnection: close\r\n"));
            assert_eq!(reply.matches("HTTP/1.1").count(), 1);
        }
    });
}

fn localhost_identity(dir: &TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
    let cert = dir.path().join("localhost.pem");
    let key = dir.path().join("localhost.key");
    Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-keyout",
        ])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .timeout(Duration::from_secs(15))
        .assert()
        .success();
    (cert, key)
}

#[test]
fn https_verifies_peer_and_preserves_chunk_boundaries() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = localhost_identity(&dir);
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example-lisp/http_server.lisp");
    with_http_server(&source, &[&cert, &key], |mode, addr, _| {
        verify_http2(
            addr,
            h2_client_config(&cert).with_no_client_auth(),
            mode == "jit",
        );
        let connect = |host: &str, version: &str| {
            let mut client = Command::new("openssl");
            client
                .args([
                    "s_client",
                    "-connect",
                    &addr.to_string(),
                    "-quiet",
                    "-ign_eof",
                    "-verify_return_error",
                    "-verify_hostname",
                    host,
                    "-servername",
                    "localhost",
                    "-alpn",
                    "http/1.1",
                    version,
                    "-CAfile",
                ])
                .arg(&cert)
                .timeout(Duration::from_secs(10));
            client
        };
        connect("wrong.invalid", "-tls1_3")
            .assert()
            .failure()
            .stderr(predicates::str::contains("hostname mismatch"));
        for version in ["-tls1_2", "-tls1_3"] {
            let reply = connect("localhost",version).write_stdin(
                b"POST /echo HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n\0\xffb\r\n0\r\n\r\nGET /chunks HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n".as_slice()
            ).output().unwrap();
            assert!(reply.status.success(), "{mode} {version}: {reply:?}");
            let mut expected=b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 3\r\nConnection: keep-alive\r\n\r\n\0\xffb".to_vec();
            expected.extend_from_slice("HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n12\r\nこんにちは、\r\n6\r\ndlisp!\r\n0\r\n\r\n".as_bytes());
            assert_eq!(reply.stdout, expected, "{mode} {version}");
        }
    });
}

fn h2_client_config(
    cert: &Path,
) -> tokio_rustls::rustls::ConfigBuilder<
    tokio_rustls::rustls::ClientConfig,
    tokio_rustls::rustls::client::WantsClientCert,
> {
    use tokio_rustls::rustls::{
        self,
        pki_types::{pem::PemObject, CertificateDer},
    };
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_file(cert).unwrap())
        .unwrap();
    rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
}

fn verify_http2(
    addr: std::net::SocketAddr,
    mut config: tokio_rustls::rustls::ClientConfig,
    check_idle: bool,
) {
    config.alpn_protocols = vec![b"h2".to_vec()];
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(24), async {
            let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
            let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            let tls = connector
                .connect("localhost".try_into().unwrap(), stream)
                .await
                .unwrap();
            assert_eq!(tls.get_ref().1.alpn_protocol(), Some(b"h2".as_slice()));
            let (mut client, driver) = h2::client::handshake(tls).await.unwrap();
            let connection = tokio::spawn(driver);

            let reset = http::Request::post("https://localhost/echo")
                .body(())
                .unwrap();
            let (_, mut cancelled) = client.send_request(reset, false).unwrap();
            cancelled.send_reset(h2::Reason::CANCEL);

            // The GET must complete while another stream awaits its body.
            let request = http::Request::post("https://localhost/echo")
                .body(())
                .unwrap();
            let (post, mut upload) = client.send_request(request, false).unwrap();
            let request = http::Request::get("https://localhost/chunks")
                .header("cookie", "a=1")
                .header("cookie", "b=2")
                .body(())
                .unwrap();
            let (get, _) = client.send_request(request, true).unwrap();
            let response = get.await.unwrap();
            assert_eq!(response.status(), 200);
            assert!(!response.headers().contains_key("transfer-encoding"));
            assert!(!response.headers().contains_key("connection"));
            assert_eq!(h2_body(response).await, "こんにちは、dlisp!".as_bytes());

            // Larger than the default flow-control window in both directions.
            let bytes: Vec<u8> = (0..=255).cycle().take(65536).collect();
            upload.send_data(bytes.clone().into(), true).unwrap();
            let response = post.await.unwrap();
            assert_eq!(response.status(), 200);
            assert_eq!(h2_body(response).await, bytes);

            let request = http::Request::post("https://localhost/echo")
                .body(())
                .unwrap();
            let (post, mut upload) = client.send_request(request, false).unwrap();
            upload.send_data(vec![42; 65537].into(), true).unwrap();
            assert_eq!(post.await.unwrap().status(), 413);

            assert!(client.is_extended_connect_protocol_enabled());
            let connect = |version: &str| {
                http::Request::builder()
                    .method("CONNECT")
                    .uri("https://localhost/ws")
                    .extension(h2::ext::Protocol::from_static("websocket"))
                    .header("sec-websocket-version", version)
                    .body(())
                    .unwrap()
            };
            let (bad, _) = client.send_request(connect("12"), true).unwrap();
            assert_eq!(bad.await.unwrap().status(), 400);
            let (open, mut ws) = client.send_request(connect("13"), false).unwrap();
            let response = open.await.unwrap();
            assert_eq!(response.status(), 200);
            assert!(!response.headers().contains_key("sec-websocket-accept"));
            let mut incoming = response.into_body();
            ws.send_data(vec![129, 130, 1].into(), false).unwrap();
            ws.send_data(vec![2, 3, 4, b'h' ^ 1, b'i' ^ 2].into(), false)
                .unwrap();
            let mut echo = Vec::new();
            while echo.len() < 4 {
                echo.extend_from_slice(&incoming.data().await.unwrap().unwrap());
            }
            assert_eq!(echo, b"\x81\x02hi");

            // A second stream completes without closing the tunnel.
            let req = http::Request::get("https://localhost/stream")
                .body(())
                .unwrap();
            let (get, _) = client.send_request(req, true).unwrap();
            let response = get.await.unwrap();
            assert_eq!(response.status(), 200);
            assert!(!response.headers().contains_key("transfer-encoding"));
            assert_eq!(
                h2_body(response).await,
                [b"begin".as_slice(), &[0, 255].repeat(1024), b"end"].concat()
            );
            ws.send_data(vec![136, 128, 10, 11, 12, 13].into(), true)
                .unwrap();
            let mut closed = Vec::new();
            while let Some(frame) = incoming.data().await {
                closed.extend_from_slice(&frame.unwrap());
            }
            assert_eq!(closed, b"\x88\x00");

            let mut compressed = connect("13");
            compressed
                .headers_mut()
                .insert("sec-websocket-protocol", "echo.v1".parse().unwrap());
            compressed
                .headers_mut()
                .append("sec-websocket-protocol", "echo.v2".parse().unwrap());
            compressed.headers_mut().insert(
                "sec-websocket-extensions",
                "permessage-deflate".parse().unwrap(),
            );
            let (open, mut ws) = client.send_request(compressed, false).unwrap();
            let response = open.await.unwrap();
            assert_eq!(response.headers()["sec-websocket-protocol"], "echo.v2");
            assert!(response.headers().contains_key("sec-websocket-extensions"));
            let payload = b"binary\0".repeat(200);
            ws.send_data(compressed_packet(&payload).into(), true)
                .unwrap();
            assert_compressed_reply(&h2_body(response).await, &payload);

            let mut large = connect("13");
            *large.uri_mut() = "https://localhost/ws-stream".parse().unwrap();
            let (open, mut ws) = client.send_request(large, false).unwrap();
            let response = open.await.unwrap();
            assert_eq!(response.status(), 200);
            let mut incoming = response.into_body();
            let bytes: Vec<u8> = (0..=255).cycle().take(1_048_999).collect();
            let mut frame = vec![130, 255];
            frame.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
            let mask = [1, 2, 3, 4];
            frame.extend(mask);
            frame.extend(bytes.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
            let tail = frame.split_off(4097);
            ws.send_data(frame.into(), false).unwrap();
            // A whole-message or whole-frame reader would deadlock here.
            let first = incoming.data().await.unwrap().unwrap();
            assert_eq!(first[0], 2);
            incoming
                .flow_control()
                .release_capacity(first.len())
                .unwrap();
            let mut echo = first.to_vec();
            ws.send_data(tail.into(), false).unwrap();
            ws.send_data(vec![136, 128, 1, 2, 3, 4].into(), true)
                .unwrap();
            while let Some(frame) = incoming.data().await {
                let frame = frame.unwrap();
                incoming
                    .flow_control()
                    .release_capacity(frame.len())
                    .unwrap();
                echo.extend_from_slice(&frame);
            }
            verify_fragments(&echo, &bytes);

            // Start after six idle seconds. The upload has its own deadline.
            if check_idle {
                tokio::time::sleep(Duration::from_secs(6)).await;
                let req = http::Request::post("https://localhost/echo")
                    .body(())
                    .unwrap();
                let (delayed, mut slow) = client.send_request(req, false).unwrap();
                tokio::time::sleep(Duration::from_secs(5)).await;
                slow.send_data(vec![1].into(), true).unwrap();
                assert_eq!(delayed.await.unwrap().status(), 200);
            }
            let request = http::Request::get("https://localhost/missing")
                .body(())
                .unwrap();
            let (get, _) = client.send_request(request, true).unwrap();
            assert_eq!(get.await.unwrap().status(), 404);
            connection.abort();
        })
        .await
        .expect("HTTP/2 exchange did not finish");
    });
}

fn verify_fragments(data: &[u8], expected: &[u8]) {
    use tungstenite::protocol::frame::{
        coding::{Data, OpCode},
        FrameHeader,
    };
    let mut cursor = std::io::Cursor::new(data);
    let mut offset = 0;
    loop {
        let (header, n) = FrameHeader::parse(&mut cursor).unwrap().unwrap();
        assert_eq!(
            header.opcode,
            OpCode::Data(if offset == 0 {
                Data::Binary
            } else {
                Data::Continue
            })
        );
        assert!(header.mask.is_none() && n <= 16384);
        let mut part = vec![0; n as usize];
        cursor.read_exact(&mut part).unwrap();
        assert_eq!(part, expected[offset..offset + part.len()]);
        offset += part.len();
        if header.is_final {
            break;
        }
    }
    assert_eq!(offset, expected.len());
    assert_eq!(&data[cursor.position() as usize..], b"\x88\x00");
}

async fn h2_body(response: http::Response<h2::RecvStream>) -> Vec<u8> {
    let mut body = response.into_body();
    let mut bytes = Vec::new();
    while let Some(frame) = body.data().await {
        let frame = frame.unwrap();
        bytes.extend_from_slice(&frame);
        body.flow_control().release_capacity(frame.len()).unwrap();
    }
    bytes
}

#[test]
fn https_requires_trusted_client_when_ca_configured() {
    use tokio_rustls::rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
    let dir = TempDir::new().unwrap();
    let (cert, key) = localhost_identity(&dir);
    let empty_ca = dir.path().join("empty.pem");
    fs::write(&empty_ca, "").unwrap();
    run_case_in_modes(
        &format!(
            r#"(try (tls-listen "127.0.0.1:0" "{}" "{}" "{}")
                     (catch e (print (error? e))))"#,
            cert.display(),
            key.display(),
            empty_ca.display()
        ),
        "true\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
    let ca = dir.path().join("ca.pem");
    let client_cert = dir.path().join("client.pem");
    let client_key = dir.path().join("client.key");
    for args in [
        vec![
            "-subj",
            "/CN=TestCA",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-keyout",
            "ca.key",
            "-out",
            "ca.pem",
        ],
        vec![
            "-subj",
            "/CN=TestClient",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "extendedKeyUsage=clientAuth",
            "-keyout",
            "client.key",
            "-out",
            "client.pem",
        ],
    ] {
        Command::new("openssl")
            .current_dir(dir.path())
            .args([
                "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            ])
            .args(args)
            .timeout(Duration::from_secs(15))
            .assert()
            .success();
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example-lisp/http_server.lisp");
    with_http_server(&source, &[&cert, &key, &ca], |mode, addr, _| {
        // The server's self-signed certificate is unrelated to the client CA.
        for protocol in ["http/1.1", "h2"] {
            for identity in [None, Some((&cert, &key))] {
                let mut client = Command::new("openssl");
                client
                    .args([
                        "s_client",
                        "-connect",
                        &addr.to_string(),
                        "-quiet",
                        "-ign_eof",
                        "-verify_return_error",
                        "-verify_hostname",
                        "localhost",
                        "-servername",
                        "localhost",
                        "-alpn",
                        protocol,
                        "-CAfile",
                    ])
                    .arg(&cert);
                if let Some((cert, key)) = identity {
                    client.arg("-cert").arg(cert).arg("-key").arg(key);
                }
                let result = client
                    .write_stdin("GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                    .timeout(Duration::from_secs(8))
                    .output()
                    .unwrap();
                assert!(
                    !result.status.success() && result.stdout.is_empty(),
                    "{mode} {protocol}: {result:?}"
                );
                assert!(
                    String::from_utf8_lossy(&result.stderr).contains("alert"),
                    "{mode}: {result:?}"
                );
            }
        }
        let config = h2_client_config(&cert)
            .with_client_auth_cert(
                vec![CertificateDer::from_pem_file(&client_cert).unwrap()],
                PrivateKeyDer::from_pem_file(&client_key).unwrap(),
            )
            .unwrap();
        verify_http2(addr, config, false);
        Command::new("openssl")
            .args([
                "s_client",
                "-connect",
                &addr.to_string(),
                "-quiet",
                "-ign_eof",
                "-verify_return_error",
                "-verify_hostname",
                "localhost",
                "-servername",
                "localhost",
                "-alpn",
                "http/1.1",
                "-tls1_2",
                "-CAfile",
            ])
            .arg(&cert)
            .arg("-cert")
            .arg(&client_cert)
            .arg("-key")
            .arg(&client_key)
            .write_stdin("GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .timeout(Duration::from_secs(8))
            .assert()
            .success()
            .stdout(predicates::str::starts_with("HTTP/1.1 200 OK"));
    });
    with_server_args(
        &source,
        &[&cert, &key, &ca],
        &["--http3"],
        |mode, addr, _| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(12), async {
                        let anonymous =
                            http3_endpoint(h2_client_config(&cert).with_no_client_auth());
                        // QUIC can acknowledge the server identity before the server
                        // rejects the missing client identity.
                        if let Ok(conn) = anonymous.connect(addr, "localhost").unwrap().await {
                            assert!(
                                matches!(
                                    conn.closed().await,
                                    quinn::ConnectionError::ConnectionClosed(_)
                                ),
                                "{mode}"
                            );
                        }
                        let config = h2_client_config(&cert)
                            .with_client_auth_cert(
                                vec![CertificateDer::from_pem_file(&client_cert).unwrap()],
                                PrivateKeyDer::from_pem_file(&client_key).unwrap(),
                            )
                            .unwrap();
                        let endpoint = http3_endpoint(config);
                        let conn = endpoint.connect(addr, "localhost").unwrap().await.unwrap();
                        let (mut driver, mut client) =
                            h3::client::new(h3_quinn::Connection::new(conn))
                                .await
                                .unwrap();
                        let task = tokio::spawn(async move { driver.wait_idle().await });
                        let req = http::Request::get("https://localhost/").body(()).unwrap();
                        let mut stream = client.send_request(req).await.unwrap();
                        stream.finish().await.unwrap();
                        assert_eq!(
                            stream.recv_response().await.unwrap().status(),
                            200,
                            "{mode}"
                        );
                        task.abort();
                    })
                    .await
                    .unwrap();
                });
        },
    );
}

fn http_socket(addr: std::net::SocketAddr) -> std::net::TcpStream {
    let socket = std::net::TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(6)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(6)))
        .unwrap();
    socket
}

fn verify_websocket<S: Read + Write + std::fmt::Debug>(stream: S) {
    use tungstenite::Message;
    let (mut client, resp) = tungstenite::client("ws://localhost/ws", stream).unwrap();
    assert_eq!(resp.status(), 101);
    for msg in [
        Message::text("こんにちは"),
        Message::binary(vec![0, 1, 255]),
        Message::binary(Vec::new()),
    ] {
        client.send(msg.clone()).unwrap();
        assert_eq!(client.read().unwrap(), msg);
    }
    client.send(Message::Ping(vec![42].into())).unwrap();
    assert_eq!(client.read().unwrap(), Message::Pong(vec![42].into()));
    client.close(None).unwrap();
    assert!(matches!(client.read().unwrap(), Message::Close(_)));
}

#[test]
fn http_streaming_and_websocket() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example-lisp/http_server.lisp");
    with_http_server(&source, &[], |mode, addr, _| {
        verify_websocket(http_socket(addr));
        let (mut ws, _) =
            tungstenite::client("ws://localhost/ws-stream", http_socket(addr)).unwrap();
        for message in [
            tungstenite::Message::text("猫".repeat(350000)),
            tungstenite::Message::binary(vec![255; 1_048_577]),
        ] {
            ws.send(message.clone()).unwrap();
            assert_eq!(ws.read().unwrap(), message);
        }
        ws.close(None).unwrap();
        assert!(matches!(ws.read().unwrap(), tungstenite::Message::Close(_)));
        for (headers, body, expected) in [
            ("Content-Length: 131072", vec![255; 131072], "131072"),
            (
                "Transfer-Encoding: chunked",
                [
                    &b"20000\r\n"[..],
                    &vec![0; 131072],
                    b"\r\n0\r\nX-End: true\r\n\r\n",
                ]
                .concat(),
                "131072",
            ),
            ("Content-Length: 0", vec![], "0"),
        ] {
            let mut socket = http_socket(addr);
            write!(
                socket,
                "POST /size HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n\r\n"
            )
            .unwrap();
            socket.write_all(&body).unwrap();
            socket
                .write_all(b"GET /missing HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .unwrap();
            let mut reply = String::new();
            socket.read_to_string(&mut reply).unwrap();
            assert!(
                reply.contains(&format!("\r\n\r\n{expected}HTTP/1.1 404")),
                "{mode}: {reply}"
            );
        }
        for bad in [
            "GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: bad\r\n\r\n",
            "POST /size HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx!!",
        ]{
            let mut socket=http_socket(addr);
            socket.write_all(bad.as_bytes()).unwrap();
            let mut reply=String::new();
            socket.read_to_string(&mut reply).unwrap();
            assert!(reply.starts_with("HTTP/1.1 400"),"{mode}: {reply}");
        }
    });
    let dir = TempDir::new().unwrap();
    let (cert, key) = localhost_identity(&dir);
    with_http_server(&source, &[&cert, &key], |_, addr, _| {
        use tokio_rustls::rustls;
        let mut config = h2_client_config(&cert).with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let tls =
            rustls::ClientConnection::new(config.into(), "localhost".try_into().unwrap()).unwrap();
        verify_websocket(rustls::StreamOwned::new(tls, http_socket(addr)));
    });
}

#[test]
fn http2_handlers_overlap_during_streamed_upload() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("streams.lisp");
    let (cert, key) = localhost_identity(&dir);
    fs::write(
        &source,
        r#"
    (require "http")
    (defun consume (stream ready)
      (let ((first (http-body-next stream)))
        (send ready true)
        (loop [n (count first)]
          (let ((part (http-body-next stream)))
            (if (nil? part) (if (nil? (http-body-next stream)) (http-response 200 (str n)) (throw 500))
                (recur (+ n (count part))))))))
    (defun main ()
      (let ((args (script-args)) (ready (chan)))
        (let ((listener (tls-listen (nth args 0) (nth args 1) (nth args 2))))
          (print (tcp-local-addr listener))
          (http-serve-stream listener "/upload"
            (lambda (req)
              (if (= (get req :target) "/upload")
                  (if (contains? (get req :headers) "x-stop")
                      (progn (tcp-close listener) (tcp-close (get req :body-stream)))
                      (consume (get req :body-stream) ready))
                  (cond
                    ((= (get req :target) "/fail")
                      (http-stream-response 200
                        (lambda (out)
                          (http-stream-write out "partial")
                          (recv ready)
                          (throw 500))))
                    ((= (get req :target) "/go")
                      (progn (send ready true) (http-response 200 "ok")))
                    (true (progn (recv ready) (http-response 200 "started"))))))))))
    "#,
    )
    .unwrap();
    with_http_server(&source, &[&cert, &key], |mode, addr, child| {
        let mut config = h2_client_config(&cert).with_no_client_auth();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(8), async {
                let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
                let socket = tokio::net::TcpStream::connect(addr).await.unwrap();
                let tls = connector
                    .connect("localhost".try_into().unwrap(), socket)
                    .await
                    .unwrap();
                let (mut client, driver) = h2::client::handshake(tls).await.unwrap();
                let task = tokio::spawn(driver);
                let req = http::Request::post("https://localhost/upload")
                    .body(())
                    .unwrap();
                let (post, mut upload) = client.send_request(req, false).unwrap();
                upload.send_data(vec![255].into(), false).unwrap();
                // No clock-based race: the second handler waits for the first
                // to read data, and only its reply lets the first reach EOF.
                let req = http::Request::get("https://localhost/ready")
                    .body(())
                    .unwrap();
                let (get, _) = client.send_request(req, true).unwrap();
                assert_eq!(h2_body(get.await.unwrap()).await, b"started", "{mode}");
                upload.send_data(vec![0; 262144].into(), true).unwrap();
                assert_eq!(h2_body(post.await.unwrap()).await, b"262145", "{mode}");
                let get = |path: &str| {
                    http::Request::get(format!("https://localhost/{path}"))
                        .body(())
                        .unwrap()
                };
                let (failed, _) = client.send_request(get("fail"), true).unwrap();
                let mut partial = failed.await.unwrap().into_body();
                assert_eq!(&partial.data().await.unwrap().unwrap()[..], b"partial");
                let (release, _) = client.send_request(get("go"), true).unwrap();
                assert_eq!(h2_body(release.await.unwrap()).await, b"ok");
                assert!(partial.data().await.unwrap().unwrap_err().is_reset());
                let (later, _) = client.send_request(get("go"), true).unwrap();
                assert_eq!(h2_body(later.await.unwrap()).await, b"ok");
                // A handler closing its handle early must not strand a
                // worker or prevent server shutdown.
                let req = http::Request::post("https://localhost/upload")
                    .header("x-stop", "yes")
                    .body(())
                    .unwrap();
                let (stop, _) = client.send_request(req, true).unwrap();
                assert!(stop.await.is_err());
                task.abort();
            })
            .await
            .unwrap();
        });
        drop(rt);
        let start = std::time::Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "{mode} {status}");
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "{mode} failed to stop"
            );
            thread::sleep(Duration::from_millis(10));
        }
    });
}

#[test]
fn http_stream_producer_flushes_before_return_and_aborts_on_error() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("produce.lisp");
    fs::write(
        &source,
        r#"
    (require "http")
    (defun main ()
      (let ((listener (tcp-listen (car (script-args)))) (ready (chan)))
        (print (tcp-local-addr listener))
        (http-serve listener
          (lambda (req)
            (cond
              ((= (get req :target) "/close")
                (http-stream-response 200 (lambda (out) (tcp-close out))))
              ((= (get req :target) "/finish")
                (http-stream-response 200 (lambda (out) (http-stream-write out))))
              ((= (get req :target) "/release")
                (progn (send ready true) (http-response 200 "ok")))
              ((= (get req :target) "/fail")
                (http-stream-response 200
                  (lambda (out) (http-stream-write out "first") (throw 500))))
              (true (http-stream-response 200
                (lambda (out)
                  (http-stream-write out "first")
                  (recv ready)
                  (http-stream-write out "")
                  (http-stream-write out [0 255])))))))))
    "#,
    )
    .unwrap();
    with_http_server(&source, &[], |mode, addr, _| {
        let mut stream = http_socket(addr);
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let start=b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nfirst\r\n";
        let mut prefix = vec![0; start.len()];
        stream.read_exact(&mut prefix).unwrap();
        assert_eq!(prefix, start, "{mode}");
        let mut release = http_socket(addr);
        release
            .write_all(b"GET /release HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"2\r\n\0\xff\r\n0\r\n\r\n", "{mode}");
        let mut bad = http_socket(addr);
        bad.write_all(b"GET /fail HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut truncated = Vec::new();
        bad.read_to_end(&mut truncated).unwrap();
        assert_eq!(truncated, start, "{mode}");
        let check_pipeline = || {
            let mut piped = http_socket(addr);
            piped.write_all(b"GET /finish HTTP/1.1\r\nHost: localhost\r\n\r\nGET /release HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
            let mut reply = String::new();
            piped.read_to_string(&mut reply).unwrap();
            assert_eq!(reply.matches("0\r\n\r\n").count(), 1, "{mode} {reply:?}");
            assert!(
                reply.contains("\r\n\r\n0\r\n\r\nHTTP/1.1 200 OK"),
                "{mode} {reply:?}"
            );
        };
        check_pipeline();
        let mut closed = http_socket(addr);
        closed
            .write_all(b"GET /close HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut bytes = Vec::new();
        closed.read_to_end(&mut bytes).unwrap();
        check_pipeline();
    });
}

#[test]
fn http2_legacy_loop_keeps_serving_after_extended_connect() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("legacy.lisp");
    let (cert, key) = localhost_identity(&dir);
    fs::write(
        &source,
        r#"
    (defun main ()
      (let ((args (script-args)))
        (let ((listener (tls-listen (nth args 0) (nth args 1) (nth args 2))))
          (print (tcp-local-addr listener))
          (let ((client (tcp-accept listener)))
            (http-negotiate client)
            (loop [n 0]
              (when (http2-next client)
                (http2-reply client 200 ["ok"])
                (recur (+ n 1))))))))
    "#,
    )
    .unwrap();
    with_http_server(&source, &[&cert, &key], |mode, addr, _| {
        let mut config = h2_client_config(&cert).with_no_client_auth();
        config.alpn_protocols = vec![b"h2".to_vec()];
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(6), async {
                    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
                    let tls = connector
                        .connect(
                            "localhost".try_into().unwrap(),
                            tokio::net::TcpStream::connect(addr).await.unwrap(),
                        )
                        .await
                        .unwrap();
                    let (mut client, driver) = h2::client::handshake(tls).await.unwrap();
                    let task = tokio::spawn(driver);
                    let get = || http::Request::get("https://localhost/").body(()).unwrap();
                    let (first, _) = client.send_request(get(), true).unwrap();
                    assert_eq!(h2_body(first.await.unwrap()).await, b"ok");
                    let req = http::Request::builder()
                        .method("CONNECT")
                        .uri("https://localhost/ws")
                        .extension(h2::ext::Protocol::from_static("websocket"))
                        .header("sec-websocket-version", "13")
                        .body(())
                        .unwrap();
                    let (response, _send) = client.send_request(req, false).unwrap();
                    assert_eq!(response.await.unwrap().status(), 400, "{mode}");
                    let (after, _) = client.send_request(get(), true).unwrap();
                    assert_eq!(h2_body(after.await.unwrap()).await, b"ok");
                    task.abort();
                })
                .await
                .unwrap();
            });
    });
}

fn http3_endpoint(mut config: tokio_rustls::rustls::ClientConfig) -> quinn::Endpoint {
    config.alpn_protocols = vec![b"h3".to_vec()];
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(config).unwrap();
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    let mut config = quinn::ClientConfig::new(std::sync::Arc::new(crypto));
    let mut transport = quinn::TransportConfig::default();
    transport.stream_receive_window(32768u32.into());
    config.transport_config(std::sync::Arc::new(transport));
    endpoint.set_default_client_config(config);
    endpoint
}

#[test]
fn http3_serves_parallel_requests_and_streams() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = localhost_identity(&dir);
    let source = dir.path().join("http3.lisp");
    let example = include_str!("../../example-lisp/http_server.lisp");
    fs::write(&source, example.replace("(defun route (request)", r#"
        (defun stalled (out) (http-stream-write out "first") (sleep 11500))
        (defun route (request)
          (cond
            ((= (get request :target) "/stalled") (http-stream-response 200 stalled))
            ((= (get request :target) "/large")
              (http-response 200 (loop [s "x"] (if (< (string-byte-length s) 262144) (recur (str s s)) s))))
            (true (normal-route request))))
        (defun normal-route (request)"#)).unwrap();
    with_server_args(&source, &[&cert, &key], &["--http3"], |mode, addr, _| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(25), async {
                let endpoint = http3_endpoint(h2_client_config(&cert).with_no_client_auth());
                let conn = endpoint.connect(addr, "localhost").unwrap().await.unwrap();
                let (mut driver, mut client) = h3::client::new(h3_quinn::Connection::new(conn))
                    .await
                    .unwrap();
                let task = tokio::spawn(async move { driver.wait_idle().await });
                use h3::ConnectionState;
                while !client.settings().enable_extended_connect() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let connect = |path: &str, version: &str| {
                    http::Request::builder()
                        .method("CONNECT")
                        .uri(format!("https://localhost{path}"))
                        .extension(h3::ext::Protocol::WEBSOCKET)
                        .header("sec-websocket-version", version)
                        .header("sec-websocket-protocol", "echo.v1, echo.v2")
                        .header("sec-websocket-extensions", "permessage-deflate")
                        .body(())
                        .unwrap()
                };
                let mut other = connect("/ws", "13");
                other
                    .extensions_mut()
                    .insert(h3::ext::Protocol::CONNECT_UDP);
                let mut unsupported = client.send_request(other).await.unwrap();
                unsupported.finish().await.unwrap();
                assert_eq!(unsupported.recv_response().await.unwrap().status(), 501);
                let mut bad = client.send_request(connect("/ws", "12")).await.unwrap();
                bad.finish().await.unwrap();
                assert_eq!(bad.recv_response().await.unwrap().status(), 400);
                // The peer must receive data before it finishes its send side.
                let mut plain = connect("/ws", "13");
                plain.headers_mut().remove("sec-websocket-extensions");
                let mut ws = client.send_request(plain).await.unwrap();
                assert_eq!(ws.recv_response().await.unwrap().status(), 200);
                ws.send_data(bytes::Bytes::from_static(&[
                    137,
                    129,
                    1,
                    2,
                    3,
                    4,
                    b'p' ^ 1,
                    129,
                    130,
                    5,
                    6,
                    7,
                    8,
                    b'h' ^ 5,
                    b'i' ^ 6,
                ]))
                .await
                .unwrap();
                let mut got = Vec::new();
                while got.len() < 7 {
                    use bytes::Buf;
                    let mut data = ws.recv_data().await.unwrap().unwrap();
                    got.extend_from_slice(&data.copy_to_bytes(data.remaining()));
                }
                assert_eq!(got, b"\x8a\x01p\x81\x02hi");
                ws.send_data(bytes::Bytes::from_static(&[136, 128, 1, 2, 3, 4]))
                    .await
                    .unwrap();
                ws.finish().await.unwrap();
                while ws.recv_data().await.unwrap().is_some() {}
                for path in ["/ws", "/ws-stream"] {
                    let mut ws = client.send_request(connect(path, "13")).await.unwrap();
                    let response = ws.recv_response().await.unwrap();
                    assert_eq!(response.status(), 200);
                    assert_eq!(response.headers()["sec-websocket-protocol"], "echo.v2");
                    assert!(response.headers()["sec-websocket-extensions"]
                        .to_str()
                        .unwrap()
                        .starts_with("permessage-deflate"));
                    assert!(!response.headers().contains_key("content-type"));
                    let get = http::Request::get("https://localhost/").body(()).unwrap();
                    let mut parallel = client.send_request(get).await.unwrap();
                    parallel.finish().await.unwrap();
                    assert_eq!(parallel.recv_response().await.unwrap().status(), 200);
                    let payload = vec![42; if path == "/ws" { 60000 } else { 1048999 }];
                    for part in compressed_packet(&payload).chunks(191) {
                        ws.send_data(bytes::Bytes::copy_from_slice(part))
                            .await
                            .unwrap();
                    }
                    let mut wire = Vec::new();
                    while let Some(mut data) = ws.recv_data().await.unwrap() {
                        use bytes::Buf;
                        wire.extend_from_slice(&data.copy_to_bytes(data.remaining()));
                    }
                    assert_compressed_reply(&wire, &payload);
                }
                for (name, value, size) in [
                    ("te", "gzip", 0),
                    ("content-length", "1", 0),
                    ("content-length", "65536", 65537),
                ] {
                    let req = http::Request::post("https://localhost/echo")
                        .header(name, value)
                        .body(())
                        .unwrap();
                    let mut stream = client.send_request(req).await.unwrap();
                    if size > 0 {
                        stream.send_data(vec![42; size].into()).await.unwrap();
                    }
                    stream.finish().await.unwrap();
                    let result = stream.recv_response().await;
                    assert!(
                        matches!(
                            result,
                            Err(h3::error::StreamError::RemoteTerminate {
                                code: h3::error::Code::H3_MESSAGE_ERROR,
                                ..
                            })
                        ),
                        "{mode} {name} {result:?}"
                    );
                }
                let mut upload = client
                    .send_request(
                        http::Request::post("https://localhost/size")
                            .body(())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                upload
                    .send_data(bytes::Bytes::from_static(&[42]))
                    .await
                    .unwrap();
                for (path, method, data, status, expected) in [
                    (
                        "/",
                        "GET",
                        vec![],
                        200,
                        "こんにちは、dlisp!".as_bytes().to_vec(),
                    ),
                    ("/echo", "POST", vec![0, 255, 1], 200, vec![0, 255, 1]),
                    ("/missing", "GET", vec![], 404, b"Not Found".to_vec()),
                    (
                        "/stream",
                        "GET",
                        vec![],
                        200,
                        [&b"begin"[..], &[0, 255].repeat(1024), b"end"].concat(),
                    ),
                    ("/echo", "POST", vec![42; 65537], 413, vec![]),
                ] {
                    let req = http::Request::builder()
                        .method(method)
                        .uri(format!("https://localhost{path}"))
                        .body(())
                        .unwrap();
                    let mut stream = client.send_request(req).await.unwrap();
                    if !data.is_empty() {
                        stream.send_data(data.into()).await.unwrap();
                    }
                    stream.finish().await.unwrap();
                    let response = stream.recv_response().await.unwrap();
                    assert_eq!(response.status(), status, "{mode} {path}");
                    let mut body = Vec::new();
                    while let Some(mut data) = stream.recv_data().await.unwrap() {
                        use bytes::Buf;
                        body.extend_from_slice(&data.copy_to_bytes(data.remaining()));
                    }
                    assert_eq!(body, expected, "{mode} {path}");
                }
                upload.send_data(vec![255; 131072].into()).await.unwrap();
                upload.finish().await.unwrap();
                assert_eq!(upload.recv_response().await.unwrap().status(), 200);
                let mut result = Vec::new();
                while let Some(mut data) = upload.recv_data().await.unwrap() {
                    use bytes::Buf;
                    result.extend_from_slice(&data.copy_to_bytes(data.remaining()));
                }
                assert_eq!(result, b"131073");
                if mode == "jit" {
                    let req = http::Request::get("https://localhost/stalled")
                        .body(())
                        .unwrap();
                    let mut stream = client.send_request(req).await.unwrap();
                    stream.finish().await.unwrap();
                    assert_eq!(stream.recv_response().await.unwrap().status(), 200);
                    assert!(stream.recv_data().await.unwrap().is_some());
                    // Progress on this stream must refresh its deadline,
                    // while the stalled producer on the same connection times out.
                    let req = http::Request::get("https://localhost/large")
                        .body(())
                        .unwrap();
                    let mut large = client.send_request(req).await.unwrap();
                    large.finish().await.unwrap();
                    assert_eq!(large.recv_response().await.unwrap().status(), 200);
                    let mut received = 0;
                    let mut pause = 0;
                    while let Some(data) = large.recv_data().await.unwrap() {
                        use bytes::Buf;
                        received += data.remaining();
                        if received >= pause && pause < 131072 {
                            tokio::time::sleep(Duration::from_millis(2800)).await;
                            pause += 32768;
                        }
                    }
                    assert_eq!(received, 262144);
                    assert!(
                        stream.recv_data().await.is_err(),
                        "timeout must reset partial response"
                    );
                }
                task.abort();
            })
            .await
            .unwrap();
        });
    });
}

fn compressed_packet(data: &[u8]) -> Vec<u8> {
    use flate2::{Compress, Compression, FlushCompress};
    let mut wire = Vec::with_capacity(data.len() + 128);
    Compress::new(Compression::default(), false)
        .compress_vec(data, &mut wire, FlushCompress::Sync)
        .unwrap();
    assert!(wire.ends_with(&[0, 0, 255, 255]));
    wire.truncate(wire.len() - 4);
    let mut packet = Vec::new();
    for (opcode, part) in [(0x42, &wire[..1]), (0x80, &wire[1..])] {
        packet.push(opcode);
        if part.len() < 126 {
            packet.push(128 + part.len() as u8);
        } else {
            packet.push(254);
            packet.extend_from_slice(&u16::try_from(part.len()).unwrap().to_be_bytes());
        }
        let mask = [5, 6, 7, 8];
        packet.extend(mask);
        packet.extend(part.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    }
    packet.extend([136, 128, 1, 2, 3, 4]);
    packet
}

fn assert_compressed_reply(wire: &[u8], expected: &[u8]) {
    use tungstenite::protocol::frame::{
        coding::{Data, OpCode},
        FrameHeader,
    };
    let mut input = std::io::Cursor::new(wire);
    let mut encoded = Vec::new();
    let mut first = true;
    loop {
        let (header, n) = FrameHeader::parse(&mut input).unwrap().unwrap();
        assert_eq!(header.rsv1, first);
        assert_eq!(
            header.opcode,
            OpCode::Data(if first { Data::Binary } else { Data::Continue })
        );
        first = false;
        let mut data = vec![0; n as usize];
        input.read_exact(&mut data).unwrap();
        encoded.extend(data);
        if header.is_final {
            break;
        }
    }
    assert_eq!(&wire[input.position() as usize..], b"\x88\x00");
    encoded.extend([0, 0, 255, 255, 1, 0, 0, 255, 255]);
    let mut decoded = Vec::new();
    flate2::read::DeflateDecoder::new(encoded.as_slice())
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded.len(), expected.len());
    assert!(decoded == expected);
}

#[test]
fn http_websocket_negotiates_protocol_and_deflate() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example-lisp/http_server.lisp");
    with_http_server(&source, &[], |_, addr, _| {
        for (target, proto, ext, compress) in [
            (
                "ws",
                "echo.v1\r\nSec-WebSocket-Protocol: echo.v2",
                "permessage-deflate; client_max_window_bits",
                true,
            ),
            (
                "ws-stream",
                "echo.v2",
                "permessage-deflate; server_max_window_bits=15",
                true,
            ),
            (
                "ws",
                "other",
                "permessage-deflate; server_max_window_bits=10",
                false,
            ),
        ] {
            let mut socket = http_socket(addr);
            write!(socket,"GET /{target} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: {proto}\r\nSec-WebSocket-Extensions: {ext}\r\n\r\n").unwrap();
            let mut reader = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut headers).unwrap() > 0);
            }
            let headers = headers.to_ascii_lowercase();
            assert!(headers.starts_with("http/1.1 101"), "{headers}");
            if compress {
                assert!(headers.contains("sec-websocket-protocol: echo.v2\r\n"));
                assert!(headers.contains("sec-websocket-extensions: permessage-deflate; server_no_context_takeover; client_no_context_takeover"));
                if ext.contains("server_max_window_bits=15") {
                    assert!(headers.contains("server_max_window_bits=15"));
                }
                let payload = vec![42; if target == "ws" { 60000 } else { 1_048_999 }];
                reader
                    .get_mut()
                    .write_all(&compressed_packet(&payload))
                    .unwrap();
                let mut wire = Vec::new();
                reader.read_to_end(&mut wire).unwrap();
                assert_compressed_reply(&wire, &payload);
            } else {
                assert!(!headers.contains("sec-websocket-protocol:"));
                assert!(!headers.contains("sec-websocket-extensions:"));
            }
        }
    });
}

#[test]
fn https_dual_listener_advertises_only_bound_quic_port() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = TempDir::new().unwrap();
    let (cert, key) = localhost_identity(&dir);
    // A UDP-assigned port may already be busy on TCP (including TIME_WAIT
    // from concurrent tests). Reserve both before releasing just TCP.
    let occupied = (0..32)
        .find_map(|_| {
            let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            std::net::UdpSocket::bind(tcp.local_addr().unwrap()).ok()
        })
        .expect("available TCP and UDP port");
    let addr = occupied.local_addr().unwrap();
    // A failed second bind must release the first one before the caller retries.
    run_case_in_modes(
        &format!(
            r#"
        (try (https-listen "{addr}" "{}" "{}") (catch e (print (error? e))))
        (print (tcp-close (tcp-listen "{addr}")))"#,
            cert.display(),
            key.display()
        ),
        "true\ntrue\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example-lisp/http_server.lisp");
    with_server_args(&source, &[&cert, &key], &["--dual"], |mode, addr, _| {
        let expected = format!("h3=\":{}\"", addr.port());
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(12), async {
                    let tls = |protocol: &'static [u8]| async {
                        let mut config = h2_client_config(&cert).with_no_client_auth();
                        config.alpn_protocols = vec![protocol.to_vec()];
                        let connector =
                            tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
                        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
                        connector
                            .connect("localhost".try_into().unwrap(), stream)
                            .await
                            .unwrap()
                    };
                    let mut one = tls(b"http/1.1").await;
                    let requests = concat!(
                        "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n",
                        "GET /stream HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
                    );
                    one.write_all(requests.as_bytes()).await.unwrap();
                    let mut data = vec![];
                    one.read_to_end(&mut data).await.unwrap();
                    let responses = String::from_utf8_lossy(&data);
                    assert_eq!(
                        responses
                            .matches(&format!("Alt-Svc: {expected}\r\n"))
                            .count(),
                        2,
                        "{mode}"
                    );
                    let (mut two, driver) = h2::client::handshake(tls(b"h2").await).await.unwrap();
                    let h2_task = tokio::spawn(driver);
                    let req = http::Request::post("https://localhost/echo")
                        .body(())
                        .unwrap();
                    let (resp, mut post) = two.send_request(req, false).unwrap();
                    let endpoint = http3_endpoint(h2_client_config(&cert).with_no_client_auth());
                    let conn = endpoint.connect(addr, "localhost").unwrap().await.unwrap();
                    let (mut driver, mut three) = h3::client::new(h3_quinn::Connection::new(conn))
                        .await
                        .unwrap();
                    let h3_task = tokio::spawn(async move { driver.wait_idle().await });
                    let get = http::Request::get("https://localhost/").body(()).unwrap();
                    let mut get = three.send_request(get).await.unwrap();
                    get.finish().await.unwrap();
                    let result = get.recv_response().await.unwrap();
                    assert_eq!(result.status(), 200);
                    assert!(!result.headers().contains_key("alt-svc"));
                    post.send_data(bytes::Bytes::from_static(b"live"), true)
                        .unwrap();
                    let result = resp.await.unwrap();
                    assert_eq!(result.headers()["alt-svc"], expected);
                    assert_eq!(h2_body(result).await, b"live");
                    h2_task.abort();
                    h3_task.abort();
                })
                .await
                .unwrap();
            });
    });
}

#[test]
fn https_dual_shutdown_wakes_workers_and_stops_advertising() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = localhost_identity(&dir);
    let source = dir.path().join("shutdown.lisp");
    fs::write(
        &source,
        r#"
        (require "http")
        (defun main ()
          (let ((args (script-args)))
            (let ((listener (https-listen (nth args 0) (nth args 1) (nth args 2))))
              (print (tcp-local-addr listener))
              (http-serve listener (lambda (request)
                (tcp-close listener)
                (http-response 200 "bye"))))))"#,
    )
    .unwrap();
    with_http_server(&source, &[&cert, &key], |mode, addr, child| {
        let config = h2_client_config(&cert).with_no_client_auth();
        let conn = tokio_rustls::rustls::ClientConnection::new(
            std::sync::Arc::new(config),
            "localhost".try_into().unwrap(),
        )
        .unwrap();
        let mut tls = tokio_rustls::rustls::StreamOwned::new(conn, http_socket(addr));
        tls.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        tls.read_to_string(&mut response).unwrap();
        assert!(response.ends_with("bye"), "{mode} {response}");
        assert!(
            !response.to_lowercase().contains("alt-svc:"),
            "{mode} {response}"
        );
        let start = std::time::Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "{mode} {status}");
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "{mode} failed to stop"
            );
            thread::sleep(Duration::from_millis(10));
        }
    });
}

#[path = "runtime_parity_tests/http_lifecycle.rs"]
mod http_lifecycle;

#[test]
fn collection_transforms_preserve_shape_order_and_errors() {
    run_case_in_modes(
        r#"(let ((xs [2 4]) (m {:a 5}) (base 7))
             (print (map-indexed (lambda (i x) (+ base i x)) xs))
             (print (map-indexed (lambda (i x) [i x]) '(3 4)))
             (print [(map-indexed nil nil) (map-indexed nil (list)) (map-indexed nil [])])
             (print [(map-keys nil nil) (map-vals nil nil) (map-keys nil {}) (map-vals nil {})])
             (print (count (map-keys (lambda (k) :same) {:a 1 :b 2})))
             (print (get (map-vals (lambda (x &rest rest) [x rest]) m) :a))
             (print (get (update m :a + 1 2) :a) (get m :a))
             (print (get (update nil :a (lambda (old &rest xs) [old xs]) 1 2) :a))
             (print (get (map-keys string-upper {"name" 42}) "NAME"))
             (print (reduce + 0 (map-indexed + xs)))
             (let ((+ (lambda (a b) (- a b)))) (print (get (update m :a + 3) :a))))
           (try (update (progn (print 1) 42) (progn (print 2) :key)
                        (progn (print 3) (lambda (x y) (print :never))) (print :never))
                (catch e (print (error-value e))))
           (try (update nil :x (lambda (x a b) (print :never)) (throw :stop) (print :never))
                (catch e (print (error-value e))))
           (try (map-indexed (lambda (i x) (print i) (throw x)) [10 20])
                (catch e (print (error-value e))))
           (try (map-indexed (lambda (x) x) [1]) (catch e (print (error-value e))))
           (try (map-vals 1 {:a 2}) (catch e (print (error-value e))))
           (try (map-keys (lambda (x) x) 3) (catch e (print (error-value e))))
           (try (map-vals (lambda (x) x) false) (catch e (print (error-value e))))
           (try (map-indexed (lambda (i x) x) 4) (catch e (print (error-value e))))
           (try (update {} :n (lambda () 1)) (catch e (print (error-value e))))"#,
        concat!(
            "[9 12]\n([0 3] [1 4])\n[nil () []]\n[nil nil {} {}]\n1\n[5 nil]\n8 5\n[nil (1 2)]\n42\n7\n2\n",
            "1\n2\n3\nupdate first argument must be a map or nil\n:stop\n0\n10\n",
            "Function expects 1 arguments, got 2\nValue is not a function\n",
            "map-keys expects a map as the second argument, got: 3\n",
            "map-vals expects a map as the second argument, got: false\n",
            "map-indexed expects a list or vector as the second argument, got: 4\n",
            "Function expects 0 arguments, got 1\n"
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn collection_sizes_and_zip() {
    run_case_in_modes(
        r#"(print [(count {}) (count {:k 1 :k 2 :z nil}) (count "a猫🌙") (count nil)])
           (print (try (count 42) (catch e (error-value e))))
           (print (zip [1 2 3] '(4 5) [6 nil 8]))
           (print [(zip) (zip [1]) (zip [] [1]) (zip nil [1])])
           (print (try (zip nil 2) (catch e (error-value e))))"#,
        "[0 2 3 0]\ncount: expected collection, got 42\n((1 4 6) (2 5 nil))\n[() ((1)) () ()]\nzip requires all arguments to be lists or vectors\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn stdlib_collection_pipelines_stop_once_and_preserve_nil_and_false() {
    run_stdlib_case(
        r#"(defun transform ()
             (print (keep (lambda (x) x) [nil 0 false (list) 2]))
             (print (keep-indexed (lambda (i x) (if x i nil)) '(true false true)))
             (print (remove (lambda (x) (> x 2)) [1 3 2]))
             (print (remove nil? [nil 0 false]))
             (print (keep string-trim ["  a " " b"]))
             (print (take-while number? [1 2 :stop 3]))
             (print (split-with (lambda (x) (print x) (> x 0)) [1 2 0 3]))
             (print (take-while positive? '(2 1 0 4)))
             (print (drop-while positive? [2 1 0 4]))
             (print (count-while positive? [1 2 3]))
             (print [(keep nil nil) (remove nil []) (keep-indexed nil (list)) (split-with nil nil)])
             (let ((m (zipmap [:x :y :x :z] [1 nil 3])))
               (print [(get m :x) (contains? m :y) (contains? m :z)]))
             (print (try (keep-indexed (lambda (i x) (throw i)) [1 2]) (catch e (error-value e))))
             (print (try (drop-while (lambda (x) (throw x)) [7 8]) (catch e (error-value e))))
             (print (try (take-while positive? 2) (catch e (error? e))))
             (print (try (zipmap [:a] 2) (catch e (error? e)))))
           (transform)"#,
        concat!(
            "[0 false () 2]\n(0 2)\n[1 2]\n[0 false]\n[a b]\n[1 2]\n1\n2\n0\n[[1 2] [0 3]]\n(2 1)\n[0 4]\n3\n",
            "[nil [] () [nil nil]]\n[3 true false]\n0\n7\ntrue\ntrue\n"
        ),
    );
}

#[test]
fn collection_callbacks_check_arity_and_skip_empty_inputs() {
    run_case_in_modes(
        r#"(print [(filter nil []) (reduce nil 8 []) (every nil []) (some nil []) (find nil []) (for-each nil [])])
           (print [(try (filter 0 [1]) (catch e (error? e)))
                   (try (reduce 0 1 [1]) (catch e (error? e)))
                   (try (every 0 [1]) (catch e (error? e)))
                   (try (some 0 [1]) (catch e (error? e)))
                   (try (find 0 [1]) (catch e (error? e)))
                   (try (for-each 0 [1]) (catch e (error? e)))])
           (print (try (filter (lambda () true) [1]) (catch e (error-value e))))
           (print (try (reduce (lambda (x) x) 1 [1]) (catch e (error-value e))))
           (print (map (lambda (x &rest more) [x more]) [1 2]))
           (print (reduce (lambda (x &rest more) (+ x (first more))) 0 [3 4]))"#,
        concat!(
            "[[] 8 true nil nil nil]\n[true true true true true true]\n",
            "Function expects 0 arguments, got 1\nFunction expects 1 arguments, got 2\n",
            "[[1 nil] [2 nil]]\n7\n"
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn collection_builtin_values_are_callable_and_respect_bindings() {
    run_case_in_modes(
        r#"(let ((add +) (sub -) (prod *) (join str) (pair zip) (size count))
             (print [(add) (prod) (sub 4) (sub 10 2 3) (prod 3 4 5) (add 1 2 3.5)])
             (print (join "row-" 2))
             (print (type-of size) size (size {:x 1}) (pair [1] [2]))
             (print (map count ["猫" [1 2] nil]))
             (print (map string-lower ["A" "B"]))
             (print (filter string? [1 "ok" nil]))
             (print (get (hash-map + 1 - 2) add))
             (print (try (add 9223372036854775807 1) (catch e (error-value e))))
             (print (try (sub) (catch e (error-value e))))
             (print (try (map-indexed string-upper [1]) (catch e (error-value e))))
             (print (try (update {:n 1} :n + false) (catch e (error-value e)))))"#,
        concat!(
            "[0 1 -4 5 60 6.5]\nrow-2\nfunction <native-func> 1 ((1 2))\n",
            "[1 2 0]\n[a b]\n[ok]\n1\nInteger overflow\nExpected at least one argument\n",
            "string-upper requires exactly 1 argument\nArguments must be numbers\n"
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn collection_callback_forward_definitions_override_builtins() {
    let body = r#"(defun main ()
                    (print (reduce + 2 [3 4]))
                    (print (get (map-keys string-upper {"x" 42}) :key)))
                  (defun + (x y) (* x y))
                  (defun string-upper (s) :key)"#;
    for mode in ["jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("callbacks.lisp");
        fs::write(&source, body).unwrap();
        source_command(&source, mode, &dir)
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("24\n42\n")
            .stderr("");
    }
}

#[test]
fn collection_builtin_values_survive_global_rebinding() {
    let body = r#"(defvar original +)
                  (defvar + (progn (print :never) (lambda (a b) 99)))
                  (print (reduce + 2 [3]))
                  (defun + (x y) (* x y))
                  (print [(original 2 3) (+ 2 3) (reduce + 2 [3])])"#;
    for mode in ["jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("bindings.lisp");
        fs::write(&source, body).unwrap();
        source_command(&source, mode, &dir)
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("5\n[5 6 6]\n")
            .stderr("");
    }
}

#[test]
fn collection_builtin_redefinition_takes_effect_at_definition() {
    let body = r#"(defun before () (print [(+ 2 3) (reduce + 2 [3])]))
                  (before)
                  (defun + (a b) (* a b))
                  (before)"#;
    for mode in ["jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("before.lisp");
        fs::write(&source, body).unwrap();
        source_command(&source, mode, &dir)
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("[5 5]\n[6 6]\n")
            .stderr("");
    }
}

#[test]
fn collection_callback_comparisons_raise_catchable_errors() {
    run_case_in_modes(
        r#"(print (try (map-indexed (lambda (i x) (> x 0)) [nil]) (catch e (error-value e))))
           (print (try (map-vals (lambda (x) (if (< 0 x) 1 0)) {:x false}) (catch e (error-value e))))
           (print (try (filter (lambda (x) (>= x 1)) ["x"]) (catch e (error-value e))))
           (print (try (map (lambda (x) (<= 0 x)) [[]]) (catch e (error-value e))))"#,
        &"Arguments must be numbers\n".repeat(4),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn collection_comparisons_stop_at_thrown_arguments() {
    run_case_in_modes(
        r#"(print (try (> (throw :a) (print :never)) (catch e (error-value e))))
           (print (try (map-indexed (lambda (i x) (<= i (throw x))) [7]) (catch e (error-value e))))"#,
        ":a\n7\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn agent_apply_and_sort_by() {
    run_case_in_modes(
        r#"(print [(apply + 1 [2 3]) (apply list nil) (apply vector 1 '(2 3))])
           (print (apply (lambda (a &rest more) [a more]) 1 [2 3]))
           (print (apply (progn (print :fn) +) (progn (print :first) 1) (progn (print :last) [2])))
           (print (try (apply + 3) (catch e (error-value e))))
           (print (try (apply (lambda (x) x) []) (catch e (error-value e))))
           (print (try (apply nil []) (catch e (error? e))))
           (print (try (apply + (throw :stop) (print :never)) (catch e (error-value e))))
           (print (try (apply (lambda (x) (throw x)) [42]) (catch e (error-value e))))
           (print (sort-by (lambda (x) (print x) (count x)) ["bc" "a" "xy"]))
           (print (sort-by string-lower '("Z" "b" "A")))
           (print (sort-by (lambda (x) x) [3 1.5 -1 1]))
           (print [(sort-by nil nil) (sort-by nil []) (sort-by nil (list))])
           (print (try (sort-by (lambda (x) (throw x)) [8]) (catch e (error-value e))))
           (print (try (sort-by (lambda (x) x) [1 "s"]) (catch e (error? e))))"#,
        concat!(
            "[6 () [1 2 3]]\n[1 (2 3)]\n:fn\n:first\n:last\n3\n",
            "apply requires the last argument to be a list or vector\n",
            "Function expects 1 arguments, got 0\ntrue\n:stop\n42\n",
            "bc\na\nxy\n[a bc xy]\n(A b Z)\n[-1 1 1.5 3]\n[nil [] ()]\n8\ntrue\n"
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn agent_core_tools() {
    run_stdlib_case(
        r#"(defun process ()
             (print (mapcat (lambda (x) [x [x]]) [1 2]))
             (print (mapcat (lambda (x) nil) [1]))
             (print (reduce-kv (lambda (acc k v) (+ acc v)) 1 {:a 3 :b 5}))
             (print (reduce-kv (lambda (acc i v) (+ acc (* i v))) 1 [2 3 4]))
             (print [(reduce-kv nil 9 nil) (reduce-kv nil 8 {})])
             (print (try (reduce-kv nil 0 1) (catch e (error? e))))
             (print (try (mapcat (lambda (x) 1) [1]) (catch e (error? e))))
             (print (try (reduce-kv (lambda (acc i v) (throw i)) 0 [7]) (catch e (error-value e))))
             (try (throw {:code :invalid :message "missing" :field :a})
                  (catch e (let ((d (error-data e)))
                    (print [(get d :code) (get d :message) (get (get d :value) :field)]))))
             (print (try (/ 1 0) (catch e (get (error-data e) :message)))))
           (process)"#,
        "(1 [1] 2 [2])\n()\n9\n12\n[9 8]\ntrue\ntrue\n0\n[:invalid missing :a]\nDivision by zero\n",
    );
}

#[test]
fn agent_diagnostics_keep_stdout_separate() {
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let mut cmd = program_command(
            "(print 42) (apply (lambda () (throw :broken)) nil) (print :never)",
            mode,
            &dir,
        );
        let output = cmd.env("DLISP_DIAGNOSTICS", "json").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{mode}");
        assert_eq!(output.stdout, b"42\n");
        let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(json["version"], 1);
        assert_eq!(json["diagnostics"][0]["code"], "runtime_error");
        assert_eq!(json["diagnostics"][0]["message"], ":broken");
        if mode == "interpreter" {
            assert_eq!(json["diagnostics"][0]["line"], 1);
        }
    }
}

#[test]
fn agent_apply_checks_form_arity_before_effects() {
    run_case_in_modes(
        r#"(print (try (apply (print :never)) (catch e (error-value e))))
           (print (try (apply) (catch e (error-value e))))"#,
        &"apply requires at least 2 arguments (function and a list of arguments)\n".repeat(2),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn agent_error_data_has_portable_types() {
    run_stdlib_case(
        r#"
          (defun describe-error (x) (try (throw x) (catch e (get (error-data e) :type))))
          (print [(describe-error true) (describe-error '(1 2)) (describe-error (lambda () 7))])"#,
        "[bool list function]\n",
    );
}

#[test]
fn agent_apply_propagates_reverse_type_errors() {
    run_case_in_modes(
        "(print (try (apply (lambda (x) (reverse x)) [2]) (catch e (error-value e))))",
        "reverse requires a list or vector\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn builtin_values_in_compiled_callbacks() {
    run_case_in_modes(
        r#"(print (map abs [-1 0 2]))
           (print (filter vector? [1 [2] nil]))
           (print (reduce max 0 [3 7 2]))
           (print (map first '((1 2) (3))))
           (print (sort-by string-length ["abc" "x"]))
           (print (apply / [24 3 2]))
           (print (get (apply assoc nil [:a 3 :b 7]) :b))
           (print (apply get [{:a 1} :x 99]))
           (print (apply conj [[] 1 2]))
           (print (apply format ["{}-{}" :ok 9]))
           (print (apply substring ["日本語" 1 3]))
           (print (let ((f pow)) (f 2 10)))
           (print (apply sort [[3 1 2]]))
           (print (apply not [false]))
           (print (apply < [1 2]))
           (print (get (hash-map first true) car))
           (print (try (apply take [-1 [1]]) (catch e (error? e))))
           (print (try (map last [42]) (catch e (error? e))))
           (print (try (apply / [1 0]) (catch e (error-value e))))"#,
        "[1 0 2]\n[[2]]\n7\n(1 3)\n[x abc]\n4\n7\n99\n[1 2]\n:ok-9\n本語\n1024\n[1 2 3]\ntrue\ntrue\ntrue\ntrue\ntrue\nDivision by zero\n",
        0, &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn empty_predicate_errors_are_catchable_as_values_and_calls() {
    run_case_in_modes(
        "(print (try (map empty? [1]) (catch e (error-value e))))
         (print (try (empty? 42) (catch e (error-value e))))",
        &"empty? requires a collection or string\n".repeat(2),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn builtin_values_validate_handles_and_directory_errors() {
    run_case_in_modes(
        r#"(print [(try (apply send [1 2]) (catch e :send))
                 (try (apply recv [1]) (catch e :recv))
                 (try (apply try-recv [1]) (catch e :try-recv))
                 (try (apply close [1]) (catch e :close))
                 (try (apply deref [1]) (catch e :deref))
                 (try (apply reset! [1 2]) (catch e :reset))
                 (try (apply error-value [1]) (catch e :err))
                 (try (apply set-cwd ["data"]) (catch e :cwd))])"#,
        "[:send :recv :try-recv :close :deref :reset :err :cwd]\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn builtin_callbacks_preserve_local_shadowing_and_sort_order() {
    run_case_in_modes(
        r#"(print (let ((abs abs)) (abs -3)))
           (print (map (lambda (abs) (abs -5)) [abs]))
           (print (apply sort [[2 11 "15"]]))
           (print (apply sort [[9007199254740993 9007199254740992.0]]))"#,
        "3\n[5]\n[11 15 2]\n[9007199254740992 9007199254740993]\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn extrema_preserve_singletons_and_reject_unordered_comparisons() {
    run_case_in_modes(
        r#"(print (try (min "bad") (catch e (error-value e))))
           (print (try (apply max [nil]) (catch e (error-value e))))
           (print (try (min 1 false) (catch e (error-value e))))
           (let ((nan (pow -1.0 0.5)))
             (print (try (min nan 1) (catch e (error-value e))))
             (print (try (max 1 nan) (catch e (error-value e))))
             (print (try (apply max [2 1 nan]) (catch e (error-value e))))
             (print (min nan)))
           (print [(min 7) (type-of (max 7.0)) (max 1 3 2 4)])"#,
        concat!(
            "bad\nnil\n",
            "Arguments to min must be numbers\n",
            "min cannot order NaN\nmax cannot order NaN\nmax cannot order NaN\nNaN\n",
            "[7 float 4]\n",
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn numeric_comparisons_preserve_distinct_values_on_all_paths() {
    run_case_in_modes(
        r#"(let ((i 9007199254740993) (f 9007199254740992.0))
             (print [(> i f) (< f i) (<= i f) (>= f i) (= i f) (/= f i)])
             (print [(apply min [i f]) (max f i) (= [i] [f])]))
           (print [(< 9223372036854775807 9223372036854775808.0)
                   (= 0 0.0000000000000001) (= 0.0 0.0000000000000001)])
           (let ((nan (pow -1.0 0.5)) (inf (pow 2.0 1024)))
             (print [(= inf inf) (< 1 inf) (> nan 0) (<= 0 nan) (= nan nan)]))"#,
        concat!(
            "[true true false false false true]\n",
            "[9007199254740992 9007199254740993 false]\n",
            "[true false false]\n",
            "[true true false false false]\n",
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn direct_builtin_calls_preserve_results_bindings_and_errors() {
    run_case_in_modes(
        r#"(print [(abs -3) (pow 2 10) (min 5 2 3) (max -4 -1) (sort [3 1 2])])
           (print (map (lambda (x) (abs x)) [-3 2]))
           (print (let ((abs (lambda (x) (+ x 1)))) (abs 5)))
           (print (format "{{{}}} {}" "日本" 42))
           (print (= (gensym "tmp") (gensym "tmp")))
           (print (type-of (gensym)))
           (print (try (format "{}") (catch e :caught)))
           (print (try (min) (catch e (error-value e))))
           (print (try (abs (throw :early)) (catch e (error-value e))))"#,
        "[3 1024 2 -1 [1 2 3]]\n[3 2]\n6\n{日本} 42\nfalse\nsymbol\n:caught\nmin requires at least 1 argument\n:early\n",
        0, &["interpreter","checked-jit","aot","aot-release"],
    );
}

#[cfg(unix)]
#[test]
fn direct_builtin_streams_and_exec() {
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let body = r#"(print-str "a" 1) (println "b" 2)
            (eprintln "note" 3)
            (let ((r (exec "printf" "%s" "two words")))
              (println (get r :status) (get r :stdout)))"#;
        program_command(body, mode, &dir)
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("a 1b 2\n0 two words\n")
            .stderr(if mode == "checked-jit" {
                "note 3\nJIT main: compiled\n"
            } else {
                "note 3\n"
            });
    }
}

#[test]
fn macro_expansion_of_a_function_body_is_fixed_at_definition() {
    for mode in ["checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("macro-body.lisp");
        fs::write(
            &source,
            "(defmacro bump (x) (list '+ x 1))
             (defun main () (print ((lambda (n) (bump n)) 5)))
             (defmacro bump (x) 100)
             (defmacro + (a b) 200)",
        )
        .unwrap();
        source_command(&source, mode, &dir)
            .assert()
            .success()
            .stdout("6\n")
            .stderr(if mode == "checked-jit" {
                "JIT main: compiled\n"
            } else {
                ""
            });
    }
}

#[test]
fn direct_builtin_gensym_does_not_reuse_macro_symbols() {
    for mode in ["checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("fresh.lisp");
        fs::write(
            &source,
            r#"
            (defmacro fresh () (list 'quote (gensym "tmp")))
            (defun main () (print (= (fresh) (gensym "tmp"))))"#,
        )
        .unwrap();
        source_command(&source, mode, &dir)
            .assert()
            .success()
            .stdout("false\n")
            .stderr(if mode == "checked-jit" {
                "JIT main: compiled\n"
            } else {
                ""
            });
    }
}

#[test]
fn slice_errors_are_catchable_in_direct_and_indirect_calls() {
    run_case_in_modes(
        r#"(print (try (take -1 []) (catch e (error-value e))))
           (print (try (drop false nil) (catch e (error-value e))))
           (print (try (take 0 1) (catch e (error-value e))))
           (print (try (apply drop [1 {}]) (catch e (error-value e))))
           (print (try (apply take [-1 nil]) (catch e (error-value e))))"#,
        concat!(
            "take first argument must be a non-negative integer\n",
            "drop first argument must be an integer\n",
            "take second argument must be a list or vector\n",
            "drop second argument must be a list or vector\n",
            "take first argument must be a non-negative integer\n"
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn agent_data_helpers_handle_missing_and_invalid_inputs() {
    run_stdlib_case(
        r#"(print (try (split-at -1 []) (catch e (error-value e))))
           (print (try (split-at 1 false) (catch e (error-value e))))
           (print (try (string-blank? 4) (catch e :type)))
           (print (try (string-join nil []) (catch e :separator)))
           (print [(find-index zero? nil) (some->> false (list 1)) (some->> 0 inc)])
           (print (get-in-or {:a [false]} '(:a 0) true))"#,
        "take first argument must be a non-negative integer\ntake second argument must be a list or vector\n:type\n:separator\n[nil (1 false) 1]\nfalse\n",
    );
}

#[test]
fn core_presence_macros_ignore_local_predicate_names() {
    let body = r#"(defun shadow ()
             (let ((not (lambda (x) x)) (nil? (lambda (x) x))
                   (core-binding-present? (lambda (_) false)))
               (print [(if-some [v false] v :missing)
                       (when-some (v 0) (inc v))
                       (some->> 1 inc)
                       (some->> nil inc)])))
           (shadow)"#;
    let expected = "[false 1 2 nil]\n";
    run_stdlib_case(body, expected);
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("shadow.lisp");
    fs::write(&source, format!("(require \"core\")\n{body}")).unwrap();
    let run = source_command(&source, "checked-jit", &dir)
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    assert_eq!(run.stdout, expected.as_bytes());
    let log = String::from_utf8(run.stderr).unwrap();
    assert!(
        log.lines().any(|line| line == "JIT shadow: compiled"),
        "{log}"
    );
}

#[test]
fn text_and_path_helpers_support_function_values_and_catchable_errors() {
    let body = concat!(
        "(print (= (string-lines \"a\r\n\n猫\n\") (list \"a\" \"\" \"猫\")))\n",
        "(print (= (string-split-whitespace \"  a\t　猫\n\") (list \"a\" \"猫\")))\n",
        r#"
        (print [(list? (string-lines "")) (nil? (string-lines ""))
                (count (string-split-whitespace "   "))])
        (print [(= (string-split-once "a=b=c" "=") (list "a" "b=c"))
                (= (string-split-once "abc" "") (list "" "abc"))
                (string-split-once "abc" "=")])
        (print [(= (string-strip-prefix "猫猫!" "猫") "猫!")
                (= (string-strip-suffix "abc" "abc") "")
                (string-strip-suffix "abc" "x")])
        (let ((p (apply path-join ["data" "猫.tar.gz"])))
          (print [(= (path-parent p) "data") (= (path-name p) "猫.tar.gz")
                  (= (path-stem p) "猫.tar") (= (path-extension p) "gz")
                  (path-absolute? p)]))
        (print [(= (path-parent "file") ".") (path-parent "") (path-name "..")
                (path-extension ".env") (= (path-extension "a.") "")])
        (print (= (map path-stem ["one.txt" "two.md"]) ["one" "two"]))
        (print (try (path-join) (catch e (error-value e))))
        (print (try (apply path-join ["root" 3]) (catch e (error-value e))))
        (print (try (string-strip-prefix "x") (catch e (error-value e))))
        (print (try (string-lines nil) (catch e (error-value e))))
        "#
    );
    run_case_in_modes(
        body,
        concat!(
            "true\ntrue\n[true false 0]\n[true true nil]\n[true true nil]\n",
            "[true true true true false]\n[true nil nil nil true]\ntrue\n",
            "path-join requires at least 1 argument\npath-join requires string arguments\n",
            "string-strip-prefix requires exactly 2 arguments\nstring-lines requires string arguments\n",
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[cfg(unix)]
#[test]
fn text_and_path_helpers_respect_absolute_paths_and_roots() {
    run_case_in_modes(
        r#"(print (path-join "data" "/tmp" "a" ".." "x"))
           (print [(path-absolute? "/tmp") (path-parent "/") (path-name "/")])"#,
        "/tmp/a/../x\n[true nil nil]\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn json_lines_round_trip_and_fail_before_replacing_a_file() {
    for mode in ["checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("rows"), "null\r\nfalse\r\n0").unwrap();
        fs::write(dir.path().join("empty"), "").unwrap();
        fs::write(dir.path().join("bad"), "1\n \n3").unwrap();
        let source = dir.path().join("lines.lisp");
        fs::write(&source, r#"(require "core")
            (defun main ()
              (print [(read-lines "missing") (read-json-lines "missing")
                      (list? (read-lines "empty")) (read-json-lines "empty")])
              (print (= (read-lines "rows") (list "null" "false" "0")))
              (print (write-json-lines "out" (read-json-lines "rows")))
              (print (read-json-lines "out"))
              (print (try (read-json-lines "bad")
                          (catch e (string-starts-with? (error-value e) "json-lines-parse line 2:"))))
              (print (try (write-json-lines "out" [1 2 :bad])
                          (catch e (string-starts-with? (error-value e) "json-lines-stringify line 3:")))))"#).unwrap();
        let output = source_command(&source, mode, &dir)
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        assert!(output.status.success(), "{mode}: {output:?}");
        if mode == "checked-jit" {
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .any(|line| line == "JIT main: compiled"),
                "{output:?}"
            );
        } else {
            assert!(output.stderr.is_empty(), "{output:?}");
        }
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "[nil nil true []]\ntrue\ntrue\n[nil false 0]\ntrue\ntrue\n",
            "{mode}"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("out")).unwrap(),
            "null\nfalse\n0\n"
        );
    }
}

#[test]
fn streaming_json_lines_generate_transform_filter_and_fold() {
    run_case_in_modes(
        r#"(print (generate-json-lines (lambda (i) (- i 2)) 6 "numbers"))
           (print (reduce-json-lines + 0 "numbers"))
           (print (map-json-lines abs "numbers" "numbers"))
           (let ((min 1))
             (print (filter-json-lines (lambda (x) (> x min)) "numbers" "out")))
           (print (reduce-json-lines + 0 "out"))
           (print (generate-json-lines (lambda (i) (throw :unexpected)) 0 "out"))
           (print [(reduce-json-lines + 42 "out") (= (read-file "out") "")])
           (print (try (generate-json-lines abs -1 "out") (catch e (error-value e))))
           (print (try (filter-json-lines number? nil "out") (catch e (error-value e))))
           (print (try (map-json-lines abs "missing" "out") (catch e :missing)))
           (print (= (read-file "out") ""))"#,
        concat!(
            "6\n3\n6\n3\n7\n0\n[42 true]\n",
            "generate-json-lines requires a non-negative integer count\n",
            "filter-json-lines requires a string input path\n:missing\ntrue\n"
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn streaming_json_lines_process_records_before_eof_and_do_not_publish_after_errors() {
    let body = r#"
       (print (map-json-lines (lambda (x) x) "mixed" "copy"))
       (print (filter-json-lines (lambda (x) (not (nil? x))) "mixed" "present"))
       (let ((seen (atom 0)))
         (print (try (map-json-lines
                        (lambda (x) (do (reset! seen (+ 1 (deref seen))) x))
                        "bad" "existing")
                     (catch e (string-starts-with? (error-value e) "json-lines-parse line 3:"))))
         (print (deref seen)))
       (print (try (reduce-json-lines (lambda (a x) (throw :stop)) 0 "bad")
                   (catch e (error-value e))))
       (print (try (filter-json-lines (lambda (x) (throw :no)) "mixed" "existing")
                   (catch e (error-value e))))
       (print (try (generate-json-lines (lambda (i) (if (= i 2) :bad i)) 4 "new")
                   (catch e (string-starts-with? (error-value e) "json-lines-stringify line 3:"))))
       (print (try (map-json-lines (lambda (x) x) "invalid" "invalid")
                   (catch e (error-value e))))"#;
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let wide = "猫".repeat(30000);
        fs::write(
            root.join("mixed"),
            format!("null\r\nfalse\r\n0\r\n\"{wide}\""),
        )
        .unwrap();
        fs::write(root.join("bad"), format!("\"{wide}\"\n2\n \n4\n")).unwrap();
        fs::write(root.join("existing"), b"saved").unwrap();
        fs::write(root.join("invalid"), b"1\n\xff\n").unwrap();
        let output = program_command(body, mode, &dir)
            .current_dir(root)
            .env("XDG_STATE_HOME", root.join("state"))
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        assert!(output.status.success(), "{mode}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            if mode == "checked-jit" {
                "JIT main: compiled\n"
            } else {
                ""
            }
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "4\n3\ntrue\n2\n:stop\n:no\ntrue\njson-lines-parse line 2: invalid UTF-8\n",
            "{mode}"
        );
        assert_eq!(
            fs::read_to_string(root.join("copy")).unwrap(),
            format!("null\nfalse\n0\n\"{wide}\"\n")
        );
        assert_eq!(
            fs::read_to_string(root.join("present")).unwrap(),
            format!("false\n0\n\"{wide}\"\n")
        );
        assert_eq!(fs::read(root.join("existing")).unwrap(), b"saved");
        assert_eq!(fs::read(root.join("invalid")).unwrap(), b"1\n\xff\n");
        assert!(!root.join("new").exists());
        assert!(!fs::read_dir(root).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".dlisp-write-")));
    }
}

#[test]
fn streaming_json_lines_spawn_resolves_the_callee_as_a_value() {
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("spawn.lisp");
        let body = r#"(let ((ch (chan)))
                        (spawn generate-json-lines (lambda (i) (send ch i) i) 1 "target")
                        (print (recv ch)))"#;
        let program = if mode == "interpreter" {
            body.to_string()
        } else {
            format!("(defun main () {body})")
        };
        fs::write(
            &source,
            format!("(defun generate-json-lines (f n path) (f 37))\n{program}"),
        )
        .unwrap();
        fs::write(dir.path().join("target"), b"old").unwrap();
        let output = source_command(&source, mode, &dir)
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        assert!(output.status.success(), "{mode}: {output:?}");
        assert_eq!(output.stdout, b"37\n", "{mode}");
        if mode == "checked-jit" {
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .any(|l| l == "JIT main: compiled"),
                "{output:?}"
            );
        }
        assert_eq!(
            fs::read(dir.path().join("target")).unwrap(),
            b"old",
            "{mode}"
        );
    }
}

#[test]
fn streaming_delimited_files_generate_transform_filter_and_fold() {
    for ext in ["csv", "tsv"] {
        let body = r#"
           (print (generate-EXT (lambda (i) [i false nil]) 6 "rows"))
           (print (map-EXT (lambda (row) [(+ 1 (string->number (nth row 0))) (nth row 1) (nth row 2)])
                           "rows" "rows"))
           (let ((cutoff 3))
             (print (filter-EXT (lambda (row) (> (string->number (nth row 0)) cutoff))
                                "rows" "out")))
           (print (reduce-EXT (lambda (acc row) (+ acc (string->number (nth row 0)))) 0 "out"))
           (print (generate-EXT (lambda (i) (throw :unexpected)) 0 "out"))
           (print [(reduce-EXT + 42 "out") (= (read-file "out") "")])
           (print (try (generate-EXT abs -1 "out") (catch e (error-value e))))
           (print (try (filter-EXT number? nil "out") (catch e (error-value e))))
           (print (try (map-EXT abs "missing" "out") (catch e :missing)))
           (print (= (read-file "out") ""))"#.replace("EXT", ext);
        run_case_in_modes(
            &body,
            &format!("6\n6\n3\n15\n0\n[42 true]\ngenerate-{ext} requires a non-negative integer count\nfilter-{ext} requires a string input path\n:missing\ntrue\n"),
            0,
            &["interpreter", "checked-jit", "aot", "aot-release"],
        );
    }
}

#[test]
fn streaming_delimited_records_keep_headers_report_logical_positions_and_protect_files() {
    let body = r#"
       (print (map-csv (lambda (row) row) "csv" "csv"))
       (print (filter-tsv (lambda (row) true) "tsv" "tsv"))
       (let ((seen (atom 0)))
         (print (try (map-csv (lambda (row) (do (reset! seen (+ 1 (deref seen))) row)) "bad" "saved")
                     (catch e (error-value e))))
         (print (deref seen)))
       (print (try (reduce-csv (lambda (acc row) (throw :stop)) 0 "bad")
                   (catch e (error-value e))))
       (print (try (map-tsv (lambda (row) (throw :stop)) "tsv" "saved")
                   (catch e (error-value e))))
       (print (try (filter-tsv (lambda (row) true) "invalid" "invalid")
                   (catch e (error-value e))))
       (print (try (generate-csv (lambda (i) (if (= i 1) [] [i])) 3 "new")
                   (catch e (error-value e))))
       (print (try (map-tsv (lambda (row) [(read-file "tab")]) "tsv" "saved")
                   (catch e (error-value e))))"#;
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let wide = "猫".repeat(30000);
        let row = format!("001,\"{wide},\r\n\"\"abc\"\"\",");
        fs::write(root.join("csv"), format!("\u{feff}id,text,n\r\n{row}")).unwrap();
        fs::write(
            root.join("tsv"),
            format!("id\ttext\tn\r\n002\t\"{wide}\"\t"),
        )
        .unwrap();
        fs::write(root.join("bad"), format!("{row}\n2,ok,\n3,\"unclosed\n")).unwrap();
        fs::write(root.join("tab"), b"\t").unwrap();
        fs::write(root.join("saved"), b"original").unwrap();
        fs::write(root.join("invalid"), b"x\ty\nz\t\xff").unwrap();
        let output = program_command(body, mode, &dir)
            .current_dir(root)
            .env("XDG_STATE_HOME", root.join("state"))
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        assert!(output.status.success(), "{mode}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            if mode == "checked-jit" {
                "JIT main: compiled\n"
            } else {
                ""
            }
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            concat!(
                "2\n2\ncsv read record 3: unterminated quoted field\n2\n:stop\n:stop\n",
                "tsv read record 2: invalid UTF-8\n",
                "csv write record 2: expected a non-empty vector\n",
                "tsv write record 1: field 1 contains a tab or line break\n"
            ),
            "{mode}"
        );
        assert_eq!(
            fs::read_to_string(root.join("csv")).unwrap(),
            format!("id,text,n\n{row}\n")
        );
        assert_eq!(
            fs::read_to_string(root.join("tsv")).unwrap(),
            format!("id\ttext\tn\n002\t\"{wide}\"\t\n")
        );
        assert_eq!(fs::read(root.join("saved")).unwrap(), b"original");
        assert_eq!(fs::read(root.join("invalid")).unwrap(), b"x\ty\nz\t\xff");
        assert!(!root.join("new").exists());
        assert!(!fs::read_dir(root).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".dlisp-write-")));
    }
}

#[test]
fn streaming_conversion_round_trips_tables_arrays_and_objects_across_modes() {
    let body = r#"
      (print (convert-records :csv :tsv "csv" "tsv"))
      (print (convert-records :tsv :csv "tsv" "back"))
      (print (convert-records :csv :json-lines "csv" "arrays"))
      (print (convert-records :json-lines :tsv "arrays" "back-tsv"))
      (print (convert-records :tsv :json-lines "tsv" "more-arrays"))
      (let ((f convert-records)) (print (f :jsonl :csv "more-arrays" "back-csv")))
      (print (convert-records :csv :json-lines "csv" "objects" :header))
      (print (convert-records :json-lines :tsv "objects" "named-tsv" :header))
      (print (convert-records "tsv" "jsonl" "named-tsv" "named-tsv" :header))
      (print (apply convert-records (list :json-lines :csv "named-tsv" "named-csv" :header)))
      (print (convert-records :json-lines :csv "ordered" "ordered" :header))
      (print (convert-records :csv :json-lines "multiline" "multiline"))
      (print (convert-records :json-lines :csv "multiline" "multiline"))"#;
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let csv = "z,a,b\n001,\"a,\"\"b\",\n002,猫, \n";
        let tsv = "z\ta\tb\n001\ta,\"b\t\n002\t猫\t \n";
        let arrays = "[\"z\",\"a\",\"b\"]\n[\"001\",\"a,\\\"b\",\"\"]\n[\"002\",\"猫\",\" \"]\n";
        let objects = "{\"z\":\"001\",\"a\":\"a,\\\"b\",\"b\":\"\"}\n{\"z\":\"002\",\"a\":\"猫\",\"b\":\" \"}\n";
        let wide = format!("1,\"{}\r\nabc\"\n", "猫".repeat(30000));
        fs::write(
            root.join("csv"),
            format!(
                "\u{feff}{}",
                csv.trim_end_matches('\n').replace('\n', "\r\n")
            ),
        )
        .unwrap();
        fs::write(root.join("multiline"), &wide).unwrap();
        fs::write(
            root.join("ordered"),
            "{\"z\":123456789012345678901234,\"a\":null}\r\n{\"a\":false,\"z\":1.2300}",
        )
        .unwrap();
        let out = program_command(body, mode, &dir)
            .current_dir(root)
            .env("XDG_STATE_HOME", root.join("state"))
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        assert!(out.status.success(), "{mode}: {out:?}");
        assert_eq!(
            out.stdout, b"3\n3\n3\n3\n3\n3\n2\n2\n2\n2\n2\n1\n1\n",
            "{mode}"
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            if mode == "checked-jit" {
                "JIT main: compiled\n"
            } else {
                ""
            }
        );
        for (name, expected) in [
            ("back", csv),
            ("back-csv", csv),
            ("named-csv", csv),
            ("tsv", tsv),
            ("back-tsv", tsv),
            ("arrays", arrays),
            ("more-arrays", arrays),
            ("objects", objects),
            ("named-tsv", objects),
            ("multiline", &wide),
            ("ordered", "z,a\n123456789012345678901234,\n1.2300,false\n"),
        ] {
            assert_eq!(
                fs::read_to_string(root.join(name)).unwrap(),
                expected,
                "{mode} {name}"
            );
        }
    }
}

#[test]
fn streaming_conversion_validates_arguments_and_never_publishes_partial_output() {
    let body = r#"
        (print (try (convert-records :csv :tsv) (catch e (error-value e))))
        (print (try (convert-records :xml :tsv "in" "out") (catch e (error-value e))))
        (print (try (convert-records :csv :csv "in" "out") (catch e (error-value e))))
        (print (try (convert-records :csv :tsv 1 "out") (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "in" "out" true) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "in" "out" :columns ["a"]) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "missing" "out") (catch e :missing)))
        (print (try (convert-records :jsonl :csv "bad" "out" :header) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "multiline" "new") (catch e (error-value e))))
        (print (try (convert-records :csv :jsonl "invalid" "invalid") (catch e (error-value e))))
        (print (try (convert-records :tsv :jsonl (throw :stop) (write-file "new" "bad")) (catch e (error-value e))))"#;
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::write(
            root.join("bad"),
            format!("{{\"x\":\"{}\"}}\n{{\"y\":1}}\n", "a".repeat(80000)),
        )
        .unwrap();
        fs::write(root.join("multiline"), "ok,1\n\"line\nbreak\",2").unwrap();
        fs::write(root.join("invalid"), b"x,y\n\xff").unwrap();
        fs::write(root.join("out"), b"saved").unwrap();
        let out = program_command(body, mode, &dir)
            .current_dir(root)
            .env("XDG_STATE_HOME", root.join("state"))
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        assert!(out.status.success(), "{mode}: {out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            if mode == "checked-jit" {
                "JIT main: compiled\n"
            } else {
                ""
            }
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            concat!(
                "convert-records requires at least 4 arguments\n",
                "convert-records formats must be :csv, :tsv or :json-lines\n",
                "convert-records requires different input and output formats\n",
                "convert-records requires string input and output paths\n",
                "convert-records expects :header, :columns, :rename, :filter, :cast, :transform or :compute\n",
                "convert-records named columns and :rename require :header\n",
                ":missing\njson-lines-parse line 2: object keys differ from the first record\n",
                "tsv write record 2: field 1 contains a tab or line break\n",
                "csv read record 2: invalid UTF-8\n:stop\n"
            ),
            "{mode}"
        );
        assert_eq!(fs::read(root.join("out")).unwrap(), b"saved");
        assert_eq!(fs::read(root.join("invalid")).unwrap(), b"x,y\n\xff");
        assert!(!root.join("new").exists());
        assert!(!fs::read_dir(root).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".dlisp-write-")));
    }
}

#[test]
fn streaming_conversion_projects_filters_and_renames_across_all_formats() {
    let body = r#"
      (let ((status "yes") (calls (atom 0)))
        (print (convert-records :csv :tsv "table" "tab" :header
          :rename {"name" "display"} :columns ["name" 0]
          :filter (lambda (row)
            (reset! calls (+ 1 (deref calls)))
            (= (get row "active") status))))
        (print (deref calls)))
      (let ((f convert-records))
        (print (f :tsv :jsonl "tab" "objects"
          :columns [1 0] :header :rename {"id" "key"} :filter map?)))
      (print (apply convert-records
        (list :jsonl :csv "objects" "tab" :filter
              (lambda (r) (= "001" (get r "key"))) :columns ["display"] :header)))
      (print (convert-records :jsonl :tsv "reordered" "reordered" :header
        :rename {"z" "total"} :columns [1 0] :filter (lambda (r) (= (get r "a") ""))))
      (print (convert-records :tsv :csv "reordered" "empty" :header :filter (lambda (row) 0)))
      (print (convert-records :csv :jsonl "table" "arrays" :columns [2 0]
        :filter (lambda (row) (= "yes" (nth row 1)))))
      (print (convert-records :jsonl :tsv "arrays" "vectors" :columns [1]
        :filter (lambda (row) (= "猫" (nth row 0)))))
      (print (convert-records :tsv :csv "vectors" "single" :columns [0] :filter vector?))
      (print (convert-records :csv :tsv "empty" "header" :header :rename {"total" "a" "a" "total"}
        :filter (lambda (row) (throw :unexpected))))"#;
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::write(
            root.join("table"),
            "id,active,name,extra\r\n001,yes,\"A,B\",x\r\n002,no,\"new\nline\",y\r\n003,yes,猫,z",
        )
        .unwrap();
        fs::write(
            root.join("reordered"),
            "{\"z\":0,\"a\":true}\n{\"a\":null,\"z\":1234567890123456789012}",
        )
        .unwrap();
        let out = program_command(body, mode, &dir)
            .current_dir(root)
            .env("XDG_STATE_HOME", root.join("state"))
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        assert!(out.status.success(), "{mode}: {out:?}");
        assert_eq!(out.stdout, b"2\n3\n2\n1\n1\n0\n2\n1\n1\n0\n", "{mode}");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            if mode == "checked-jit" {
                "JIT main: compiled\n"
            } else {
                ""
            }
        );
        for (name, expected) in [
            ("tab", "display\n\"A,B\"\n"),
            (
                "objects",
                "{\"key\":\"001\",\"display\":\"A,B\"}\n{\"key\":\"003\",\"display\":\"猫\"}\n",
            ),
            ("reordered", "a\ttotal\n\t1234567890123456789012\n"),
            ("empty", "a,total\n"),
            ("arrays", "[\"A,B\",\"001\"]\n[\"猫\",\"003\"]\n"),
            ("vectors", "003\n"),
            ("single", "003\n"),
            ("header", "total\ta\n"),
        ] {
            assert_eq!(
                fs::read_to_string(root.join(name)).unwrap(),
                expected,
                "{mode} {name}"
            );
        }
    }
}

#[test]
fn streaming_conversion_rejects_invalid_options_and_preserves_output_on_throw() {
    run_case_in_modes(
        r#"(generate-csv (lambda (i) (if (= i 0) ["a" "b"] [i "data"])) 4 "rows")
        (write-file "out" "saved")
        (print (try (convert-records :csv :jsonl "rows" "out" :header :columns ["a" 0]) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "rows" "out" :header :rename {"a" "b"}) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "rows" "out" :header :columns ["b"] :rename {"a" "x"}) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "rows" "out" :columns []) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "rows" "out" :filter nil) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "rows" "out" :header :header) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "rows" "out" :header :columns ["c"]) (catch e (error-value e))))
        (print (try (convert-records :csv :jsonl "rows" "out" :header :filter
                    (lambda (row) (if (= (get row "a") "3") (throw :stop) true)))
                    (catch e (error-value e))))
        (print (read-file "out"))
        (generate-csv (lambda (i) (if (= i 0) ["a" "b"] ["c"])) 2 "rows")
        (print (try (convert-records :csv :tsv "rows" "out" :columns [1] :filter (lambda (r) false))
                    (catch e (error-value e))))
        (print (read-file "out"))"#,
        concat!(
            "convert-records duplicate column 0\n",
            "convert-records record 1: duplicate output name \"b\"\n",
            "convert-records :rename column \"a\" is not selected\n",
            "convert-records :columns requires a non-empty vector\n",
            "convert-records :filter requires a function\n",
            "convert-records duplicate option :header\n",
            "convert-records record 1: unknown column \"c\"\n",
            ":stop\nsaved\n",
            "convert-records record 2: column 1 out of range for 1 fields\nsaved\n",
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn streaming_conversion_casts_transforms_and_computes_in_order() {
    run_case_in_modes(
        r#"(write-file "rows" "item,qty,price,ok
 tea ,002,2.5,true
skip,bad,bad,no
coffee,3,0.5,0
")
        (let ((extra 1))
          (print (convert-records :csv :jsonl "rows" "rows" :header
             :rename {"due" "total"} :columns ["item" "due" "qty" "ok" "note"]
             :compute "cost" (lambda (r) (* (get r "qty") (get r "price")))
             :compute "due" (lambda (r) (+ extra (get r "cost")))
             :compute "note" (lambda (r) (if (get r "ok") (get r "item") nil))
             :transform "item" string-trim :transform 0 string-upper
             :transform "qty" (lambda (n) (+ n extra))
             :cast 1 :integer :cast "price" :float :cast "ok" :boolean
             :filter (lambda (r) (/= (get r "qty") "bad")))))
        (print (read-file "rows"))
        (print (convert-records :jsonl :tsv "rows" "tab" :header
            :cast "qty" :int :compute "double" (lambda (r) (* 2 (get r "qty")))
            :columns [0 5]))
        (print (read-file "tab"))
        (let ((convert convert-records))
          (print (convert :tsv :csv "tab" "out" :header :transform 0 string-lower
               :compute "copy" (lambda (r) (get r "item")))))
        (print (read-file "out"))
        (write-file "raw" "1	02
0	03
")
        (print (apply convert-records (list :tsv :jsonl "raw" "raw"
            :cast 0 :bool :cast 1 :int :compute :append (lambda (r) (* (nth r 1) 2))
            :compute :append (lambda (r) (+ 1 (nth r 2))) :columns [3 0 1])))
        (print (read-file "raw"))
        (print (convert-records :jsonl :csv "raw" "raw" :cast 0 :integer :transform 0 (lambda (v) (+ 10 v))))
        (print (read-file "raw"))
        (print (convert-records :csv :tsv "raw" "raw" :cast 1 :boolean :compute :append (lambda (r) (nth r 1))))
        (print (read-file "raw"))"#,
        concat!(
            "2\n",
            "{\"item\":\"TEA\",\"total\":8.5,\"qty\":3,\"ok\":true,\"note\":\"TEA\"}\n",
            "{\"item\":\"COFFEE\",\"total\":3.0,\"qty\":4,\"ok\":false,\"note\":null}\n\n",
            "2\nitem\tdouble\nTEA\t6\nCOFFEE\t8\n\n",
            "2\nitem,double,copy\ntea,6,tea\ncoffee,8,coffee\n\n",
            "2\n[5,true,2]\n[7,false,3]\n\n",
            "2\n15,true,2\n17,false,3\n\n",
            "2\n15\ttrue\t2\ttrue\n17\tfalse\t3\tfalse\n\n",
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn streaming_conversion_reports_cell_errors_and_discards_partial_output() {
    run_case_in_modes(
        r#"(write-file "rows" "n
1
9223372036854775808")
        (write-file "out" "saved")
        (print (try (convert-records :csv :jsonl "rows" "out" :header :cast "n" :int) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "rows" "out" :header :cast "n" :int :cast 0 :float) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "rows" "out" :header :compute "n" count) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "rows" "out" :header :transform "n" (lambda (v) [v])) (catch e (error-value e))))
        (print (try (convert-records :csv :jsonl "rows" "out" :compute :append (lambda (r) r)) (catch e (error-value e))))
        (print (try (convert-records :csv :jsonl "rows" "out" :header :transform 0
            (lambda (v) (if (= v "1") true (throw :cell)))) (catch e (error-value e))))
        (print (try (convert-records :csv :tsv "rows" "out" :header :compute "extra"
            (lambda (r) (if (= (get r "n") "1") nil (throw :calc)))) (catch e (error-value e))))
        (print (read-file "out"))"#,
        concat!(
            "convert-records record 3: column \"n\": expected a signed 64-bit integer\n",
            "convert-records duplicate :cast column 0\n",
            "convert-records record 1: duplicate computed column \"n\"\n",
            "convert-records record 2: column \"n\": expected a string, number, boolean or nil\n",
            "convert-records record 1: column 1: expected a string, number, boolean or nil\n",
            ":cell\n:calc\nsaved\n",
        ),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn persistent_data_and_transactions_across_execution_modes() {
    let body = r#"
        (let ((a (ref {:qty 10})) (b (ref 5)) (counter (atom 0))
              (s #{1 2 2}) (v [1 2]) (xs (list 1 2)))
          (print [(= (union s #{3}) #{3 2 1}) (= (intersection s #{2 3}) #{2})
                  (= (difference s #{1}) #{2}) (count s)])
          (print [(conj v 3) v (cons 0 xs) xs])
          (print (swap! counter + 2))
          (print (dosync ((x a set-x) (y b set-y))
                    (set-x (update x :qty - 3))
                    (set-y (+ y 3))
                    [(get x :qty) y (get (set-x) :qty) (set-y)]))
          (print (try (dosync ((x a set-x) (y b set-y))
                        (set-x nil) (set-y 0) (throw :cancel))
                      (catch e (error-value e))))
          (print [(get (deref a) :qty) (deref b) (deref counter)])
          (print (try (dosync ((outer b))
                         (dosync ((inner b write-inner)) (write-inner 99))
                         (throw :invalid))
                      (catch e (error-value e))))
          (print (dosync ((x b do)) x))
          (print (dosync ((vector b write)) (write (+ vector 1)) (write))))"#;
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("stm.lisp");
        let program = if mode == "interpreter" {
            body.to_string()
        } else {
            format!("(defun main () {body})")
        };
        fs::write(&source, format!("(require \"core\")\n{program}")).unwrap();
        let output = source_command(&source, mode, &dir)
            .timeout(Duration::from_secs(15))
            .output()
            .unwrap();
        assert!(output.status.success(), "{mode}: {output:?}");
        if mode == "checked-jit" {
            let log = String::from_utf8_lossy(&output.stderr);
            for name in ["main", "transact!", "swap!"] {
                assert!(
                    log.lines().any(|s| s == format!("JIT {name}: compiled")),
                    "{log}"
                );
            }
        }
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "[true true true 2]\n[[1 2 3] [1 2] (0 1 2) (1 2)]\n2\n[10 5 7 8]\n:cancel\n[7 8 2]\nnested transactions are not supported\n8\n9\n",
            "{mode}"
        );
    }
}

#[test]
fn set_order_operations_are_catchable() {
    run_case_in_modes(
        r#"(print [(try (last #{1}) (catch e :last))
                (try (butlast #{2}) (catch e :butlast))
                (try (apply last [#{1}]) (catch e :last))
                (try (apply butlast [#{2}]) (catch e :butlast))])"#,
        "[:last :butlast :last :butlast]\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn sets_returned_by_macros_contain_data() {
    for mode in ["checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("set.lisp");
        fs::write(
            &source,
            r#"(defmacro data () (hash-set 'unbound '(throw 42)))
             (defun main () (print (= (data) (hash-set 'unbound '(throw 42)))))"#,
        )
        .unwrap();
        let out = source_command(&source, mode, &dir)
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"true\n");
        if mode == "checked-jit" {
            assert_eq!(out.stderr, b"JIT main: compiled\n");
        }
    }
}

#[test]
fn reverse_order_transfers_and_atomic_increments_survive_contention() {
    let program = r#"(require "core")
(defun worker (a b counter done)
  (dotimes (i 100)
    (dosync ((x a set-x) (y b set-y))
      (set-x (- x 1))
      (set-y (+ y 1)))
    (swap! counter inc))
  (send done true))
(defun main ()
  (let ((a (ref 100)) (b (ref 100)) (counter (atom 0)) (done (chan)))
    (spawn worker a b counter done)
    (spawn worker b a counter done)
    (recv done)
    (recv done)
    (print [(deref a) (deref b) (deref counter)])))
"#;
    for mode in ["checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("transfer.lisp");
        fs::write(&source, program).unwrap();
        let out = source_command(&source, mode, &dir)
            .timeout(Duration::from_secs(15))
            .output()
            .unwrap();
        assert!(out.status.success(), "{mode}: {out:?}");
        assert_eq!(out.stdout, b"[100 100 200]\n");
        if mode == "checked-jit" {
            let log = String::from_utf8_lossy(&out.stderr);
            for name in ["main", "worker", "transact!", "swap!"] {
                assert!(
                    log.lines().any(|s| s == format!("JIT {name}: compiled")),
                    "{log}"
                );
            }
        }
    }
}

#[path = "runtime_parity_tests/client.rs"]
mod client;

#[path = "runtime_parity_tests/channels.rs"]
mod channels;

#[path = "runtime_parity_tests/service_http.rs"]
mod service_http;

#[path = "runtime_parity_tests/jobs.rs"]
mod jobs;

#[path = "runtime_parity_tests/storage_supervision.rs"]
mod storage_supervision;

#[path = "runtime_parity_tests/cluster.rs"]
mod cluster;

#[path = "runtime_parity_tests/telemetry.rs"]
mod telemetry;

#[path = "runtime_parity_tests/catchable.rs"]
mod catchable;

#[path = "runtime_parity_tests/compiled_calls.rs"]
mod compiled_calls;

#[path = "runtime_parity_tests/control_flow.rs"]
mod control_flow;

#[test]
fn dotimes_preserves_wide_counts_and_private_counter() {
    run_case_in_modes(
        r#"(try (dotimes (i 9223372036854775807)
                  (let ((read-index (lambda () i)))
                    (print (read-index))
                    (if (= i 2) (throw "done"))
                    (let ((i "changed")) (print i))
                    (print (read-index))))
                (catch err (print (error-value err))))"#,
        "0\nchanged\n0\n1\nchanged\n1\n2\ndone\n",
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn macros_do_not_enter_jit_batches_or_become_unresolved_imports() {
    run_case_in_modes(
        "(defmacro + (a b) (defun down (n) (if (= n 0) 42 (down (- n 1)))) (down 2000))
         (defun foo (x) (+ x 1))
         (print (foo 0))
         (defvar factory (lambda () (defun inner () (magic)) (inner)))
         (defmacro magic () 7)
         (print (try (factory) (catch e :bad)))",
        "42\n:bad\n",
        0,
        &["interpreter"],
    );
}

#[test]
fn a_later_function_definition_supersedes_a_macro() {
    for mode in ["interpreter", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("redefine.lisp");
        fs::write(
            &source,
            "(defun magic () 7)
             (defmacro magic () 42)
             (print (magic))
             (defun magic (n) (if (= n 0) 9 (magic (- n 1))))
             (print (magic 1))",
        )
        .unwrap();
        source_command(&source, mode, &dir)
            .assert()
            .success()
            .stdout("42\n9\n")
            .stderr("");
    }
}
