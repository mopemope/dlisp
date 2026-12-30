use assert_cmd::cargo_bin_cmd;
use std::fs;
use std::process::Output;
use std::time::Duration;
use tempfile::TempDir;

fn run(dir: &TempDir, source: &str, before: &[&str], after: &[&str]) -> Output {
    run_file(dir, "probe.lisp", source, before, after)
}

fn run_file(dir: &TempDir, file: &str, source: &str, before: &[&str], after: &[&str]) -> Output {
    fs::write(dir.path().join(file), source).unwrap();
    cargo_bin_cmd!("dlisp")
        .current_dir(dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .args(before)
        .arg(file)
        .args(after)
        .timeout(Duration::from_secs(5))
        .output()
        .unwrap()
}

#[test]
fn variadic_print_resolves_dependencies_without_panics() {
    let dir = TempDir::new().unwrap();
    for (source, expected) in [
        (r#"(defvar n 7) (defun main () (print "n=" n))"#, "n= 7\n"),
        ("(defun main () (print :fn +))", ":fn <native-func>\n"),
        (
            "(defun main () (print :fn later)) (defun later () 1)",
            ":fn <user-func>\n",
        ),
    ] {
        let output = run(&dir, source, &[], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, expected.as_bytes());
        assert!(output.stderr.is_empty(), "{output:?}");
    }
}

#[test]
fn jit_keeps_earlier_text_arguments_alive_during_conversion() {
    let dir = TempDir::new().unwrap();
    let source = format!(
        r#"(defun probe (a b c d e f g h)
              [(string-length a) (string-length b) (string-length c) (string-length d)
               (string-length e) (string-length f) (string-length g) (string-length h)])
           (let ((s "{}"))
             (dotimes (i 12) (print (probe s s s s s s s s))))"#,
        "x".repeat(65536)
    );
    let output = run(&dir, &source, &["--explain-jit"], &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stderr, b"JIT probe: compiled\n");
    let expected = "[65536 65536 65536 65536 65536 65536 65536 65536]\n".repeat(12);
    assert_eq!(output.stdout, expected.as_bytes());
}

#[test]
fn reports_final_compilation_status_in_name_order() {
    let dir = TempDir::new().unwrap();
    let source = r#"
        (defun unresolved () (missing))
        (defun unsupported () (eval '1))
        (defun unsupported-form () (eval '(+ 1 2)))
        (defun dependent () (unsupported))
        (defun map-blocked () {:a (z-missing) :b (a-missing)})
        (defun forward (x) (square x))
        (defun square (x) (* x x))
        (defun invalid () (recur))
        (defun returns-function () (list (lambda (x) (+ x 1))))
        (print (forward 7))
        (print (unsupported))
        (let ((f (first (returns-function)))) (print (f 5)))
    "#;
    let plain = run(&dir, source, &[], &[]);
    let explained = run(&dir, source, &["--explain-jit"], &[]);
    assert!(plain.status.success(), "{plain:?}");
    assert_eq!(explained.status, plain.status, "{explained:?}");
    assert_eq!(plain.stdout, b"49\n1\n6\n");
    assert_eq!(explained.stdout, plain.stdout);
    assert!(plain.stderr.is_empty(), "{plain:?}");
    assert_eq!(
        String::from_utf8(explained.stderr).unwrap(),
        concat!(
            "JIT dependent: uncompiled dependency: unsupported\n",
            "JIT forward: compiled after retry\n",
            "JIT invalid: compilation failed: recur outside loop\n",
            "JIT map-blocked: unresolved call: a-missing\n",
            "JIT returns-function: compiled\n",
            "JIT square: compiled\n",
            "JIT unresolved: unresolved call: missing\n",
            "JIT unsupported: unsupported call: eval\n",
            "JIT unsupported-form: unsupported call: eval\n",
        )
    );
}

#[test]
#[cfg(unix)]
fn exec_yields_to_local_tasks_like_other_blocking_io() {
    for (args, call) in [("", "(exec \"printf ok\")"), ("f", "(f \"printf ok\")")] {
        let dir = TempDir::new().unwrap();
        let source = format!(
            r#"
            (defun run-command ({args}) (get {call} :stdout))
            (let ((finished (chan)))
              (spawn (lambda () (send finished 1)))
              (print (run-command {}))
              (recv finished))"#,
            if args.is_empty() { "" } else { "exec" }
        );
        let output = run(&dir, &source, &["--explain-jit"], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"ok\n");
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(log.contains("JIT run-command: compiled (interpreter boundary: blocking script I/O with local tasks)"), "{log}");
    }
}

#[test]
fn direct_builtin_returns_preserve_user_closures() {
    for (expr, access) in [
        ("(sort [(lambda () 9)])", "(nth (make) 0)"),
        ("(min (lambda () 9))", "(make)"),
        ("(max (lambda () 9))", "(make)"),
    ] {
        let dir = TempDir::new().unwrap();
        let source = format!("(defun make () {expr}) (let ((f {access})) (print (f)))");
        let output = run(&dir, &source, &["--explain-jit"], &[]);
        assert!(output.status.success(), "{expr}: {output:?}");
        assert_eq!(output.stdout, b"9\n");
        assert_eq!(output.stderr, b"JIT make: compiled\n");
    }
}

#[test]
fn reports_script_io_boundary_choices_without_repeating_side_effects() {
    let dir = TempDir::new().unwrap();
    let source = r#"
        (defun save ()
          (write-file "created"
            (string-append (if (file-exists? "created") (read-file "created") "") "yes")))
        (defun read-probe () (read-line))
        (let ((finished (chan)))
          (spawn (lambda () (send finished 1)))
          (print (save))
          (recv finished))
        (defun read-line () :shadowed)
        (print (read-probe))
    "#;
    let explained = run(&dir, source, &["--explain-jit"], &[]);
    assert!(explained.status.success(), "{explained:?}");
    assert_eq!(explained.stdout, b"true\n:shadowed\n");
    assert_eq!(fs::read(dir.path().join("created")).unwrap(), b"yes");
    let stderr = String::from_utf8(explained.stderr).unwrap();
    assert!(
        stderr.contains(
            "JIT save: compiled (interpreter boundary: blocking script I/O with local tasks)\n"
        ),
        "{stderr}"
    );
    assert!(stderr.contains("JIT read-probe: compiled\n"), "{stderr}");
}

#[test]
fn changed_user_functions_relink_direct_and_transitive_jit_calls() {
    let dir = TempDir::new().unwrap();
    for replacement in ["(defun answer () (+ 1 1))", "(defun answer () 2)"] {
        let source = format!(
            "(defun outer () (print :once) (middle))
             (defun middle () (answer))
             (defun answer () 1)
             (defun local (answer) (+ answer 1))
             (print (outer))
             {replacement}
             (print [(answer) (middle) (outer) (local 5)])"
        );
        let output = run(&dir, &source, &["--explain-jit"], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b":once\n1\n:once\n[2 2 2 6]\n");
        let log = String::from_utf8(output.stderr).unwrap();
        for name in ["outer", "middle"] {
            assert!(
                log.contains(&format!("JIT {name}: compiled after retry\n")),
                "{log}"
            );
        }
        assert!(log.contains("JIT local: compiled\n"), "{log}");
        assert!(!log.contains("panicked"), "{log}");
    }
}

#[test]
fn transitive_dependencies_follow_the_callees_lexical_scope() {
    let dir = TempDir::new().unwrap();
    let source = "(defun answer () 1)
                  (defun middle () (answer))
                  (defvar saved answer)
                  (defun answer () 2)
                  (let ((answer saved))
                    (defun outer () (middle))
                    (print [(middle) (outer)]))";
    let output = run(&dir, source, &["--explain-jit"], &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"[2 2]\n");
    assert!(String::from_utf8(output.stderr)
        .unwrap()
        .contains("JIT outer: compiled (interpreter boundary: changed function bindings)"));
}

#[test]
fn preserves_script_argument_separators() {
    let dir = TempDir::new().unwrap();
    let source = "(defun main () (dolist (arg (script-args)) (print arg)))";
    let after = ["--", "--", "arg", "", "two words", "--explain-jit"];
    for (file, explicit_file) in [
        ("probe.lisp", false),
        ("probe.lisp", true),
        ("-script.lisp", true),
    ] {
        let expected_stdout = if explicit_file {
            "--\n--\narg\n\ntwo words\n--explain-jit\n"
        } else {
            "--\narg\n\ntwo words\n--explain-jit\n"
        };
        for explain in [false, true] {
            let mut before = Vec::new();
            if explain {
                before.push("--explain-jit");
            }
            if explicit_file {
                before.push("--");
            }
            let output = run_file(&dir, file, source, &before, &after);
            assert!(output.status.success(), "{before:?} {file}: {output:?}");
            assert_eq!(
                output.stdout,
                expected_stdout.as_bytes(),
                "{before:?} {file}"
            );
            let expected_stderr = if explain { "JIT main: compiled\n" } else { "" };
            assert_eq!(
                output.stderr,
                expected_stderr.as_bytes(),
                "{before:?} {file}"
            );
        }
    }
}

#[test]
fn preserves_script_arguments_and_evaluation_errors() {
    let dir = TempDir::new().unwrap();
    let source = r#"(defun main () (print (first (script-args))))"#;
    for before in [
        &[][..],
        &["--explain-jit"][..],
        &["--explain-jit", "--"][..],
    ] {
        let output = run(&dir, source, before, &["--explain-jit"]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"--explain-jit\n");
        assert_eq!(output.stderr.is_empty(), before.is_empty());
    }

    for source in [
        "(defun square (x) (* x x)) (print (square 3)) (/ 1 0) (print :never)",
        "(defun main () (print 9) (/ 1 0) (print :never))",
    ] {
        let plain = run(&dir, source, &[], &[]);
        let explained = run(&dir, source, &["--explain-jit"], &[]);
        assert_eq!(plain.status.code(), Some(1));
        assert_eq!(explained.status, plain.status, "{explained:?}");
        assert_eq!(plain.stdout, b"9\n");
        assert_eq!(explained.stdout, plain.stdout);
        let stderr = String::from_utf8(explained.stderr).unwrap();
        assert!(
            stderr.starts_with(std::str::from_utf8(&plain.stderr).unwrap()),
            "{stderr}"
        );
        assert!(
            stderr.lines().any(|line| line.starts_with("JIT ")),
            "{stderr}"
        );
    }

    let plain = run(&dir, "(unclosed", &[], &[]);
    let explained = run(&dir, "(unclosed", &["--explain-jit"], &[]);
    assert_eq!(plain.status.code(), Some(1));
    assert_eq!(explained.status, plain.status);
    assert_eq!(explained.stdout, plain.stdout);
    assert_eq!(explained.stderr, plain.stderr);
}

#[test]
fn jit_waits_for_function_values_and_reads_globals() {
    let dir = TempDir::new().unwrap();
    let source = "(defun caller () (map inc [1 2]))
                  (defun inc (x) (+ x 1))
                  (defvar n 7)
                  (defun read-n () n)
                  (print (caller))
                  (print (read-n))
                  (defvar next inc)
                  (defun alias-value () (map next [1 2]))
                  (defun alias-call () (next 2))
                  (print [(alias-value) (alias-call)])";
    let plain = run(&dir, source, &[], &[]);
    assert!(plain.status.success(), "{plain:?}");
    assert_eq!(plain.stdout, b"[2 3]\n7\n[[2 3] 3]\n");
    assert!(plain.stderr.is_empty(), "{plain:?}");
    let output = run(&dir, source, &["--explain-jit"], &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, plain.stdout);
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("JIT caller: compiled after retry\n"), "{log}");
    assert!(log.contains("JIT inc: compiled\n"), "{log}");
    for name in ["read-n", "alias-value", "alias-call"] {
        assert!(log.contains(&format!("JIT {name}: compiled\n")), "{log}");
    }
    assert!(!log.contains("panicked"), "{log}");
}

#[test]
fn stale_function_signatures_do_not_make_aliases_compilable() {
    let dir = TempDir::new().unwrap();
    for prior in ["missing", "8"] {
        let source = format!(
            "(defun inc (x) (+ x 1)) (defun next (x) {prior})
             (defun next (x) (inc x))
             (defun through-map () (map next [1 2]))
             (defun direct () (next 2))
             (print [(through-map) (direct)])"
        );
        let output = run(&dir, &source, &[], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"[[2 3] 3]\n");
        assert!(output.stderr.is_empty(), "{output:?}");
    }
}

#[test]
fn failed_definitions_do_not_block_unrelated_retries() {
    let dir = TempDir::new().unwrap();
    let source = r#"
        (defun forward (x) (square x))
        (defun invalid () (recur))
        (defun square (x) (* x x))
        (print (forward 7))
    "#;
    let explained = run(&dir, source, &["--explain-jit"], &[]);
    assert!(explained.status.success(), "{explained:?}");
    assert_eq!(explained.stdout, b"49\n");
    assert_eq!(
        String::from_utf8(explained.stderr).unwrap(),
        concat!(
            "JIT forward: compiled after retry\n",
            "JIT invalid: compilation failed: recur outside loop\n",
            "JIT square: compiled\n",
        )
    );
}

#[test]
fn reports_registered_interpreter_forms_as_unsupported() {
    let dir = TempDir::new().unwrap();
    let source = "(defun outer () (defun inner () 1)) (outer)";
    let explained = run(&dir, source, &["--explain-jit"], &[]);
    assert!(explained.status.success(), "{explained:?}");
    assert_eq!(
        explained.stderr,
        b"JIT inner: compiled\nJIT outer: unsupported call: defun\n"
    );
}

#[test]
fn reports_the_direct_error_from_a_single_retry_candidate() {
    let dir = TempDir::new().unwrap();
    let source = "(defun f () (later) (recur)) (defun later () 1)";
    let explained = run(&dir, source, &["--explain-jit"], &[]);
    assert!(explained.status.success(), "{explained:?}");
    assert_eq!(
        explained.stderr,
        b"JIT f: compilation failed: recur outside loop\nJIT later: compiled\n"
    );
}

#[test]
fn reports_jit_before_interp_and_compiled_exit() {
    let dir = TempDir::new().unwrap();
    for (source, code, expected) in [
        (
            "(defun foo () (+ 1 2)) (print :before) (exit 7) (print :never)",
            7,
            "JIT foo: compiled\n",
        ),
        (
            "(defun bye () (exit 5)) (print :before) (bye) (print :never)",
            5,
            "JIT bye: compiled\n",
        ),
        (
            concat!(
                "(defun bye () (exit 6)) (defun launch () ",
                "(let ((wait (chan))) (spawn bye) (recv wait))) ",
                "(print :before) (launch) (print :never)"
            ),
            6,
            "JIT bye: compiled\nJIT launch: compiled\n",
        ),
        (
            concat!(
                "(defun bye () (exit 6)) (defun launch () (spawn bye) (exit 6)) ",
                "(print :before) (launch) (print :never)"
            ),
            6,
            "JIT bye: compiled\nJIT launch: compiled\n",
        ),
    ] {
        let plain = run(&dir, source, &[], &[]);
        let explained = run(&dir, source, &["--explain-jit"], &[]);
        assert_eq!(plain.status.code(), Some(code), "{plain:?}");
        assert_eq!(explained.status, plain.status, "{explained:?}");
        assert_eq!(plain.stdout, b":before\n");
        assert_eq!(explained.stdout, plain.stdout);
        assert!(plain.stderr.is_empty(), "{plain:?}");
        assert_eq!(explained.stderr, expected.as_bytes(), "{source}");
    }
}

#[cfg(unix)]
#[test]
fn compiled_exit_completes_when_jit_report_stderr_is_blocked() {
    use std::io::{ErrorKind, Read, Write};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::Instant;

    let dir = TempDir::new().unwrap();
    let file = dir.path().join("probe.lisp");
    let after = dir.path().join("after");
    fs::write(
        &file,
        r#"(defun bye () (exit 6))
           (defun launch () (spawn bye))
           (print :before)
           (launch)
           (sleep 500)
           (write-file "after" "yes")"#,
    )
    .unwrap();

    // Fill a stream before spawning so the diagnostic's first write blocks
    // regardless of the system's default pipe capacity.
    let (_unread, mut stderr) = UnixStream::pair().unwrap();
    stderr.set_nonblocking(true).unwrap();
    loop {
        match stderr.write(&[0; 8192]) {
            Ok(size) => assert_ne!(size, 0),
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) => panic!("failed to fill stderr stream: {error}"),
        }
    }
    stderr.set_nonblocking(false).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_dlisp"))
        .current_dir(dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .args(["--explain-jit"])
        .arg(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::from(OwnedFd::from(stderr)))
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait().unwrap();
            panic!(
                "dlisp hung with a blocked stderr, later file exists: {}",
                after.exists()
            );
        }
        thread::sleep(Duration::from_millis(10));
    };
    let mut stdout = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .unwrap();
    assert_eq!(status.code(), Some(6));
    assert_eq!(stdout, b":before\n");
    assert!(!after.exists());
}

#[test]
fn jit_recv_yields_to_the_local_sender_through_a_forward_call() {
    let dir = TempDir::new().unwrap();
    let program = r#"
        (defun wait-for-message (ch) (print :before) (receive-one ch))
        (defun receive-one (ch) (recv ch))
        (let ((ch (chan)))
          (spawn (lambda () (send ch 42)))
          (print (wait-for-message ch)))
    "#;
    let output = run(&dir, program, &["--explain-jit"], &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b":before\n42\n");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("JIT receive-one: compiled"), "{stderr}");
    assert!(stderr.contains("JIT wait-for-message: compiled after retry (interpreter boundary: blocking recv with local tasks)"), "{stderr}");
}

#[test]
fn jit_recv_distinguishes_local_names_from_calls_in_initializers() {
    let dir = TempDir::new().unwrap();
    let program = r#"
        (defun increment (recv) (+ recv 1))
        (defun collect (&rest recv) (count recv))
        (defun through-binding (ch) (let ((quote (recv ch))) quote))
        (let ((ch (chan)))
          (spawn (lambda () (send ch 42)))
          (print (increment 10))
          (print (collect 1 2 3))
          (print (through-binding ch)))
    "#;
    let output = run(&dir, program, &["--explain-jit"], &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"11\n3\n42\n");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("JIT increment: compiled\n"), "{stderr}");
    assert!(stderr.contains("JIT collect: compiled\n"), "{stderr}");
    assert!(
        stderr.contains(
            "JIT through-binding: compiled (interpreter boundary: blocking recv with local tasks)"
        ),
        "{stderr}"
    );
}

