use super::*;

const MODES: &[&str] = &["interpreter", "checked-jit", "aot", "aot-release"];

#[test]
fn system_errors_reach_catch_and_leave_execution_usable() {
    run_case_in_modes(
        r#"
        (print (try (getenv 42) (catch e (error-value e))))
        (print (try (set-cwd "missing-directory") (catch e :missing)))
        (print (try (set-cwd 1) (catch e (error-value e))))
        (print (try (setenv 1 "x") (catch e (error-value e))))
        (print (try (setenv "x" nil) (catch e (error-value e))))
        (print (try (setenv "" "x") (catch e (error-value e))))
        (print (try (apply setenv ["a=b" "x"]) (catch e (error-value e))))
        (print (try (exit nil) (catch e (error-value e))))
        (print (try (exit "no") (catch e (error-value e))))
        (print (try (apply exit [nil]) (catch e (error-value e))))
        (print (getenv "DLISP=CATCH_TEST_MISSING"))
        (print (set-cwd "folder"))
        (print (is-file? "item"))
        "#,
        concat!(
            "getenv argument must be a string\n:missing\nset-cwd argument must be a string\n",
            "setenv first argument must be a string\nsetenv second argument must be a string\n",
            "invalid environment variable name\ninvalid environment variable name\n",
            "exit argument must be an integer\nexit argument must be an integer\n",
            "exit argument must be an integer\nnil\ntrue\ntrue\n"
        ),
        0,
        MODES,
    );
}

#[test]
fn arity_errors_follow_argument_evaluation_and_zero_argument_exit_succeeds() {
    run_case_in_modes(
        r#"
        (print (try (getenv) (catch e (error-value e))))
        (print (try (setenv "x") (catch e (error-value e))))
        (print (try (set-cwd) (catch e (error-value e))))
        (print (try (cwd 1) (catch e (error-value e))))
        (print (try (args 1) (catch e (error-value e))))
        (print (try (exit 1 2) (catch e (error-value e))))
        (print (try (exit (throw :first) (print :never)) (catch e (error-value e))))
        (print (try (conj []) (catch e (error-value e))))
        (exit)
        (print :never)"#,
        concat!(
            "getenv requires exactly 1 argument (name)\n",
            "setenv requires exactly 2 arguments (name value)\n",
            "set-cwd requires exactly 1 argument (path)\n",
            "cwd requires no arguments\nargs requires no arguments\n",
            "exit requires 0 or 1 arguments (code)\n:first\nconj requires at least 2 arguments\n"
        ),
        0,
        MODES,
    );
}

#[test]
fn conj_evaluates_arguments_before_reporting_a_bad_collection() {
    run_case_in_modes(
        r#"
        (print (try (conj 42 1) (catch e (error-value e))))
        (print (try (apply conj [42 1]) (catch e (error-value e))))
        (print (try (conj 42 (print :one) (print :two)) (catch e :bad)))
        (print (try (conj 42 1 (throw :first) (print :never)) (catch e (error-value e))))
        (print (conj [1] 2 3))
        "#,
        concat!(
            "conj: expected collection, got 42\nconj: expected collection, got 42\n",
            ":one\n:two\n:bad\n:first\n[1 2 3]\n"
        ),
        0,
        MODES,
    );
}

#[cfg(unix)]
#[test]
fn non_unicode_process_arguments_are_catchable() {
    use std::os::unix::ffi::OsStrExt;
    for &mode in MODES {
        let dir = TempDir::new().unwrap();
        let mut cmd = program_command(
            "(print (try (args) (catch e (error-value e)))) (print :after)",
            mode,
            &dir,
        );
        if !mode.starts_with("aot") {
            cmd.arg("--");
        }
        cmd.arg(std::ffi::OsStr::from_bytes(b"\xff"))
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("args requires valid UTF-8 arguments\n:after\n")
            .stderr(if mode == "checked-jit" {
                "JIT main: compiled\n"
            } else {
                ""
            });
    }
}

#[test]
fn spawn_evaluation_errors_stay_in_the_caller() {
    run_case_in_modes(
        "(print (try (spawn) (catch e (error-value e))))
         (print (try (spawn (throw :callee)) (catch e (error-value e))))",
        "spawn requires a function or function call\n:callee\n",
        0,
        MODES,
    );
}

#[test]
fn spawned_call_checks_the_callee_and_arity_before_running_the_body() {
    for mode in ["checked-jit", "aot", "aot-release"] {
        for callee in [
            "42",
            "(lambda (x) (print :never))",
            "sleep 1 2",
            "count 1 2",
        ] {
            let dir = TempDir::new().unwrap();
            let out = program_command(
                &format!("(print (try (spawn {callee}) (catch e :caught))) (print :after)"),
                mode,
                &dir,
            )
            .timeout(Duration::from_secs(10))
            .output()
            .unwrap();
            assert!(out.status.success(), "{mode} {callee}: {out:?}");
            assert_eq!(out.stdout, b"nil\n:after\n");
            let stderr = String::from_utf8(out.stderr).unwrap();
            let mut lines: Vec<_> = stderr.lines().collect();
            lines.sort_unstable();
            let mut expected = vec!["Uncaught throw in spawned task"];
            if mode == "checked-jit" {
                expected.insert(0, "JIT main: compiled");
            }
            assert_eq!(lines, expected, "{mode} {callee}");
        }
    }
}

#[test]
fn uncaught_system_error_exits_one_and_skips_later_effects() {
    run_case_status("(getenv 42) (print :never)", "", 1);
}

#[test]
fn spawned_rest_parameter_receives_nil_when_no_arguments_are_supplied() {
    run_case_in_modes(
        "(spawn (lambda (&rest xs) (print xs)))",
        "nil\n",
        0,
        &["checked-jit", "aot", "aot-release"],
    );
}
