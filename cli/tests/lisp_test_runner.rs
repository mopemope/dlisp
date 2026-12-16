use assert_cmd::{cargo_bin_cmd, Command};
use predicates::prelude::*;
use std::fs;
use tempfile::TempDir;

fn cli(dir: &TempDir) -> Command {
    let mut cmd = cargo_bin_cmd!("dlisp");
    cmd.current_dir(dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"));
    cmd
}

#[test]
fn runs_only_named_tests_in_the_selected_file_on_request() {
    let dir = TempDir::new().unwrap();
    let suite = dir.path().join("suite");
    fs::create_dir(&suite).unwrap();
    fs::write(
        suite.join("helper.lisp"),
        r#"
        (defun double (x) (* 2 x))
        (deftest imported (write-file "imported" "bad"))"#,
    )
    .unwrap();
    fs::write(
        suite.join("other.lisp"),
        r#"(write-file "discovered" "bad")"#,
    )
    .unwrap();
    fs::write(
        suite.join("tests.lisp"),
        r#"
        (require "test")
        (require "./helper.lisp")
        (defun main () (write-file "main" "bad"))
        (deftest 計算 (assert-eq 6 (double 3)) (assert-eq (list) (script-args)))
        (deftest errors
          (assert-throws (throw nil))
          (assert-throws (+ 1 "bad"))
          (assert-throws missing)
          (write-file "ran" "ok"))"#,
    )
    .unwrap();
    cli(&dir)
        .args(["--check", "suite/tests.lisp"])
        .assert()
        .success()
        .stdout("")
        .stderr("");
    assert!(!dir.path().join("ran").exists());
    cli(&dir)
        .args(["--test", "suite/tests.lisp"])
        .assert()
        .success()
        .stdout("PASS 計算\nPASS errors\n2 passed, 0 failed\n")
        .stderr("");
    assert_eq!(fs::read_to_string(dir.path().join("ran")).unwrap(), "ok");
    for file in ["imported", "discovered", "main"] {
        assert!(!dir.path().join(file).exists());
    }
}

#[test]
fn reports_each_failure_and_runs_later_tests_once() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("cases"),
        r#"(deftest mismatch (assert-eq 1 (progn (print "actual") 2)) (print "never"))
(deftest absent (assert-throws (progn (print "once") false)))
(deftest boom (throw :broken))
(deftest undefined missing)
(deftest later (assert-eq [1 2] [1 2]) (assert-throws (progn (print "caught") (throw 42))))"#,
    )
    .unwrap();
    cli(&dir).args(["--test","cases"]).assert().code(1)
        .stdout("actual\nFAIL mismatch\nonce\nFAIL absent\nFAIL boom\nFAIL undefined\ncaught\nPASS later\n1 passed, 4 failed\n")
        .stderr(predicate::str::contains("expected 1, got 2"))
        .stderr(predicate::str::contains("expected an exception"))
        .stderr(predicate::str::contains(":broken"))
        .stderr(predicate::str::contains("Undefined symbol: missing"));
}

#[test]
fn distinguishes_empty_suites_setup_failures_and_usage_errors() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("empty"), "(defun main () (print 3))").unwrap();
    cli(&dir)
        .args(["--test", "empty"])
        .assert()
        .code(3)
        .stdout("No tests found\n")
        .stderr("");
    for source in ["(", "unknown", "(deftest)", "(deftest empty)"] {
        fs::write(dir.path().join("bad"), source).unwrap();
        cli(&dir)
            .args(["--test", "bad"])
            .assert()
            .code(1)
            .stderr(predicate::str::is_empty().not());
    }
    cli(&dir).args(["--test", "missing"]).assert().code(1);
    for args in [
        vec!["--test"],
        vec!["--test", "empty", "other"],
        vec!["--test", "empty", "--format", "json"],
        vec!["--check", "empty", "--test", "empty"],
        vec!["--explain-jit", "--test", "empty"],
    ] {
        cli(&dir).args(args).assert().code(2).stdout("");
    }
}

#[test]
fn test_module_is_opt_in_and_ordinary_scripts_do_not_run_test_bodies() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("normal"),
        r#"
        (try assert-eq (catch e (print :unloaded)))
        (require "test")
        (defmacro side-effect () (print "expanded") 42)
        (deftest deferred (side-effect) (print "never"))
        (print (= (script-args) (list "--test")))"#,
    )
    .unwrap();
    cli(&dir)
        .args(["normal", "--test"])
        .assert()
        .success()
        .stdout(":unloaded\ntrue\n")
        .stderr("");
    fs::write(dir.path().join("--test"), "(print 42)").unwrap();
    cli(&dir)
        .args(["--", "--test"])
        .assert()
        .success()
        .stdout("42\n");
}

#[test]
fn test_assertions_work_in_native_code() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("native.lisp"),
        r#"
        (require "test")
        (defun main ()
          (print (assert-eq [1] [1.0]))
          (try (assert-eq 1 2) (catch e (print (error-value e))))
          (try (assert-eq 1 "1") (catch e (print (error-value e))))
          (print (assert-throws (throw nil)))
          (try (assert-throws false) (catch e (print (error-value e)))))"#,
    )
    .unwrap();
    let binary = dir.path().join("native");
    cli(&dir)
        .args(["compile", "native.lisp", "-o"])
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary)
        .assert()
        .success()
        .stderr("")
        .stdout("true\nexpected 1, got 2\nexpected 1 (integer), got 1 (string)\ntrue\nexpected an exception\n");
}

#[test]
fn mismatch_distinguishes_types_with_the_same_printed_value() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("types"),
        r#"(deftest types (assert-eq 1 "1"))"#,
    )
    .unwrap();
    cli(&dir)
        .args(["--test", "types"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "expected 1 (integer), got 1 (string)",
        ));
}