#[test]
fn jit_recv_passed_as_a_callback_yields_before_side_effects() {
    let dir = TempDir::new().unwrap();
    for (body, callback) in [
        ("(f ch)", "recv"),
        ("(let ((r (get f :next))) (r ch))", "{:next recv}"),
        ("(let ((r (nth f 0))) (r ch))", "[recv]"),
    ] {
        let program = format!(
            "(defun wait-via (f ch) (print :once) {body})
            (let ((ch (chan))) (spawn (lambda () (send ch 42)))
                (print (wait-via {callback} ch)))"
        );
        let output = run(&dir, &program, &["--explain-jit"], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b":once\n42\n");
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(
            log.contains(
                "JIT wait-via: compiled (interpreter boundary: blocking recv with local tasks)"
            ),
            "{log}"
        );
    }
}

#[test]
fn builtin_values_including_json_return_without_a_closure_fallback() {
    let dir = TempDir::new().unwrap();
    let output = run(
        &dir,
        "(defun values () [abs json-parse json-stringify]) (print (count (values)))",
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"3\n");
    assert_eq!(output.stderr, b"JIT values: compiled\n");
}

#[test]
fn jit_receive_callback_from_a_mutable_handle_does_not_block_local_peers() {
    for (read, init) in [
        ("(deref handle)", "(atom recv)"),
        (
            "(try-recv handle)",
            "(let ((box (chan))) (send box recv) box)",
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let program = format!(
            "(defun wait-via (handle ch) (let ((f {read})) (f ch)))
            (let ((ch (chan)) (handle {init})) (spawn (lambda () (send ch 42)))
                (print (wait-via handle ch)))"
        );
        let output = run(&dir, &program, &["--explain-jit"], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"42\n");
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(log.contains("JIT wait-via: compiled (interpreter boundary: mutable callback source with local tasks)"),"{log}");
    }
}

#[test]
fn indirect_atom_readers_yield_to_local_senders() {
    let dir = TempDir::new().unwrap();
    let output = run(
        &dir,
        r#"(defun reader (cell) (lambda (ch) ((deref cell) ch)))
           (defun read-via (cell ch) ((deref cell) ch))
           (defun invoke (f ch) (f ch))
           (defun forward (f cell ch) (f cell ch))
           (let* ((cell (atom recv)) (read (reader cell)) (ch (chan)))
             (spawn (lambda () (send ch 42)))
             (print (invoke read ch))
             (spawn (lambda () (send ch 43)))
             (print (forward read-via cell ch)))"#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"42\n43\n");
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.lines().any(|line| line == "JIT reader: compiled"),
        "{log}"
    );
    for name in ["invoke", "forward"] {
        assert!(log.contains(&format!("JIT {name}: compiled (interpreter boundary: mutable callback source with local tasks)")), "{log}");
    }
}

#[test]
fn atom_writers_cannot_retain_evaluator_callbacks() {
    let dir = TempDir::new().unwrap();
    let output = run(
        &dir,
        r#"(defun writer (cell)
             (lambda (x) (reset! cell x) (deref cell)))
           (defvar cell (atom nil))
           (defvar write (writer cell))
           (defun via (x) (write x))
           (defun callback () 1)
           (defvar helper (lambda () (+ 100 5)))
           (defun from-global (w) (w helper))
           (defun from-body (ws) ((nth ws 0) (lambda () 1)))
           (defun from-args (w f) (w f))
           (defun make-f () (lambda () (+ 100 5)))
           (defun indirect (op) (lambda (a x) ((deref op) a x)))
           (defvar store (indirect (atom reset!)))
           (print [(try (write callback) (catch e :failed))
                   (try (via callback) (catch e :failed))
                   (try (from-global write) (catch e :failed))
                   (try (from-body [write]) (catch e :failed))
                   (try (from-args write (make-f)) (catch e :failed))
                   (try (store cell callback) (catch e :failed))
                   (nil? (deref cell))])"#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"[:failed :failed :failed :failed :failed :failed true]\n"
    );
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.lines().any(|line| line == "JIT writer: compiled"),
        "{log}"
    );
}

#[test]
fn deref_cannot_turn_a_callback_adapter_into_an_atom_writer() {
    for definition in [
        "(defvar store (lambda (op cell x) ((deref op) cell x)))",
        r#"(require "core") (defun store (op cell x) ((deref op) cell x))"#,
    ] {
        let dir = TempDir::new().unwrap();
        let program = format!(
            "{definition}
             (defvar cell (atom nil))
             (defun via (f op cell) (f op cell (lambda () (+ 100 5))))
             (print (try (via store (atom reset!) cell) (catch e :failed)))
             (print (nil? (deref cell)))"
        );
        let output = run(&dir, &program, &["--explain-jit"], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b":failed\ntrue\n", "{definition}");
    }
}

#[test]
fn atom_factories_cannot_store_new_callbacks_through_deref() {
    for body in [
        "(lambda (a) ((deref op) a (lambda () (+ 100 5))))",
        "(lambda (a) (let ((f (deref op))) (f a (lambda () 1))))",
        "(lambda (a) (apply (deref op) [a (lambda () 1)]))",
        "(let ((f (lambda () 1))) (lambda (a) ((deref op) a f)))",
    ] {
        let dir = TempDir::new().unwrap();
        let program = format!(
            "(defun writer (op) {body})
             (defvar cell (atom nil))
             (defvar write (writer (atom reset!)))
             (print (try (write cell) (catch e :failed)))
             (print (nil? (deref cell)))"
        );
        let output = run(&dir, &program, &["--explain-jit"], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b":failed\ntrue\n", "{body}");
    }
}

#[test]
fn clojure_let_cannot_publish_lexical_callbacks_via_atoms() {
    let dir = TempDir::new().unwrap();
    let output = run(
        &dir,
        r#"(require "clojure")
           (defvar cell (atom nil))
           (defun read-cell (a) (deref a))
           (let ((x 100))
             (print (try (do (reset! cell (lambda () (+ x 5))) (deref cell))
                         (catch e :failed))))
           (let ((x 200))
             (print (try (do (reset! cell (lambda () (+ x 5))) (read-cell cell))
                         (catch e :failed))))
           (defun direct (op cell f) ((deref op) cell f) (lambda () 7))
           (defun callback () 1)
           (print (try (direct (atom reset!) cell callback) (catch e :failed)))
           (print (nil? (deref cell)))"#,
        &[],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b":failed\n:failed\n:failed\ntrue\n");
}

#[test]
fn transducer_atoms_keep_lexical_reducers_in_the_same_frame() {
    let dir = TempDir::new().unwrap();
    let output = run(
        &dir,
        r#"(require "clojure")
           (let* ((x (atom 0))
                  (rf (lambda (acc n) (reset! x (+ (deref x) n)) (conj acc n))))
             (print [(transduce (take 1) (completing rf) [] [3 4]) (deref x)]))
           (let* ((x (local-cell 0))
                  (rf (lambda (acc n) (x (+ (x) n)) (conj acc n))))
             (print [(transduce (take 1) (completing rf) [] [3 4]) (x)]))
           (defun use-rf ()
             (let* ((x (local-cell 0))
                    (rf (lambda (acc n) (x (+ (x) n)) (conj acc n))))
               [(transduce (take 1) (completing rf) [] [3 4]) (x)]))
           (print (use-rf))"#,
        &[],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"[[3] 3]\n[[3] 3]\n[[3] 3]\n");
}

#[test]
fn spliced_nil_predicate_preserves_argument_effects() {
    for body in [
        "(let ((f (local-cell nil))) (probe (f (lambda (x) x))) (f))",
        "(try (probe (throw (lambda (x) x))) (catch e (error-value e)))",
    ] {
        let dir = TempDir::new().unwrap();
        let program = format!(
            "(defmacro probe (x) (list nil? x))
           (defun make () {body})
           (let ((g (make))) (print (g 42)))"
        );
        let run = run(&dir, &program, &["--explain-jit"], &[]);
        assert!(run.status.success(), "{body}: {run:?}");
        assert_eq!(run.stdout, b"42\n");
        let expected = if body.contains("local-cell") {
            "JIT make: compiled (interpreter boundary: closure-bearing return)\n"
        } else {
            "JIT make: compiled\n"
        };
        assert_eq!(run.stderr, expected.as_bytes());
    }
}

#[test]
fn streaming_json_lines_propagate_blocking_io_to_callers() {
    let dir = TempDir::new().unwrap();
    let source = r#"
        (defun emit () (let ((quote (generate-json-lines abs 3 "rows"))) quote))
        (defun pipeline () (emit))
        (let ((finished (chan)))
          (spawn (lambda () (send finished 1)))
          (print (pipeline))
          (recv finished))
    "#;
    let output = run(&dir, source, &["--explain-jit"], &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"3\n");
    let log = String::from_utf8(output.stderr).unwrap();
    for name in ["emit", "pipeline"] {
        assert!(
            log.contains(&format!(
                "JIT {name}: compiled (interpreter boundary: blocking script I/O with local tasks)"
            )),
            "{log}"
        );
    }
}

#[test]
fn streaming_json_lines_track_closures_from_earlier_records() {
    for (source, name) in [
        (
            r#"(defun saved ()
              (let ((out (local-cell nil)))
                (reduce-json-lines (lambda (acc row) (out acc) (lambda () row)) nil "in")
                (out)))
            (print ((saved)))"#,
            "saved",
        ),
        (
            r#"(defun raised ()
              (reduce-json-lines
                (lambda (acc row) (if (= row 2) (throw acc) (lambda () row)))
                nil "in")
              0)
            (print (try (raised) (catch e ((error-value e)))))"#,
            "raised",
        ),
        (
            r#"(defun called ()
              (let ((out (local-cell nil)))
                (reduce-json-lines
                  (lambda (acc row)
                    (if (= row 2) (acc) (lambda () (out (lambda () row)))))
                  nil "in")
                (out)))
            (print ((called)))"#,
            "called",
        ),
        (
            r#"(defun initial ()
              (let ((out (local-cell nil)))
                (reduce-json-lines (lambda (acc row) (acc) acc)
                  (lambda () (out (lambda () 1))) "in")
                (out)))
            (print ((initial)))"#,
            "initial",
        ),
        (
            r#"(defun nested ()
              (let ((out (local-cell nil)))
                (let ((g (lambda ()
                           (reduce-json-lines (lambda (acc row) (out acc) (lambda () row)) nil "in")
                           0)))
                  (try (g) (catch e nil))
                  (out))))
            (print ((nested)))"#,
            "nested",
        ),
        (
            r#"(defun collect (f) (reduce-json-lines f nil "in") nil)
               (defun indirect ()
                 (let ((out (local-cell nil)))
                   (try (collect (lambda (acc row) (out acc) (lambda () row))) (catch e nil))
                   (out)))
               (print ((indirect)))"#,
            "indirect",
        ),
        (
            r#"(defun selected (flag)
                 (let ((out (local-cell nil)))
                   (let* ((g (lambda ()
                               (reduce-json-lines
                                 (lambda (acc row) (out acc) (lambda () row)) nil "in")
                               0))
                          (run (if flag g (lambda () 7))))
                     (run)
                     (out))))
               (print ((selected true)))"#,
            "selected",
        ),
        (
            r#"(defun dynamic (flag)
                 (let ((out (local-cell nil)))
                   (let ((run (if flag (lambda (cb) (reduce-json-lines cb nil "in"))
                                       (lambda (cb) 0))))
                     (try (run (lambda (acc row) (out acc) (lambda () row))) (catch e nil))
                     (out))))
               (print ((dynamic true)))"#,
            "dynamic",
        ),
        (
            r#"(defun collect (f) (reduce-json-lines f nil "in") nil)
               (defun selected-helper (flag)
                 (let ((out (local-cell nil)))
                   (let ((run (if flag collect (lambda (cb) 0))))
                     (try (run (lambda (acc row) (out acc) (lambda () row))) (catch e nil))
                     (out))))
               (print ((selected-helper true)))"#,
            "selected-helper",
        ),
    ] {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("in"), b"1\n2\n").unwrap();
        let output = run(&dir, source, &["--explain-jit"], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"1\n");
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(
            log.contains(&format!(
                "JIT {name}: compiled (interpreter boundary: closure-bearing return)"
            )),
            "{log}"
        );
    }
}

#[test]
fn streaming_delimited_io_and_closure_accumulators_use_safe_jit_boundaries() {
    for ext in ["csv", "tsv"] {
        let dir = TempDir::new().unwrap();
        let source = r#"
            (defun emit () (generate-EXT (lambda (i) [i]) 2 "rows"))
            (defun saved ()
              (let ((out (local-cell nil)))
                (reduce-EXT (lambda (acc row) (out acc) (lambda () (nth row 0))) nil "rows")
                (out)))
            (let ((done (chan)))
              (spawn (lambda () (send done 1)))
              (print (emit))
              (recv done))
            (print ((saved)))"#
            .replace("EXT", ext);
        let output = run(&dir, &source, &["--explain-jit"], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"2\n0\n");
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(
            log.contains(
                "JIT emit: compiled (interpreter boundary: blocking script I/O with local tasks)"
            ),
            "{log}"
        );
        assert!(
            log.contains("JIT saved: compiled (interpreter boundary: closure-bearing return)"),
            "{log}"
        );
    }
}

#[test]
fn streaming_conversion_predicate_can_replace_a_closure_factory() {
    for init in ["nil", "(lambda () nil)"] {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("rows"), "a,b\n1,2\n3,4\n").unwrap();
        let source = r#"
            (defun changed ()
              (let ((x (local-cell INIT)))
                (convert-records :csv :tsv "rows" "out" :filter
                  (lambda (r) (x (lambda () (lambda () (nth r 0)))) false))
                ((x))))
            (print ((changed)))"#
            .replace("INIT", init);
        let output = run(&dir, &source, &["--explain-jit"], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"3\n");
        assert_eq!(
            output.stderr,
            b"JIT changed: compiled (interpreter boundary: closure-bearing return)\n"
        );
    }
}

#[test]
fn streaming_conversion_tracks_assigned_predicates_and_thrown_closures() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("rows"), "a,b\n1,2\n3,4\n").unwrap();
    let output = run(
        &dir,
        r#"
        (defun capture ()
          (let ((cb (local-cell nil)) (saved (local-cell nil)))
            (convert-records :csv :tsv "rows" "out" :filter
              (cb (lambda (r) (saved (lambda () (nth r 0))) false)))
            (saved)))
        (defun escape ()
          (let ((cb (local-cell nil)) (f convert-records))
            (apply f :csv :tsv "rows" "out"
              [:filter (cb (lambda (r) (throw (lambda () (nth r 0)))))])))
        (print ((capture)))
        (print ((try (escape) (catch e (error-value e)))))"#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"3\na\n");
    let log = String::from_utf8(output.stderr).unwrap();
    for name in ["capture", "escape"] {
        assert!(
            log.contains(&format!(
                "JIT {name}: compiled (interpreter boundary: closure-bearing return)"
            )),
            "{log}"
        );
    }
}

#[test]
fn streaming_conversion_tracks_predicate_effects_without_disabling_ordinary_jit() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("rows"), "1,2\n").unwrap();
    let output = run(
        &dir,
        r#"
        (defun capture (option)
          (let ((saved (local-cell nil)))
            (convert-records :csv :jsonl "rows" "out" option
              (lambda (r) (saved (lambda () (nth r 0))) false))
            (saved)))
        (defun ordinary ()
          (convert-records :csv :tsv "rows" "tab" :columns [1]
            :filter (lambda (r) (= (nth r 0) "1"))))
        (print ((capture :filter)))
        (print (ordinary))"#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"1\n1\n");
    assert_eq!(fs::read(dir.path().join("tab")).unwrap(), b"2\n");
    assert_eq!(fs::read(dir.path().join("out")).unwrap(), b"");
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.contains("JIT capture: compiled (interpreter boundary: closure-bearing return)"),
        "{log}"
    );
    assert!(log.lines().any(|s| s == "JIT ordinary: compiled"), "{log}");
}

#[test]
fn streaming_conversion_takes_the_blocking_io_boundary_even_as_a_callback() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("rows"), "1,2\n").unwrap();
    let output = run(
        &dir,
        r#"
        (defun direct () (convert-records :csv :tsv "rows" "table" :filter vector?))
        (defun indirect (f) (f :tsv :jsonl "table" "json"))
        (let ((release (chan)) (finished (chan)))
            (spawn (lambda () (recv release) (send finished 1)))
            (print (direct))
            (print (indirect convert-records))
            (send release 1)
            (recv finished))"#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"1\n1\n");
    assert_eq!(
        fs::read(dir.path().join("json")).unwrap(),
        b"[\"1\",\"2\"]\n"
    );
    let log = String::from_utf8(output.stderr).unwrap();
    for name in ["direct", "indirect"] {
        assert!(
            log.contains(&format!(
                "JIT {name}: compiled (interpreter boundary: blocking script I/O with local tasks)"
            )),
            "{log}"
        );
    }
}

#[test]
fn clojure_compiled_sequences_and_live_dispatch_do_not_fall_back() {
    let dir = TempDir::new().unwrap();
    let source = r#"
        (require "clojure")
        (defprotocol Describe (describe [x]))
        (extend-type :integer Describe (describe [x] (+ 1 x)))
        (defmulti render :kind)
        (defmethod render :sample [x] (describe (get x :value)))
        (defmethod render :default [x] :unknown)
        (defun wrapped (fs) (list (first fs) ((first fs) 41)))
        (print [(contains? (hash-map inc 1) (identity inc)) (contains? (hash-map inc 1) (first (wrapped [inc]))) (second (wrapped [inc]))])
        (defun readings ()
          (into [] (comp (filter positive?) (map inc) (take 3)) (iterate inc -1)))
        (defun report (event) [(render event) (satisfies? Describe 1) (isa? :temp :sample)])
        (print (readings))
        (print (take 4 (map inc (iterate inc 0))))
        (print (report {:kind :temp :value 4}))
        (derive :temp :sample)
        (print (report {:kind :temp :value 4}))
        (extend-type :integer Describe (describe [x] (+ 10 x)))
        (print (report {:kind :temp :value 4}))
        (print ((partial + 40) 2))
        (print (transduce (map inc) + 0 [1 2]))
        (let ((rf (completing (lambda (a x) [(+ (nth a 0) x) (+ (nth a 1) x)]))))
          (print (transduce (map inc) rf [0 0] [1 2])))
    "#;
    let out = run(&dir, source, &["--explain-jit"], &[]);
    let log = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "{log}");
    assert_eq!(
        out.stdout,
        b"[true true 42]\n[2 3 4]\n[1 2 3 4]\n[:unknown true false]\n[5 true true]\n[14 true true]\n42\n5\n[5 5]\n"
    );
    for name in [
        "wrapped",
        "readings",
        "report",
        "comp",
        "partial",
        "iterate",
        "into",
        "make-multifn",
        "protocol-fn",
        "transduce",
    ] {
        assert!(
            log.lines()
                .any(|row| row == format!("JIT {name}: compiled")),
            "{name}: {log}"
        );
    }
    assert!(!log.contains("interpreter boundary"), "{log}");
}

#[test]
fn clojure_callbacks_share_global_state_and_function_rebindings() {
    let dir = TempDir::new().unwrap();
    let out = run(
        &dir,
        r#"
        (require "clojure")
        (defvar n (atom 0))
        (defmulti action identity)
        (defmethod action :go [x] (reset! n (inc (deref n))) (deref n))
        (defprotocol Show (display [x]))
        (extend-type :integer Show (display [x] (inc x)))
        (defvar xf (map inc))
        (print (transduce xf (completing (lambda (a x) (reset! n (+ x (deref n))) (+ a x))) 0 [1 2]))
        (print [(deref n) (action :go) (display (deref n)) (deref n)])
        (defvar f (partial + 2))
        (defun use-f () (f 5))
        (print (use-f))
        (defun f (x) (inc x))
        (print (use-f))
        (defun f (x) (+ 10 x))
        (print [(f 5) (use-f)])
        (defvar main (partial print 42))
    "#,
        &["--explain-jit"],
        &[],
    );
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{log}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "5\n[5 6 7 6]\n7\n6\n[15 15]\n42\n"
    );
    assert!(log.contains("JIT use-f: compiled"), "{log}");
}

#[test]
fn loading_core_preserves_cooperative_calls_function_keys_and_redefinition() {
    let dir = TempDir::new().unwrap();
    let out = run(
        &dir,
        r#"
        (require "core")
        (defun fetch () inc)
        (defun maker (f) (lambda () f))
        (defvar f (maker inc))
        (print [(contains? (hash-map inc 1) (fetch)) (contains? (hash-map inc 1) (f))])
        (defun add (x) (+ x 1))
        (defun wrapper () (lambda (x) (inc (add x))))
        (defvar saved (wrapper))
        (defun add (x) (+ x 10))
        (print [(inc (add 2)) (saved 2)])
        (defun make-reader () (lambda (ch) (recv ch)))
        (defvar reader (make-reader))
        (let ((ch (chan))) (spawn (lambda () (send ch 42))) (print (reader ch)))
    "#,
        &[],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "[true true]\n[13 13]\n42\n"
    );
}

#[test]
fn clojure_global_slots_respect_lexical_scope_and_cooperative_tasks() {
    let dir = TempDir::new().unwrap();
    let out = run(
        &dir,
        r#"
        (defvar n (atom 42))
        (require "clojure")
        (defvar f (partial + 1))
        (defvar both {:helper inc :xf (partial + 2)})
        (let ((f (partial + 2)))
          (defun lexical (x) (f x))
          (print [(f 1) (lexical 1) ((get both :helper) 3)]))
        (defmulti select-n (lambda (x) (deref n)))
        (defmethod select-n 42 [x] (deref n))
        (print (select-n 0))
        (defun read-n () (deref n))
        (defvar ch (chan))
        (defun stream (ch) (lazy-seq (list (recv ch))))
        (defvar xs (stream ch))
        (spawn (lambda () (reset! n 17) (send ch 42)))
        (print [(first xs) (read-n) (deref n)])
    "#,
        &[],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "[3 3 4]\n42\n[42 17 17]\n"
    );
}

#[test]
fn clojure_avoids_stale_or_blocking_global_callbacks() {
    let dir = TempDir::new().unwrap();
    let out = run(
        &dir,
        r#"
        (require "clojure")
        (defvar f (partial + 1))
        (defun tester (x) (f x))
        (defun f (x) (eval '(+ 1 2)))
        (print [(f 1) (tester 1)])
        (defvar temp (local-cell nil))
        (defun reset-temp () (temp inc) nil)
        (reset-temp)
        (print (contains? (hash-map inc 1) (temp)))
        (temp (lambda (x) (eval x)))
        (print ((temp) '(+ 1 2)))
        (defvar r recv)
        (defun reader (ch) (r ch))
        (defvar ch (chan))
        (defun make-reader () (partial r ch))
        (defvar read-later (make-reader))
        (defvar cell (atom recv))
        (defun make-xs () (lazy-seq (list ((deref cell) ch))))
        (defvar xs (make-xs))
        (defun invoke (a f x) (f x))
        (defvar action (partial invoke 1))
        (spawn (lambda () (send ch 40) (send ch 41) (send ch 42) (send ch 43)))
        (print [(action recv ch) (reader ch) (read-later) (first xs)])
    "#,
        &[],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "[3 3]\ntrue\n3\n[40 41 42 43]\n"
    );
}

#[test]
fn saved_methods_and_lazy_steps_observe_new_definitions() {
    let dir = TempDir::new().unwrap();
    let out = run(
        &dir,
        r#"
        (require "clojure")
        (defun helper (x) (+ x 1))
        (defmulti action identity)
        (defmethod action :x [x] (helper 10))
        (defvar xs (lazy-seq (list (helper 10))))
        (defun helper (x) (+ x 2))
        (print [(helper 10) (action :x) (first xs)])
        (defvar m (local-cell {}))
        (defun init () (m (hash-map inc 1)) nil)
        (init)
        (print (contains? (m) inc))
        (defvar f (partial + 1))
        (defvar items (lazy-seq (list (f 10))))
        (defun f (x) (eval x))
        (print [(f 10) (try (first items) (catch err :unsupported))])
        (defvar r (atom nil))
        (defun set-r () (reset! r recv) nil)
        (set-r)
        (defun reader (ch) ((deref r) ch))
        (defun forward (ch) (reader ch))
        (defvar ch (chan))
        (spawn (lambda () (send ch 42)))
        (print (forward ch))
    "#,
        &[],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "[12 12 12]\ntrue\n[10 :unsupported]\n42\n"
    );
}

#[test]
fn standalone_functions_use_jit_for_callbacks_globals_and_wide_calls() {
    let dir = TempDir::new().unwrap();
    let output = run(
        &dir,
        r#"
        (defun maker (n) (lambda () n))
        (defun via (f x) (f x))
        (defun nine (a b c d e f g h i) (+ a i))
        (defun many (a b c d e f g h &rest more) [a h more])
        (defun read-n () (deref n))
        (defvar n (atom 7))
        (defun bump () (reset! n (+ 1 (deref n))) (deref n))
        (defvar f (maker 40))
        (defun test-f () (+ (f) 2))
        (print [(via (lambda (n) (+ n 2)) (f)) (via (lambda (x) (+ x 2)) 40)
                (nine 1 2 3 4 5 6 7 8 9) (many 1 2 3 4 5 6 7 8 9 10)
                (many 1 2 3 4 5 6 7 8) (read-n) (bump) (deref n) (test-f)])
        (reset! n 50)
        (print (read-n))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"[42 42 10 [1 8 (9 10)] [1 8 nil] 7 8 8 42]\n50\n"
    );
    let log = String::from_utf8(output.stderr).unwrap();
    assert_eq!(log.lines().count(), 7, "{log}");
    assert!(log.contains("JIT read-n: compiled after retry\n"), "{log}");
    assert!(
        log.lines()
            .all(|row| row.ends_with(": compiled") || row.ends_with(": compiled after retry")),
        "{log}"
    );
}

#[test]
fn escaping_closures_keep_late_bindings_and_interpreted_arguments() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defun factory () (lambda (f) (f 1)))
        (let ((n 2)) (print ((factory) (lambda (v) (+ n v)))))
        (defvar x 1)
        (defun read-later () (lambda () x))
        (defvar read-x (read-later))
        (defun x () (eval 42))
        (print ((read-x)))
        (defun a () 1)
        (defun maker (cb) (lambda () (cb)))
        (defvar f (maker (lambda () (a))))
        (defvar alias (lambda () (a)))
        (defun caller () (alias))
        (defun a () 3)
        (print [(f) (caller)])
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"3\n42\n[3 3]\n");
}

#[test]
fn late_module_load_keeps_global_writes_and_lexical_shadowing() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defvar n (atom 1))
        (defun update-n () (reset! n 3))
        (update-n)
        (require "clojure")
        (defun read-n () (deref n))
        (let ((n 8)) (print [(read-n) n]))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"[3 8]\n");
}

#[test]
fn standalone_callbacks_preserve_identity_and_rebinding() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defun find-it (m g) (get m g))
        (let ((f (lambda (x) x))) (print [(get {f 3} f) (find-it {f 3} f)]))
        (defvar k (lambda (x) x))
        (defvar m {k 3})
        (defun lookup (g) (get m g))
        (print (lookup k))
        (defun make () (lambda (x) (+ x 1)))
        (defvar f (make))
        (defvar g (lambda (x) (+ x 1)))
        (defun caller () (g 1))
        (defvar x (local-cell 1))
        (defun save (f) (x f))
        (save g)
        (defun wrap (f) (lambda () f))
        (defvar saved (wrap g))
        (defun call (f) (f))
        (defvar returned (call (lambda () (lambda (n) (+ n 1)))))
        (defun + (a b) 100)
        (print [(f 1) (caller) (g 1) ((x) 1) ((saved) 1) (returned 1)])
        (defun factory () (lambda (f) f))
        (let ((n 42)) (print (((factory) (lambda () n)))))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"[3 3]\n3\n[100 100 100 100 100 100]\n42\n");
}

#[test]
fn retry_errors_are_isolated_from_other_forward_references() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defun independent () (helper))
        (defun blocked () (helper) (recur 1))
        (defun helper () 1)
        (defun good () (later))
        (defun later () 42)
        (print (good))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"42\n");
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.contains("JIT independent: compiled after retry"),
        "{log}"
    );
    assert!(log.contains("JIT good: compiled after retry"), "{log}");
}

#[test]
fn globals_resume_jit_after_an_interpreter_only_definition() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defvar v 12)
        (defun read-v () v)
        (defun v () (macroexpand 42))
        (print ((read-v)))
        (defun v () 13)
        (defun again () (v))
        (print [((read-v)) (again)])
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"42\n[13 13]\n");
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("JIT again: compiled\n"), "{log}");
    assert!(
        log.contains("interpreter boundary: changed global bindings"),
        "{log}"
    );
}

#[test]
fn returned_callbacks_and_indirect_calls_keep_the_original_evaluator_scope() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defun save () (lambda (x) (+ x 1)))
        (defvar stored (save))
        (defun via (f x) (f x))
        (defun make (v) (lambda () v))
        (defvar saved (via make (lambda (x) (+ x 1))))
        (print (try (via atom (lambda () 1)) (catch e :unsupported)))
        (defun inc (x) (+ x 1))
        (defvar callbacks [inc])
        (defun call () ((nth callbacks 0) 1))
        (defun + (a b) 100)
        (print [(stored 1) ((saved) 1) (call)])
        (defun save-id () (lambda (f) f))
        (let ((n 42) (stored (save-id))) (print ((stored (lambda () n)))))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("JIT save: compiled\n"), "{log}");
    assert_eq!(output.stdout, b":unsupported\n[100 100 100]\n42\n");
}

#[test]
fn global_bindings_preserve_named_functions_through_aliases_and_helpers() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defun inc (x) (+ x 1))
        (defvar alias inc)
        (defun store (cb) [cb])
        (defun forward () (store inc))
        (defvar callbacks [alias])
        (defvar target alias)
        (defvar nested (forward))
        (defun call () ((nth callbacks 0) 1))
        (defun indirect () ((nth nested 0) 1))
        (defun + (a b) 100)
        (print [(call) (indirect)])
        (defun alias (x) nil) (defun inc (x) nil)
        (print (target 1))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"[100 100]\n100\n");
}

#[test]
fn captured_rest_update_is_local_even_with_a_global_of_the_same_name() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defvar xs 42)
        (defun read-xs () xs)
        (defun consume (&rest xs)
          (let* ((state (atom xs)) (advance (lambda () (reset! state (rest (deref state))))))
            (advance)
            (first (deref state))))
        (print [(consume 1 2) (read-xs)])
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"[2 42]\n");
    assert_eq!(
        output.stderr,
        b"JIT consume: compiled\nJIT read-xs: compiled\n"
    );
}

#[test]
fn live_bindings_and_function_keys_use_jit_before_and_after_rebinding() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defvar n (atom 1))
        (defun inc (x) (+ x 1))
        (defun step () (reset! n (inc (deref n))))
        (defvar f (lambda (x) (+ x 2)))
        (defvar dict {f 5 inc 6})
        (defun lookup (g) (get dict g))
        (defun save (g) [g])
        (defun use-saved (saved x) ((nth saved 0) x))
        (defun start (f) (save f))
        (defun make (offset) (lambda (x) (+ x offset)))
        (defvar add (make 10))
        (defun use-add (x) (add x))
        (defun factory () (lambda (fn) (fn 1)))
        (defun install () [(lambda (x) (+ x 3))])
        (print [(step) (lookup f) (lookup inc) (use-add 2)])
        (print (use-saved (start inc) 2))
        (print (use-saved (save f) 2))
        (defvar saved (install))
        (print (use-saved saved 2))
        (let ((k 7)) (print ((factory) (lambda (n) (+ k n)))))
        (defun + (a b) 100)
        (print [(use-saved saved 2) (use-add 2) (add 2) (inc 2)])
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"[2 5 6 12]\n3\n4\n5\n8\n[100 100 100 100]\n"
    );
    let log = String::from_utf8(output.stderr).unwrap();
    for name in [
        "step", "lookup", "save", "start", "factory", "make", "install", "inc", "use-add",
    ] {
        assert!(log.contains(&format!("JIT {name}: compiled\n")), "{log}");
    }
}

#[test]
fn returned_nested_captured_and_thrown_functions_follow_live_bindings() {
    for (maker, call) in [
        (
            "(defun mk (f) (lambda (x) (f x)))",
            "(mk (lambda (n) (+ n 1)))",
        ),
        ("(defun mk () (lambda () (lambda (n) (+ n 1))))", "((mk))"),
        (
            "(defun mk () (throw (lambda (n) (+ n 1))))",
            "(try (mk) (catch e (error-value e)))",
        ),
        ("(defun mk (n) (lambda (x) (+ x n)))", "(mk 1)"),
    ] {
        let source = format!(
            r#"
            {maker}
            (defvar saved {call})
            (defun via-saved (x) (saved x))
            (print [(saved 2) (via-saved 2)])
            (defun + (x y) (- x y))
            (print [(saved 8) (via-saved 8)])
            (defun + (x y) (eval 100))
            (print [(saved 2) (via-saved 2)])
        "#
        );
        let output = run(&TempDir::new().unwrap(), &source, &["--explain-jit"], &[]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"[3 3]\n[7 7]\n[100 100]\n", "{output:?}");
    }
}

#[test]
fn stored_function_keys_survive_core_loading_and_atom_keeps_evaluator_checks() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defvar k (lambda (x) x))
        (defvar dict {k 42})
        (defun lookup (g) (get dict g))
        (defun stash (f) (atom f))
        (print (try (stash k) (catch e :failed)))
        (print (lookup k))
        (require "core")
        (print (lookup k))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b":failed\n42\n42\n");
    assert!(String::from_utf8(output.stderr)
        .unwrap()
        .contains("JIT lookup: compiled\n"));
}

#[test]
fn root_callbacks_saved_after_loading_core_keep_their_definition() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (require "core")
        (defvar f (lambda (x) (+ x 1)))
        (defvar d {f 42})
        (defun save (g) [g])
        (defun stash (g) (atom g))
        (print (try (stash f) (catch e :failed)))
        (defvar saved (save f))
        (print (get d (nth saved 0)))
        (defun + (x y) 100)
        (print ((nth saved 0) 1))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b":failed\n42\n100\n");
    assert!(String::from_utf8(out.stderr)
        .unwrap()
        .contains("JIT save: compiled\n"));
}

#[test]
fn atom_cannot_retain_callbacks_via_globals_and_helpers() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (defvar f (lambda (x) (+ x 1)))
        (defun mk () (lambda (x) (+ x 1)))
        (defun add1 (x) (+ x 1))
        (defvar g (mk))
        (defvar xs [add1])
        (defun stash () (atom f))
        (defun stash-generated () (atom g))
        (defun stash-local () (let ((a atom)) (a g)))
        (defun stash-apply () (apply atom [g]))
        (defun stash-named () (atom add1))
        (defun stash-vector () (atom [add1]))
        (defun stash-selected () (atom (nth [add1] 0)))
        (defun stash-nested () (atom (nth xs 0)))
        (defun stash-returned () (atom (mk)))
        (print [(try (stash) (catch e :failed))
                (try (stash-generated) (catch e :failed))
                (try (stash-local) (catch e :failed))
                (try (stash-apply) (catch e :failed))
                (try (stash-named) (catch e :failed))
                (try (stash-vector) (catch e :failed))
                (try (stash-selected) (catch e :failed))
                (try (stash-nested) (catch e :failed))
                (try (stash-returned) (catch e :failed))])
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        out.stdout,
        b"[:failed :failed :failed :failed :failed :failed :failed :failed :failed]\n"
    );
}

#[test]
fn redefinition_keeps_old_keys_and_compiles_the_new_definition() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (defun a (x) (+ x 1))
        (defun b (x) (a x))
        (defvar original a)
        (defvar d {a 42})
        (defun lookup (f) (get d f))
        (defun a (x) 7)
        (print [(b 2) (original 2) (lookup original) (lookup a)])
        (defun + (x y) (- x y))
        (print (original 2))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"[7 3 42 nil]\n1\n");
    let log = String::from_utf8(out.stderr).unwrap();
    for name in ["a", "b", "lookup"] {
        assert!(log.contains(&format!("JIT {name}: compiled\n")), "{log}");
    }
    assert!(!log.contains("compilation failed"), "{log}");
}

#[test]
fn condition_only_cond_does_not_export_a_private_relink_adapter() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (defun bar () (cond (+)))
        (defun + (a b) (- a b))
        (defvar z (bar))
        (print (get {+ 42} z))
        (defun - (a b) 100)
        (print (z 2 1))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"42\n100\n");
}

#[test]
fn indirect_runtime_sinks_and_unguarded_helpers_stay_in_the_evaluator() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (defvar a atom)
        (defvar f (lambda (x) (+ x 1)))
        (defun stash (g) (a g))
        (defun indirect (op g) (op g))
        (defun mk () (lambda (x) (+ x 1)))
        (defvar callback (mk))
        (defun store-global (op) (op callback))
        (defun store-nested (ops) ((nth ops 0) callback))
        (print [(try (store-global atom) (catch e :failed))
                (try (store-nested [atom]) (catch e :failed))
                (try (stash f) (catch e :failed))
                (try (indirect atom (mk)) (catch e :failed))])
        (defun foo (x) (+ x 1))
        (defun wrapper () (lambda (x) (foo x)))
        (defvar saved (wrapper))
        (defun foo (x) 100)
        (print (saved 2))
        (defun counter (n)
          (let ((state (atom n))) (lambda (x) (reset! state (+ (deref state) x)))))
        (defvar count-next (counter 1))
        (print (count-next 2))
        (defun + (x y) 100)
        (print (count-next 2))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        out.stdout,
        b"[:failed :failed :failed :failed]\n100\n3\n100\n"
    );
}

#[test]
fn direct_links_are_retired_after_repeated_redefinitions() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (defun f (x) (+ 1 x))
        (defvar original f)
        (defun call (x) (f x))
        (defun f (x) 6)
        (defun f (x) (original x))
        (defun replace () (call 1))
        (defun f (x) 77)
        (print [(replace) (f 1) (call 1)])
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"[77 77 77]\n");
}

#[test]
fn redefined_arity_uses_a_fresh_entry_even_on_retry() {
    for (replacement, expected) in [
        (
            "(defun f (x y) (later x y)) (defun later (x y) (+ x y))",
            "compiled after retry",
        ),
        ("(defun f (n) 7) (defun f (x y) (+ x y))", "compiled"),
    ] {
        let src = format!("(defun f (x) x) (defvar old f) {replacement} (print [(f 2 3) (old 4)])");
        let out = run(&TempDir::new().unwrap(), &src, &["--explain-jit"], &[]);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"[5 4]\n");
        let log = String::from_utf8(out.stderr).unwrap();
        assert!(log.contains(&format!("JIT f: {expected}\n")), "{log}");
    }
}

#[test]
fn jit_assigned_native_alias_cannot_retain_a_callback() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (defvar a (atom nil))
        (defun set-op () (reset! a atom) nil)
        (defvar f (lambda (x) (+ x 1)))
        (defun stash () ((deref a) f))
        (set-op)
        (print (try (stash) (catch e :failed)))
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b":failed\n");
}

#[test]
fn stored_callbacks_follow_bindings_helpers_and_channel_values() {
    let src = r#"
        (defun inc (x) (+ x 1))
        (defun store (g) (atom g))
        (defun via-store () (store inc))
        (defun local () (let ((g inc)) (atom g)))
        (defun local-vector () (let ((g [inc])) (atom (nth g 0))))
        (defun local-lambda () (let ((g (lambda (x) (+ x 1)))) (atom g)))
        (defun enqueue () (let ((c (chan 2))) (send c (lambda (x) (+ x 1))) c))
        (defun enqueue-try () (let ((c (chan 2))) (try-send c inc) c))
        (defun enqueue-timeout () (let ((c (chan 2))) (send-timeout c inc 1) c))
        (print [(try (via-store) (catch e :failed))
                (try (local) (catch e :failed))
                (try (local-vector) (catch e :failed))
                (try (local-lambda) (catch e :failed))
                (try (enqueue) (catch e :failed))
                (try (enqueue-try) (catch e :failed))
                (try (enqueue-timeout) (catch e :failed))])
    "#;
    let out = run(&TempDir::new().unwrap(), src, &["--explain-jit"], &[]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        out.stdout,
        b"[:failed :failed :failed :failed :failed :failed :failed]\n"
    );
}

#[test]
fn shared_counter_instances_survive_rebinding_and_evaluator_calls() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defun pair (n)
          (let ((state (atom n)))
            [(lambda (d) (reset! state (+ (deref state) d)))
             (lambda () (deref state)) (lambda (v) (reset! state v))]))
        (defvar p (pair 2))
        (defvar q (pair 100))
        (defun bump (d) ((nth p 0) d))
        (defun read-count () ((nth p 1)))
        (print [(bump 3) (read-count) ((nth q 0) 2)])
        (defun + (x y) (- x y))
        (print [(bump 2) (read-count) ((nth p 0) 1) ((nth q 1))])
        (defun + (x y) (eval 40))
        (print [(bump 8) (read-count)])
        (defun + (x y) (* x y))
        (print [(bump 2) (read-count)])
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"[5 5 102]\n[3 3 2 102]\n[40 40]\n[80 80]\n");
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("JIT pair: compiled\n"), "{log}");
}

#[test]
fn indirect_calls_revalidate_their_targets_before_execution() {
    let output = run(
        &TempDir::new().unwrap(),
        r#"
        (defun inc (n) (+ n 1))
        (defvar fs [inc (lambda (n) (+ n 2))])
        (defvar dict {:add inc})
        (defun through (i x) ((nth fs i) x))
        (defun select-op (k x) ((get dict k) x))
        (defun call (f x) (f x))
        (print [(through 1 10) (select-op :add 10) (call inc 10)])
        (defun + (x y) (- x y))
        (print [(through 0 10) (through 1 10) (select-op :add 10) (call inc 10)])
        (defun + (x y) (* x y))
        (print [(through 1 10) (select-op :add 10) (call inc 10)])
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"[12 11 11]\n[9 8 9 9]\n[20 10 10]\n");
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(log.contains("JIT call: compiled\n"), "{log}");
    assert!(log.contains("JIT through: compiled\n"), "{log}");
    assert!(log.contains("JIT select-op: compiled\n"), "{log}");
}

#[test]
fn local_cells_preserve_evaluator_only_values_without_replaying_writes() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (defun mk (n)
          (let ((state (local-cell n)))
            [(lambda (v) (state v)) (lambda () (state))
             (lambda (x) (state (+ (state) x)) (throw (state)))]))
        (defvar p (mk 1))
        (defvar ids {(nth p 1) 42})
        ((nth p 0) (lambda () (eval 17)))
        (print (((nth p 1))))
        ((nth p 0) 3)
        (print (try ((nth p 2) 2) (catch e (error-value e))))
        (defun + (a b) (- a b))
        (print (try ((nth p 2) 1) (catch e (error-value e))))
        (print [((nth p 1)) (get ids (nth p 1))])
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"17\n5\n4\n[4 42]\n");
    assert!(String::from_utf8(out.stderr)
        .unwrap()
        .contains("JIT mk: compiled (interpreter boundary: closure-bearing return)\n"));
}

#[test]
fn indirect_relink_does_not_export_private_targets_or_override_shadowed_selectors() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (defun f (x) (+ x 1))
        (defvar ops [f])
        (defun retrieve () (nth ops 0))
        (defun shadow (nth x) ((nth ops 0) x))
        (defun via (x) (apply (nth ops 0) [x]))
        (defun + (a b) (- a b))
        (print [(via 5) (get {f 42} (retrieve)) (shadow (lambda (v k) (lambda (y) 100)) 1)])
        (defun + (a b) (eval 77))
        (print [(via 5) ((retrieve) 5)])
    "#,
        &["--explain-jit"],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"[4 42 100]\n[77 77]\n");
}

#[test]
fn local_cells_respect_shadowing_across_evaluator_scopes() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (defun mk (initial)
          (let ((n (local-cell initial)))
            [(lambda (x) (n x)) (lambda () (lambda () (n)))
             (lambda () (let ((n 21)) (lambda () n)))]))
        (defvar p (mk 1))
        ((nth p 0) (lambda () (eval 17)))
        (defvar read ((nth p 1)))
        (defvar local ((nth p 2)))
        ((nth p 0) 1)
        (defun demo (w r) (w 7) (r))
        (print [(read) (demo (nth p 0) read) (read) (demo (nth p 0) local)])
        "#,
        &["--explain-jit"],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"[1 7 7 21]\n");
    let log = String::from_utf8(out.stderr).unwrap();
    assert!(
        log.contains("JIT demo: compiled (interpreter boundary: unsupported arguments or arity)\n"),
        "{log}"
    );
}

#[test]
fn evaluator_only_slot_values_outlive_siblings_without_pinning_discarded_slots() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (defun mk (n) (let ((state (local-cell n))) [(lambda (x) (state x)) (lambda () (state))]))
        (defun use (p x) ((nth p 0) x) nil)
        (defvar p (mk 1))
        (use p (lambda () (eval 17)))
        (defvar start (gc-root-count))
        (dotimes (i 500) (use (mk 42) (lambda () (eval 99))))
        (print [(< (- (gc-root-count) start) 10) (((nth p 1)))])
        "#,
        &[],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"[true 17]\n");
}

#[test]
fn unreachable_self_references_release_handles_after_fallback() {
    for prefix in ["", "(eval 1)"] {
        let source = format!(
            r#"
            (defun mk (n) {prefix} (let ((state (local-cell n))) [(lambda (x) (state x)) (lambda () (state))]))
            (defun use (p x)
              ((nth p 0) (lambda (n) (if (= n 0) (deref x) (((nth p 1)) (- n 1)))))
              nil)
            (defun make (x)
              (eval 1)
              (let ((p (mk x))) (use p (atom x)) (nth p 1)))
            (defvar start (gc-root-count))
            (let ((read (make 17)))
              (dotimes (i 500) (use (mk 42) (atom i)))
              (print ((read) 4)))
            (dotimes (i 500) (use (mk 42) (atom i)))
            (print (< (- (gc-root-count) start) 32))
        "#
        );
        let out = run(&TempDir::new().unwrap(), &source, &["--explain-jit"], &[]);
        assert!(out.status.success(), "{out:?}");
        let log = String::from_utf8(out.stderr).unwrap();
        assert_eq!(
            log.contains("JIT mk: compiled (interpreter boundary: closure-bearing return)\n"),
            prefix.is_empty(),
            "{log}"
        );
        assert_eq!(out.stdout, b"17\ntrue\n", "{log}");
    }
}

#[test]
fn completed_local_tasks_release_recursive_environments() {
    let out = run(
        &TempDir::new().unwrap(),
        r#"
        (defun mk (f handle) (eval 1) (let ((cell (local-cell f))) (cell (lambda () (if (cell) handle 42)))) nil)
        (defvar before (gc-root-count))
        (dotimes (i 100) (await (task mk nil (atom i))))
        (print (< (- (gc-root-count) before) 10))
        "#,
        &[],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"true\n");
}

#[test]
fn generated_symbol_collisions_stay_local_to_one_definition() {
    let dir = TempDir::new().unwrap();
    let output = run(
        &dir,
        "(defun maker () (lambda (x) x))
        (defun a () 1) (defun lambda_0 () 2) (defun c () 3)
        (defun caller () (a)) (print (a) (lambda_0) (c) (caller))",
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success());
    assert_eq!(output.stdout, b"1 2 3 1\n");
    let stderr = String::from_utf8(output.stderr).unwrap();
    for name in ["a", "c", "caller"] {
        assert!(
            stderr.contains(&format!("JIT {name}: compiled\n")),
            "{stderr}"
        );
    }
}

#[test]
fn leaf_batch_checks_the_link_name_after_mangling() {
    let dir = TempDir::new().unwrap();
    let output = run(
        &dir,
        r#"(defmacro mk () (list 'defun (gensym "dlisp.user.dlisp_x") '() 10))
        (mk) (defun a () 1) (defun dlisp_x0 () 2) (defun c () 3) (print (a) (c))"#,
        &["--explain-jit"],
        &[],
    );
    assert!(output.status.success());
    assert_eq!(output.stdout, b"1 3\n");
    let stderr = String::from_utf8(output.stderr).unwrap();
    for name in ["a", "c"] {
        assert!(
            stderr.contains(&format!("JIT {name}: compiled\n")),
            "{stderr}"
        );
    }
}
