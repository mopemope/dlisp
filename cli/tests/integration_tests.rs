use assert_cmd::cargo_bin_cmd;
use assert_cmd::Command;
use predicates::prelude::*;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

fn get_example_path(name: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop(); // root
    path.push("example-lisp");
    path.push(name);
    path
}

fn dlisp_cmd() -> Command {
    cargo_bin_cmd!("dlisp")
}

fn write_temp_script(name: &str, content: &str) -> (TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().expect("failed to create tempdir");
    let script = dir.path().join(format!("{}.lisp", name));
    let output = dir.path().join(name);
    fs::write(&script, content).expect("failed to write script");
    (dir, script, output)
}

#[test]
fn file_logging_is_quiet_by_default_and_respects_rust_log() {
    let (dir, script, _) = write_temp_script("logging", "(defun main () (print 42))");
    let log = dir.path().join("dlisp/debug.log");
    for filter in [None, Some("debug")] {
        let mut command = dlisp_cmd();
        command
            .env("XDG_STATE_HOME", dir.path())
            .env_remove("RUST_LOG");
        if let Some(value) = filter {
            command.env("RUST_LOG", value);
        }
        command.arg(&script).assert().success().stdout("42\n");
        let text = fs::read_to_string(&log).unwrap();
        assert_eq!(text.contains("DEBUG"), filter.is_some());
        assert_eq!(text.contains("INFO"), filter.is_some());
    }
}

#[test]
fn test_hello_lisp() {
    let mut cmd = dlisp_cmd();
    let path = get_example_path("hello.lisp");

    cmd.arg(path)
        .assert()
        .success()
        .stdout(predicate::str::contains("Hello, DLisp!"))
        .stdout(predicate::str::contains("15"));
}

#[test]
fn test_factorial_lisp() {
    let mut cmd = dlisp_cmd();
    let path = get_example_path("factorial.lisp");

    cmd.arg(path)
        .assert()
        .success()
        .stdout(predicate::str::contains("120"))
        .stdout(predicate::str::contains("3628800"));
}

#[test]
fn test_main_entry_lisp() {
    let mut cmd = dlisp_cmd();
    let path = get_example_path("main_entry.lisp");

    cmd.arg(path)
        .assert()
        .success()
        .stdout(predicate::str::contains("Top level"))
        .stdout(predicate::str::contains("Hello from main!"));
}

#[test]
fn main_receives_an_empty_rest_list_even_with_script_arguments() {
    let (dir, script, output) = write_temp_script(
        "main_rest",
        "(defun main (&rest xs) (print xs) (print (script-args)))",
    );
    dlisp_cmd()
        .current_dir(dir.path())
        .arg(&script)
        .arg("example")
        .assert()
        .success()
        .stdout("nil\n(example)\n");
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success()
        .stderr("");
    Command::new(&output)
        .arg("example")
        .assert()
        .success()
        .stdout("nil\n(example)\n")
        .stderr("");
}

fn assert_aot_entry(source: &str, expected: &str) {
    let (_dir, script, output) = write_temp_script("entry", source);
    dlisp_cmd()
        .arg(&script)
        .assert()
        .success()
        .stdout(expected.to_owned());
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();
    Command::new(output)
        .assert()
        .success()
        .stdout(expected.to_owned());
}

#[test]
fn aot_entry_preserves_main_as_a_lisp_binding() {
    for (source, expected) in [
        ("(defun dlisp_user_main () 42) (defun main () (print (dlisp_user_main))) (defvar saved main) (saved) (main)", "42\n42\n42\n"),
        ("(defvar main (lambda () (print 17)))", "17\n"),
        ("(defun double (x) (+ x x))", ""),
        ("(when false (defvar main (lambda () (print :bad))))", ""),
        ("(defun main () (print 1)) (defvar old main) (defun main () (print 2)) (old)", "1\n2\n"),
    ] {
        assert_aot_entry(source, expected);
    }
}

#[test]
fn aot_entry_keeps_saved_functions_across_arity_changes() {
    assert_aot_entry(
        "(defun f () 1) (defvar old f) (defun g () (f 5))
         (defun f (n) (+ n 1)) (defvar second f)
         (print (old) (g) (second 6))
         (defun f (&rest xs) (count xs)) (print (f 1 2 3) (second 8) (old))",
        "1 6 7\n3 9 1\n",
    );
}

#[test]
fn aot_entry_respects_conditional_function_assignment() {
    assert_aot_entry(
        "(defun f () 1) (if false (setq f (lambda () 9)) nil)
         (print (f)) (when true (setq f (lambda () 2))) (print (f))",
        "1\n2\n",
    );
}

#[test]
fn aot_entry_tracks_function_assignments_inside_nested_forms() {
    assert_aot_entry(
        "(defun f () 1)
         (defun change () (if true (setq f (lambda () 9)) nil))
         (change) (print (f))
         (defun g () 2)
         (try (setq g (lambda () 3)) (catch e nil)) (print (g))
         (defun h () 4)
         (cond (true (setq h (lambda () 5)))) (print (h))
         (let ((h 1)) (setq h 7) (print h)) (print (h))",
        "9\n3\n5\n7\n5\n",
    );
}

#[test]
fn aot_entry_initializes_builtins_before_conditional_writes() {
    assert_aot_entry(
        "(print (+ 1 2) (abs -2))
         (try (setq + (lambda (x y) 99)) (catch e (print (error-value e))))
         (when true (setq abs (lambda (x) 10)))
         (print (+ 1 2) (abs -2))",
        "3 2\n99 10\n",
    );
}

#[test]
fn aot_entry_checks_direct_arity_at_runtime_in_argument_order() {
    assert_aot_entry(
        "(defun f (x) x) (defun g (x &rest xs) x)
         (defun probe ()
           (print (try (f (print :a) (print :b)) (catch e (error-value e))))
           (print (try (g) (catch e (error-value e))))
           (print (try (f (throw :first) (print :bad)) (catch e (error-value e))))
           (print (if false (f) 42))) (probe)",
        ":a\n:b\nFunction expects 1 arguments, got 2\nFunction expects at least 1 arguments, got 0\n:first\n42\n");
}

#[test]
fn aot_entry_resolves_unknown_names_at_the_point_of_use() {
    assert_aot_entry(
        "(defun probe () (absent (print :bad))) (defvar later (lambda () missing))
         (print (try (probe) (catch e (error-value e))))
         (print (try (later) (catch e (error-value e))))
         (print (try (other) (catch e :caught)))
         (print (try (setq unbound 1) (catch e (error-value e))))",
        "Undefined symbol: absent\nUndefined symbol: missing\n:caught\nUndefined variable 'unbound'\n",
    );
}

#[test]
fn aot_entry_diagnoses_unsupported_nested_definitions() {
    let (_dir, script, output) = write_temp_script(
        "nested_defun",
        "(print (try (defun f () 1) (f) (catch e (error-value e))))",
    );
    dlisp_cmd().arg(&script).assert().success().stdout("1\n");
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "AOT supports defun only at top level",
        ));
    assert!(!output.exists());
}

#[test]
fn aot_entry_rejects_an_empty_defun_body() {
    let (_dir, script, output) = write_temp_script("empty_body", "(defun f ()) (print :bad)");
    for compile in [false, true] {
        let mut cmd = dlisp_cmd();
        if compile {
            cmd.arg("compile").arg("-o").arg(&output);
        }
        cmd.arg(&script)
            .assert()
            .failure()
            .stdout("")
            .stderr(predicate::str::contains(
                "defun requires at least 3 arguments",
            ));
        assert!(!output.exists());
    }
}

#[test]
fn aot_rejects_required_main_parameters() {
    for source in [
        "(defun main (x) (print x))",
        "(defun main (x &rest xs) (print x))",
        "(defun main (x) (print x)) (defvar main 5)",
    ] {
        let (_dir, script, output) = write_temp_script("required_main", source);
        dlisp_cmd()
            .arg("compile")
            .arg(&script)
            .arg("-o")
            .arg(&output)
            .assert()
            .failure()
            .stderr(predicate::str::contains("main must accept zero arguments"));
        assert!(!output.exists());
    }
}

#[test]
fn script_arguments_do_not_interfere_with_cli_options_or_raw_args() {
    let (dir, script, _) = write_temp_script(
        "script_args",
        r#"
(print (= (script-args) (list "input.txt" "" "two words" "--flag" "--help" "compile" "--")))
(print (= (rest (rest (args))) (script-args)))
"#,
    );
    dlisp_cmd()
        .current_dir(dir.path())
        .arg(&script)
        .args([
            "input.txt",
            "",
            "two words",
            "--flag",
            "--help",
            "compile",
            "--",
        ])
        .assert()
        .success()
        .stdout("true\ntrue\n");
    fs::write(
        &script,
        r#"
(print (= (script-args) (list "--" "-n")))
(print (= (rest (rest (args))) (list "--" "--" "-n")))
"#,
    )
    .unwrap();
    dlisp_cmd()
        .current_dir(dir.path())
        .arg(&script)
        .args(["--", "--", "-n"])
        .assert()
        .success()
        .stdout("true\ntrue\n");
    fs::write(&script, "(print (= (script-args) (list)))").unwrap();
    dlisp_cmd().arg(&script).assert().success().stdout("true\n");
    fs::copy(&script, dir.path().join("-script.lisp")).unwrap();
    dlisp_cmd()
        .current_dir(dir.path())
        .args(["--", "-script.lisp"])
        .assert()
        .success()
        .stdout("true\n");
}

#[test]
fn repl_has_no_script_arguments() {
    let state = TempDir::new().unwrap();
    dlisp_cmd()
        .env("XDG_STATE_HOME", state.path())
        .write_stdin("(= (script-args) (list))\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("=> true\n"));
}

#[test]
fn repl_evaluates_multiline_input_once_and_records_one_history_entry_per_submission() {
    let state = TempDir::new().unwrap();
    let form = "(progn ; wrong ] } and \" in a comment\n  (print \"once\")\n  (= \"[(;\n)]\" \"[(;\n)]\"))";
    let form = format!("{form} ; trailing )");
    let quoted = "' ; a reader prefix continues after this comment ]\n  (7 8)";
    dlisp_cmd()
        .env("XDG_STATE_HOME", state.path())
        .write_stdin(format!("; [ comment only\n{form}\n{quoted}\n"))
        .assert()
        .success()
        .stdout(predicate::str::contains("once\n").count(1))
        .stdout(predicate::str::contains("=> true\n"))
        .stdout(predicate::str::contains("=> (7 8)\n"))
        .stderr("");

    let mut editor = rustyline::DefaultEditor::new().unwrap();
    editor
        .load_history(&state.path().join("dlisp/history.txt"))
        .unwrap();
    assert_eq!(
        editor.history().into_iter().collect::<Vec<_>>(),
        ["; [ comment only", form.as_str(), quoted]
    );
}

#[test]
fn repl_reports_mismatched_delimiters_and_unfinished_eof_without_evaluating_the_prefix() {
    let state = TempDir::new().unwrap();
    dlisp_cmd()
        .env("XDG_STATE_HOME", state.path())
        .write_stdin(")\n(print \"discarded\") (list\n ]\n(+ 4 5)\n(print \"unfinished\") '\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("=> 9\n"))
        .stdout(predicate::str::contains("discarded").not())
        .stdout(predicate::str::contains("unfinished").not())
        .stderr(predicate::str::contains("<repl>:1:1: Parse Error:"))
        .stderr(predicate::str::contains("<repl>:2:2: Parse Error:"))
        .stderr(predicate::str::contains(" ]\n ^"))
        .stderr(predicate::str::contains("<repl>:1:23: Parse Error:"))
        .stderr(predicate::str::contains("end of input"));
}

#[test]
fn repl_unquote_splicing_waits_for_its_operand_and_reports_eof() {
    let state = TempDir::new().unwrap();
    dlisp_cmd()
        .env("XDG_STATE_HOME", state.path())
        .write_stdin("',@\n(7 8)\n,@\n")
        .assert()
        .success()
        // Rustyline prints prompts for unsupported terminals even with piped stdin.
        .stdout(
            predicate::eq("Welcome to dlisp v0.1.0\n=> (unquote-splicing (7 8))\nCTRL-D\n").or(
                predicate::eq(concat!(
                    "Welcome to dlisp v0.1.0\n",
                    "🐕️> ... => (unquote-splicing (7 8))\n",
                    "🐕️> ... CTRL-D\n"
                )),
            ),
        )
        .stderr(predicate::str::contains("<repl>:1:3: Parse Error:").count(1))
        .stderr(predicate::str::contains(
            "<repl>:1:3: Parse Error: found end of input",
        ))
        .stderr(predicate::str::contains("\n,@\n  ^\n"));

    let mut editor = rustyline::DefaultEditor::new().unwrap();
    editor
        .load_history(&state.path().join("dlisp/history.txt"))
        .unwrap();
    assert_eq!(
        editor.history().into_iter().collect::<Vec<_>>(),
        ["',@\n(7 8)"]
    );
}

#[test]
fn file_and_compile_parse_diagnostics_report_utf8_source_and_keep_exit_status() {
    let (_dir, script, output) =
        write_temp_script("構文 error", "(print \"discarded\")\r\n(list \"猫\" ]\r\n");
    let location = format!("{}:2:11: Parse Error:", script.display());
    for compile in [false, true] {
        let mut cmd = dlisp_cmd();
        if compile {
            cmd.arg("compile");
        }
        cmd.arg(&script);
        if compile {
            cmd.arg("-o").arg(&output);
        }
        cmd.assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(location.as_str()))
            .stderr(predicate::str::contains("(list \"猫\" ]\n           ^"));
    }
    assert!(!output.exists());
    assert!(!script.with_extension("o").exists());
}

#[test]
fn parse_diagnostics_escape_terminal_controls_and_preserve_the_caret() {
    let (_dir, script, _) = write_temp_script(
        "control_characters",
        "; line one\r\n\t(list \"猫\rabc\" \u{1b}[2J)\r\n",
    );
    dlisp_cmd()
        .arg(&script)
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains(":2:16: Parse Error:"))
        .stderr(predicate::str::contains(r"\u{1b}").count(2))
        .stderr(predicate::str::contains("\u{1b}").not())
        .stderr(predicate::str::contains('\r').not())
        .stderr(predicate::str::contains(
            "\t(list \"猫\\rabc\" \\u{1b}[2J)\n\t                ^",
        ));
}

#[cfg(unix)]
#[test]
fn parse_diagnostics_escape_controls_in_the_filename() {
    let (_dir, script, _) = write_temp_script("line\nbreak\u{1b}", ")");
    dlisp_cmd()
        .arg(&script)
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            r"line\nbreak\u{1b}.lisp:1:1: Parse Error:",
        ))
        .stderr(predicate::str::contains("\u{1b}").not());
}

#[test]
fn parse_diagnostics_for_required_or_loaded_files_identify_the_inner_source() {
    let (dir, script, output) = write_temp_script("outer", "(require \"./bad.lisp\")");
    let inner = dir.path().join("bad.lisp");
    fs::write(&inner, "; line one\n(list \"猫\" ]\n").unwrap();
    let required_diagnostic = format!(
        "{}:2:11: Parse Error:",
        inner.canonicalize().unwrap().display()
    );
    let loaded_diagnostic = format!(
        "{}:2:11: Parse Error:",
        dir.path()
            .canonicalize()
            .unwrap()
            .join("./bad.lisp")
            .display()
    );

    for (form, compile, context, diagnostic) in [
        ("require", false, "required file", &required_diagnostic),
        ("require", true, "required file", &required_diagnostic),
        ("load", false, "loaded file", &loaded_diagnostic),
    ] {
        fs::write(&script, format!("({form} \"./bad.lisp\")")).unwrap();
        let mut cmd = dlisp_cmd();
        if compile {
            cmd.arg("compile");
        }
        cmd.arg(&script);
        if compile {
            cmd.arg("-o").arg(&output);
        }
        cmd.assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(context))
            .stderr(predicate::str::contains(diagnostic.as_str()).count(1))
            .stderr(predicate::str::contains("(list \"猫\" ]\n           ^"));
    }
    assert!(!output.exists());

    for (form, diagnostic) in [
        ("load", &loaded_diagnostic),
        ("require", &required_diagnostic),
    ] {
        fs::write(
            &script,
            format!("(try ({form} \"./bad.lisp\") (catch e (print (error-value e))))"),
        )
        .unwrap();
        dlisp_cmd()
            .arg(&script)
            .assert()
            .success()
            .stdout(predicate::str::contains(diagnostic.as_str()).count(1))
            .stderr("");
    }
}

#[test]
fn file_and_compiled_execution_accept_a_multiline_reader_prefix() {
    let (_dir, script, output) = write_temp_script(
        "multiline_quote",
        "(defun main () (print (car '\n ; quoted list below\n (5 9))))",
    );
    dlisp_cmd().arg(&script).assert().success().stdout("5\n");
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();
    Command::new(&output).assert().success().stdout("5\n");
}

#[test]
fn write_file_does_not_truncate_nul_in_compiled_string_literals() {
    let (dir, script, output) = write_temp_script(
        "nul_string",
        "(defun write-nul () (write-file \"data\" \"a\0b\")\n\
         (try (write-file \"data\0suffix\" \"wrong file\") (catch e (print (error? e)))))\n\
         (defun probe () (print \"ready\"))\n\
         (defun main () (write-nul) (probe))",
    );
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .failure()
        .stderr(predicate::str::contains("string literal contains NUL"));
    assert!(!output.exists());
    dlisp_cmd()
        .arg(&script)
        .current_dir(dir.path())
        .assert()
        .success()
        .stdout("true\nready\n")
        .stderr("");
    assert_eq!(fs::read(dir.path().join("data")).unwrap(), b"a\0b");
}

#[test]
fn test_fib_lisp() {
    let mut cmd = dlisp_cmd();
    let path = get_example_path("fib.lisp");

    // fib 10 = 55
    cmd.arg(path)
        .assert()
        .success()
        .stdout(predicate::str::contains("55"));
}

#[test]
fn test_macros_lisp() {
    let mut cmd = dlisp_cmd();
    let path = get_example_path("macros.lisp");

    cmd.arg(path)
        .assert()
        .success()
        .stdout(predicate::str::contains("10 is greater than 5!"))
        .stdout(predicate::str::contains("1 is NOT equal to 2!"))
        .stdout(predicate::str::contains("100"))
        .stdout(predicate::str::contains("Recursive macro expansion works!"));
}

#[test]
fn test_spawn_lisp() {
    let mut cmd = dlisp_cmd();
    let path = get_example_path("spawn.lisp");

    cmd.arg(path)
        .assert()
        .success()
        .stdout(predicate::str::contains("Task 1 finished"))
        .stdout(predicate::str::contains("Task 2 finished"))
        .stdout(predicate::str::contains("Main done."));
}

#[test]
fn test_error_lisp() {
    let mut cmd = dlisp_cmd();
    let path = get_example_path("error.lisp");

    cmd.arg(path).assert().failure().code(1);
}

#[test]
fn test_compile_error() {
    let mut cmd = dlisp_cmd();
    let path = get_example_path("error.lisp");

    // We expect compilation to fail because of undefined function or similar issues
    // caught during compilation phase if the compiler supports it, or maybe it succeeds
    // and runtime fails.
    // If the compiler is simple and allows any symbol as function call, it might succeed compilation.
    // But let's check `AOTCompiler` behavior or just try running it first.
    // Actually, let's verify if `dlisp compile` fails on `error.lisp` first manually.
    cmd.arg("compile").arg(path).assert().failure().code(1);
}

#[test]
fn test_syntax_error() {
    let path = get_example_path("syntax_error.lisp");

    // Interpreter
    let mut cmd = dlisp_cmd();
    cmd.arg(path.clone()).assert().failure().code(1);

    // Compiler
    let mut cmd = dlisp_cmd();
    cmd.arg("compile").arg(path).assert().failure().code(1);
}

#[test]
fn compile_preserves_adjacent_objects_and_handles_parallel_builds() {
    let (dir, script, _) = write_temp_script("program", "(print 42)");
    let object = script.with_extension("o");
    fs::write(&object, b"existing object").unwrap();
    let builds: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|name| {
            let output = dir.path().join(name);
            let child = std::process::Command::new(env!("CARGO_BIN_EXE_dlisp"))
                .arg("compile")
                .arg(&script)
                .arg("-o")
                .arg(&output)
                .spawn()
                .unwrap();
            (child, output)
        })
        .collect();
    for (mut child, output) in builds {
        assert!(child.wait().unwrap().success());
        Command::new(output).assert().success().stdout("42\n");
    }
    assert_eq!(fs::read(object).unwrap(), b"existing object");
}

#[test]
fn compile_preserves_source_when_output_aliases_it() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("script");
    let alias = dir.path().join("alias");
    fs::write(&source, "(print 42)").unwrap();
    fs::hard_link(&source, &alias).unwrap();
    for output in [None, Some(&source), Some(&alias)] {
        let mut cmd = dlisp_cmd();
        cmd.current_dir(dir.path()).args(["compile", "script"]);
        if let Some(path) = output {
            cmd.arg("-o").arg(path);
        }
        cmd.assert()
            .code(1)
            .stderr(predicate::str::contains("same file"));
        assert_eq!(fs::read(&source).unwrap(), b"(print 42)");
    }
}

#[test]
fn compile_preserves_transitive_module_sources_and_aliases() {
    for (entry, middle, leaf) in [
        (
            r#"(import "lib/middle.lisp" :as m) (print m/n)"#,
            r#"(import "../program" :as dep) (defvar n 42) (export n)"#,
            "(defvar x 1) (export x)",
        ),
        (
            r#"(require "./lib/middle.lisp") (print (f))"#,
            r#"(require "../program")"#,
            "(defun f () 42)",
        ),
    ] {
        let (dir, script, default_output) = write_temp_script("program", entry);
        fs::create_dir(dir.path().join("lib")).unwrap();
        let direct = dir.path().join("lib/middle.lisp");
        let alias = dir.path().join("alias");
        fs::write(&direct, middle).unwrap();
        fs::write(&default_output, leaf).unwrap();
        fs::hard_link(&default_output, &alias).unwrap();
        for output in [None, Some(&alias), Some(&direct)] {
            let mut cmd = dlisp_cmd();
            cmd.current_dir(dir.path()).arg("compile").arg(&script);
            if let Some(path) = output {
                cmd.arg("-o").arg(path);
            }
            cmd.assert()
                .code(1)
                .stderr(predicate::str::contains("same file"));
            assert_eq!(fs::read_to_string(&direct).unwrap(), middle);
            assert_eq!(fs::read_to_string(&default_output).unwrap(), leaf);
            assert_eq!(fs::read_to_string(&alias).unwrap(), leaf);
        }
    }
}

// The test needs a filesystem that accepts non-UTF-8 names.
#[cfg(target_os = "linux")]
#[test]
fn require_distinguishes_paths_with_the_same_lossy_display() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    let (dir, script, _) = write_temp_script(
        "entry",
        "(require \"./alias.lisp\") (require \"./\u{fffd}.lisp\")",
    );
    let first = dir.path().join(OsStr::from_bytes(b"\xff.lisp"));
    let second = dir.path().join("\u{fffd}.lisp");
    fs::write(&first, "(defun base () 40)").unwrap();
    symlink(&first, dir.path().join("alias.lisp")).unwrap();
    let source = "(print (+ (base) 2))";
    fs::write(&second, source).unwrap();

    dlisp_cmd().arg(&script).assert().success().stdout("42\n");
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&second)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("same file"));
    assert_eq!(fs::read_to_string(&second).unwrap(), source);
}

#[test]
fn compile_preserves_sources_read_during_macro_expansion() {
    for op in ["require", "load"] {
        let (dir, script, _) = write_temp_script(
            "entry",
            &format!(r#"(defmacro number () ({op} "./dep.lisp")) (print (number))"#),
        );
        let dep = dir.path().join("dep.lisp");
        fs::write(&dep, "42").unwrap();
        dlisp_cmd()
            .arg("compile")
            .arg(&script)
            .arg("-o")
            .arg(&dep)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("same file"));
        assert_eq!(fs::read_to_string(dep).unwrap(), "42");
    }
}

#[test]
fn compile_preserves_existing_files_if_link_fails() {
    let (dir, script, _) = write_temp_script("broken", "(print 42)");
    let object = script.with_extension("o");
    fs::write(&object, b"existing object").unwrap();
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(dir.path())
        .assert()
        .failure();
    assert_eq!(fs::read(object).unwrap(), b"existing object");
}

#[test]
fn top_level_setq_requires_an_existing_binding() {
    for source in [
        "(defvar typo) (setq typo 42)",
        "(setq typo 42) (print typo)",
        "(setq typo 42) (defmacro typo () 1)",
        "(setq typo 42) (defvar typo 1)",
        "(defvar found 0) (setq found 3 typo 4)",
    ] {
        let (_dir, script, output) = write_temp_script("unbound", source);
        for compile in [false, true] {
            let mut cmd = dlisp_cmd();
            if compile {
                cmd.arg("compile").arg("-o").arg(&output);
            }
            cmd.arg(&script)
                .assert()
                .failure()
                .stderr(predicate::str::contains("Undefined variable 'typo'"));
            assert!(!output.exists());
        }
    }
}

#[test]
fn top_level_setq_respects_sequential_definitions_and_macros() {
    for source in [
        "(setq live (progn (defvar live 1) 2)) (print live)",
        "(progn (do (defvar live 1))) (setq live 2) (print live)",
        "(if true (defvar live 1) nil) (setq live 2) (print live)",
        "(when true (defvar live (if false 1))) (setq live 2) (print live)",
        "(when true (defvar live (spawn (lambda () 1)))) (setq live 2) (print live)",
        "(defmacro live () 1) (setq live 2) (print live)",
    ] {
        let (_dir, script, output) = write_temp_script("sequential", source);
        dlisp_cmd().arg(&script).assert().success().stdout("2\n");
        dlisp_cmd()
            .arg("compile")
            .arg(&script)
            .arg("-o")
            .arg(&output)
            .assert()
            .success();
        Command::new(&output).assert().success().stdout("2\n");
    }
}

#[test]
fn setq_checks_conditionally_initialized_globals_at_runtime() {
    let (_dir, script, output) = write_temp_script(
        "conditional",
        "(defvar enabled false)
         (when enabled (defvar live 1))
         (print (try (setq live 2) (catch e (error-value e))))",
    );
    let expected = "Undefined variable 'live'\n";
    dlisp_cmd().arg(&script).assert().success().stdout(expected);
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();
    Command::new(&output).assert().success().stdout(expected);
}

#[test]
fn captured_assignments_cannot_initialize_skipped_globals() {
    let (_dir, script, output) = write_temp_script(
        "conditional_closure",
        "(when false (defvar live 1))
         (defvar change (lambda () (setq live 2)))
         (print (try (change) (catch e (error-value e))))
         (let* ((live 4) (set-local (lambda () (setq live 5))))
           (set-local) (print live))
         (print (try (setq live 3) (catch e (error-value e))))",
    );
    let expected = "Undefined variable 'live'\n5\nUndefined variable 'live'\n";
    dlisp_cmd().arg(&script).assert().success().stdout(expected);
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();
    Command::new(&output).assert().success().stdout(expected);
}

#[test]
fn reassignable_main_keeps_its_lisp_name() {
    for (source, expected) in [
        ("(defun main () (print 1)) (setq main nil)", ""),
        (
            r#"(defun type-of (x) "no") (defun main () (print 1))
             (setq main (lambda () (print 2)))"#,
            "2\n",
        ),
        (
            "(defun main () (print 42)) (defvar dlisp_user_main 1)",
            "42\n",
        ),
        (
            "(defun main () (print 1))
          (defvar saved main)
          (setq main (lambda () (print 2))) (saved)",
            "1\n2\n",
        ),
    ] {
        let (_dir, script, output) = write_temp_script("main_binding", source);
        dlisp_cmd()
            .arg(&script)
            .assert()
            .success()
            .stdout(expected)
            .stderr("");
        dlisp_cmd()
            .arg("compile")
            .arg(&script)
            .arg("-o")
            .arg(&output)
            .assert()
            .success();
        Command::new(&output)
            .assert()
            .success()
            .stdout(expected)
            .stderr("");
    }
}

#[test]
fn aot_respects_definition_order_before_arguments_and_side_effects() {
    let (_dir, script, output) = write_temp_script(
        "definition_order",
        r#"
        (defun helper () (later (print :unexpected-arg)))
        (defvar saved (lambda () (later 8)))
        (print (try (later (print :unexpected-arg)) (catch e (error-value e))))
        (print (try later (catch e :missing-value)))
        (print (try (helper) (catch e :missing-helper)))
        (print (try (saved) (catch e :missing-closure)))
        (defun later (x) (print :ran) (+ x 1))
        (print (later 41) (saved))
        (when false (defvar x 0))
        (defun shadow (x) (defvar x (print :unexpected-init)) x)
        (print (shadow 5))
        (defun capture (x) ((lambda () (defvar x (print :unexpected-capture)))))
        (capture 6)
        (print (try x (catch e :unbound)))
        (defun before () (only-helper))
        (print (try (before) (catch e :early)))
        (defun only-helper () 33)
        (defun dlisp_global_later () 9)
        (print (before) (dlisp_global_later))
        (let ((x 1)) ((lambda () (defvar x (never-defined)))))
        (let ((x 2)) ((lambda () (defvar x (eval 'never-defined)))))
        (print :ok)
    "#,
    );
    let expected = "Undefined symbol: later\n:missing-value\n:missing-helper\n:missing-closure\n:ran\n:ran\n42 9\n5\n:unbound\n:early\n33 9\n:ok\n";
    dlisp_cmd().arg(&script).assert().success().stdout(expected);
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();
    Command::new(output).assert().success().stdout(expected);
}

#[test]
fn top_level_setq_preserves_the_existing_function_until_assignment() {
    let (_dir, script, output) = write_temp_script(
        "rebind",
        r#"(defun f (n &rest extra) (+ n (count extra)))
           (print (f 2 3))
           (defvar original f)
           (defvar current (lambda () (f 1)))
           (print (current))
           (setq f (let ((prev f)) (lambda (x) (+ (prev x) 10))))
           (print (f 2))
           (print (current))
           (print (original 3 4 5))"#,
    );
    let expected = "3\n1\n12\n11\n5\n";
    dlisp_cmd()
        .arg(&script)
        .assert()
        .success()
        .stdout(expected)
        .stderr("");
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();
    Command::new(&output)
        .assert()
        .success()
        .stdout(expected)
        .stderr("");
}

#[test]
fn top_level_setq_can_replace_existing_functions() {
    let (_dir, script, output) = write_temp_script(
        "rebind",
        "(defun f () 1) (setq f (lambda () 2))
         (setq string-length (lambda (x) x)) (print (string-length (f)))",
    );
    dlisp_cmd().arg(&script).assert().success().stdout("2\n");
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();
    Command::new(&output).assert().success().stdout("2\n");
}

#[test]
fn test_compile_executes_top_level_and_global_state() {
    let (_dir, script, output) = write_temp_script(
        "compiled_globals",
        r#"
(defvar greeting "hello from global")
(setq greeting "hello from setq")
(print "Top level init")

(defun main ()
  (print greeting))
"#,
    );

    let mut compile_cmd = dlisp_cmd();
    compile_cmd
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();

    Command::new(&output)
        .assert()
        .success()
        .stdout(predicate::str::contains("Top level init"))
        .stdout(predicate::str::contains("hello from setq"));
}

#[test]
fn test_compile_supports_rest_let_star_destructure_and_collection_parity() {
    let (_dir, script, output) = write_temp_script(
        "compiled_surface_parity",
        r#"
(defun summarize (head &rest tail)
  (print head)
  (print tail))

(defun main ()
  (let* ((parts '(10 20 30))
         ((first &rest rest) parts)
         (picked (get {:a 1} :missing 99))
         (lst (conj '(1 2) 3 4)))
    (summarize first picked)
    (print rest)
    (print lst)))
"#,
    );

    let mut compile_cmd = dlisp_cmd();
    compile_cmd
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();

    Command::new(&output)
        .assert()
        .success()
        .stdout(predicate::str::contains("10"))
        .stdout(predicate::str::contains("(99)"))
        .stdout(predicate::str::contains("(20 30)"))
        .stdout(predicate::str::contains("(4 3 1 2)"));
}

#[test]
fn test_compile_supports_vector_literals_and_collection_parity() {
    // Regression: AOT used to panic while lowering `(vector ...)`, and
    // map/filter/reduce/nth/= diverged from the interpreter for vectors/lists.
    let (_dir, script, output) = write_temp_script(
        "compiled_vector_parity",
        r#"
(defun map-inc (xs)
  (map (lambda (x) (+ x 1)) xs))

(defun sum (xs)
  (reduce (lambda (a b) (+ a b)) 0 xs))

(defun main ()
  (print (vector 1 2 3))
  (print (map-inc (vector 1 2 3)))
  (print (sum (vector 1 2 3)))
  (print (= (list 1 2) (list 1 2)))
  (print (nth (list 7 8 9) 1)))
"#,
    );

    let mut compile_cmd = dlisp_cmd();
    compile_cmd
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();

    Command::new(&output)
        .assert()
        .success()
        .stdout(predicate::str::contains("[1 2 3]"))
        .stdout(predicate::str::contains("[2 3 4]"))
        .stdout(predicate::str::contains("6"))
        .stdout(predicate::str::contains("true"))
        .stdout(predicate::str::contains("8"));
}

#[test]
fn spawn_argument_effects_are_visible_to_the_jit_return_check() {
    let (_dir, script, binary) = write_temp_script(
        "spawn_return",
        r#"(defun sink (value) 0)
           (defun assigned ()
             (let ((x nil)) (spawn sink (setq x (lambda () 7))) x))
           (defun thrown ()
             (try (spawn sink (throw (lambda () 8))) (catch e (error-value e))))
           (let ((f (assigned)) (g (thrown))) (print (f)) (print (g)))"#,
    );
    let expected = "7\n8\n";
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&script)
        .assert()
        .success()
        .stdout(expected)
        .stderr(predicate::str::contains("interpreter boundary: closure-bearing return").count(2));
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn test_compile_supports_loops_and_higher_order_predicates() {
    // while/dotimes/dolist and some/every/find/for-each must compile to
    // native code with interpreter-identical results.
    let (_dir, script, output) = write_temp_script(
        "compiled_loops_parity",
        r#"
(defun w-sum (n)
  (let ((acc 0) (i 0))
    (while (< i n)
      (setq acc (+ acc i))
      (setq i (+ i 1)))
    acc))

(defun d-accum (n)
  (let ((acc 0))
    (dotimes (k n)
      (setq acc (+ acc k)))
    acc))

(defun dl-sum (xs)
  (let ((acc 0))
    (dolist (x xs)
      (setq acc (+ acc x)))
    acc))

(defun main ()
  (print (w-sum 5))
  (print (d-accum 5))
  (print (dl-sum '(1 2 3)))
  (print (dl-sum [4 5]))
  (print (some (lambda (x) (- x 2)) '(5 6)))
  (print (every (lambda (x) (> x 0)) '(1 2 3)))
  (print (find (lambda (x) (> x 2)) '(1 2 3 4)))
  (print (for-each (lambda (x) x) '(1 2 3))))
"#,
    );

    let mut compile_cmd = dlisp_cmd();
    compile_cmd
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();

    Command::new(&output)
        .assert()
        .success()
        .stdout(predicate::str::contains("10"))
        .stdout(predicate::str::contains("6"))
        .stdout(predicate::str::contains("9"))
        .stdout(predicate::str::contains("3"))
        .stdout(predicate::str::contains("true"))
        .stdout(predicate::str::contains("nil"));
}

#[test]
fn test_script_supports_require_core() {
    let (_dir, script, _output) = write_temp_script(
        "require_core_script",
        r#"
(require "core")
(print (inc 4))
(print (when-let (x 6) (inc x)))
"#,
    );

    let mut cmd = dlisp_cmd();
    cmd.arg(&script)
        .assert()
        .success()
        .stdout(predicate::str::contains("5"))
        .stdout(predicate::str::contains("7"));
}

#[test]
fn test_script_supports_relative_file_require() {
    let (dir, script, _output) = write_temp_script(
        "require_file_script",
        r#"
(require "./lib/math.lisp")

(defun main ()
  (print (triple 4)))
"#,
    );
    let lib_dir = dir.path().join("lib");
    fs::create_dir_all(&lib_dir).expect("failed to create lib dir");
    fs::write(
        lib_dir.join("math.lisp"),
        r#"
(defun triple (x) (* x 3))
"#,
    )
    .expect("failed to write required file");

    let mut cmd = dlisp_cmd();
    cmd.arg(&script)
        .assert()
        .success()
        .stdout(predicate::str::contains("12"));
}

#[test]
fn require_skips_reparsing_a_loaded_file_in_script_and_compiler() {
    let (dir, script, output) = write_temp_script(
        "cached",
        r#"(require "./dep.lisp")
           (defmacro change-source () (write-file "dep.lisp" "(") nil)
           (change-source)
           (require "././dep.lisp")
           (print (answer))"#,
    );
    let dep = dir.path().join("dep.lisp");
    for compile in [false, true] {
        fs::write(&dep, "(defun answer () 42)").unwrap();
        let mut cmd = dlisp_cmd();
        cmd.current_dir(dir.path());
        if compile {
            cmd.arg("compile")
                .arg(&script)
                .arg("-o")
                .arg(&output)
                .assert()
                .success();
            Command::new(&output).assert().success().stdout("42\n");
        } else {
            cmd.arg(&script).assert().success().stdout("42\n");
        }
        assert_eq!(fs::read_to_string(&dep).unwrap(), "(");
    }
}

#[test]
fn test_compile_supports_require_core() {
    let (_dir, script, output) = write_temp_script(
        "require_core_compiled",
        r#"
(require "core")

(defun main ()
  (print (inc 4))
  (print (when-let (x 6) (inc x)))
  (print (get (group-by (lambda (x) (% x 2)) [5 2 3 4 1]) 1)))
"#,
    );

    let mut compile_cmd = dlisp_cmd();
    compile_cmd
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();

    Command::new(&output)
        .assert()
        .success()
        .stdout("5\n7\n(5 3 1)\n");
}

#[test]
fn test_compile_supports_relative_file_require_with_macro() {
    let (dir, script, output) = write_temp_script(
        "require_file_compiled",
        r#"
(require "./lib/macros.lisp")

(defun main ()
  (print (twice (plus-one 6))))
"#,
    );
    let lib_dir = dir.path().join("lib");
    fs::create_dir_all(&lib_dir).expect("failed to create lib dir");
    fs::write(
        lib_dir.join("macros.lisp"),
        r#"
(defun macro-add-one (x)
  (list '+ x 1))

(defmacro plus-one (x)
  (macro-add-one x))

(defun twice (x)
  (* x 2))
"#,
    )
    .expect("failed to write required file");

    let mut compile_cmd = dlisp_cmd();
    compile_cmd
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();

    Command::new(&output)
        .assert()
        .success()
        .stdout(predicate::str::contains("14"));
}

#[test]
fn test_compile_supports_phase4_control_surface() {
    let (_dir, script, output) = write_temp_script(
        "compiled_phase4_surface",
        r#"
(require "core")

(defun main ()
  (print
    (progn
      (when true
        (print (list 1 2)))
      (unless false
        (print (first (cons 9 (list 8)))))
      (cond
        ((and (positive? 3) (not nil))
          (rest (list 1 2 3)))
        (true
          (list 0)))))
  (print (cons 11 22))
  (print (when-let (x 4) (inc x))))
"#,
    );

    let mut compile_cmd = dlisp_cmd();
    compile_cmd
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();

    Command::new(&output)
        .assert()
        .success()
        .stdout(predicate::str::contains("(1 2)"))
        .stdout(predicate::str::contains("9"))
        .stdout(predicate::str::contains("(2 3)"))
        .stdout(predicate::str::contains("(11 22)"))
        .stdout(predicate::str::contains("5"));
}

#[test]
fn test_compile_try_throw() {
    let (_dir, script, output) = write_temp_script(
        "compiled_try_throw",
        r#"
(defun thrower (v) (throw v))

(defun main ()
  (print (try (thrower "deep") (catch e (string-append "caught: " (error-value e)))))
  (print (try (+ 1 1) (catch e :never)))
  (print (try (thrower 99) (catch e (+ (error-value e) 1))))
  (print (type-of (try (thrower :kw) (catch e e))))
  (print (error? (try (thrower "x") (catch e e)))))
"#,
    );

    let mut compile_cmd = dlisp_cmd();
    compile_cmd
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();

    Command::new(&output)
        .assert()
        .success()
        .stdout(predicate::str::contains("caught: deep"))
        .stdout(predicate::str::contains("2"))
        .stdout(predicate::str::contains("100"))
        .stdout(predicate::str::contains("error"))
        .stdout(predicate::str::contains("true"));
}

#[test]
fn test_compile_try_throw_across_functions_and_loop() {
    let (_dir, script, output) = write_temp_script(
        "compiled_try_throw_boundary",
        r#"
(defun throw-if-negative (n) (if (< n 0) (throw :negative) (* n n)))
(defun safe-sq (n) (try (throw-if-negative n) (catch e (error-value e))))

(defun main ()
  (print (safe-sq 5))
  (print (safe-sq -3))
  (let ((g (lambda () (throw :from-lambda))))
    (print (try (g) (catch e (error-value e)))))
  (let ((i 0) (caught 0))
    (while (< i 10)
      (try (if (= (% i 2) 0) (throw :even) i) (catch e (setq caught (+ caught 1))))
      (setq i (+ i 1)))
    (print caught)))
"#,
    );

    let mut compile_cmd = dlisp_cmd();
    compile_cmd
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();

    Command::new(&output)
        .assert()
        .success()
        .stdout(predicate::str::contains("25"))
        .stdout(predicate::str::contains(":negative"))
        .stdout(predicate::str::contains(":from-lambda"))
        .stdout(predicate::str::contains("5"));
}

#[test]
fn test_compile_uncaught_throw_exits_nonzero() {
    // An uncaught throw escaping main must fail the compiled program the
    // same way the interpreter fails the script (nonzero exit), not exit 0
    // silently.
    let (_dir, script, output) = write_temp_script(
        "compiled_uncaught_throw",
        r#"
(defun main ()
  (print :before)
  (throw :boom)
  (print :after))
"#,
    );

    let mut compile_cmd = dlisp_cmd();
    compile_cmd
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();

    Command::new(&output)
        .assert()
        .failure()
        .stdout(predicate::str::contains(":before"))
        .stdout(predicate::str::contains(":after").not());
}

fn check_cmd(dir: &TempDir) -> Command {
    let mut cmd = dlisp_cmd();
    cmd.current_dir(dir.path())
        .env("HOME", dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .arg("--check");
    cmd
}

#[test]
fn check_only_parses_without_creating_files_or_state() {
    let (dir, _, _) = write_temp_script(
        "probe",
        r#"
        (write-file "evaluated" "unexpected")
        (print "unexpected")
        (defmacro expand () (write-file "expanded" "unexpected"))
        (expand)
        (require "missing.lisp")
        (load "missing.lisp")
        (undefined-name (+ 1 "text"))
        (defun main () (write-file "called" "unexpected"))
    "#,
    );
    check_cmd(&dir)
        .arg("probe.lisp")
        .assert()
        .success()
        .stdout("")
        .stderr("");
    let output = check_cmd(&dir)
        .args(["probe.lisp", "--format", "json"])
        .assert()
        .success()
        .stderr("");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.get_output().stdout).unwrap(),
        serde_json::json!({"version": 1, "file": "probe.lisp", "diagnostics": []})
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn check_reports_unicode_crlf_and_eof() {
    let (dir, script, _) = write_temp_script("構文", "; 猫\r\n(list \"猫\" ]\r\n");
    check_cmd(&dir)
        .args(["構文.lisp", "--format", "text"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("構文.lisp:2:11: Parse Error:"))
        .stderr(predicate::str::contains("(list \"猫\" ]\n           ^"));
    for (source, start, end, line, column) in [
        ("; 猫\r\n(list \"猫\" ]\r\n", 19, 20, 2, 11),
        ("(猫\r\n", 6, 6, 2, 1),
    ] {
        fs::write(&script, source).unwrap();
        let output = check_cmd(&dir)
            .args(["構文.lisp", "--format", "json"])
            .assert()
            .code(1)
            .stderr("");
        let report: serde_json::Value =
            serde_json::from_slice(&output.get_output().stdout).unwrap();
        let message = report["diagnostics"][0]["message"].as_str().unwrap();
        assert!(!message.is_empty());
        assert_eq!(
            report,
            serde_json::json!({"version":1,"file":"構文.lisp","diagnostics":[{
                "code":"parse_error", "message":message, "byte_start":start, "byte_end":end,
                "line":line, "column":column
            }]})
        );
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn check_reports_read_errors_without_source_positions() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("invalid"), [0xff]).unwrap();
    for file in ["missing", "invalid"] {
        let output = check_cmd(&dir)
            .args([file, "--format", "json"])
            .assert()
            .code(1)
            .stderr("");
        let report: serde_json::Value =
            serde_json::from_slice(&output.get_output().stdout).unwrap();
        let message = report["diagnostics"][0]["message"].as_str().unwrap();
        assert!(!message.is_empty());
        assert_eq!(
            report,
            serde_json::json!({"version":1,"file":file,"diagnostics":[{
                "code":"read_error", "message":message, "byte_start":null, "byte_end":null,
                "line":null, "column":null
            }]})
        );
    }
    check_cmd(&dir)
        .arg("missing")
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("missing"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn check_usage_and_script_argument_boundaries() {
    let (dir, _, _) = write_temp_script(
        "args",
        r#"(print (= (script-args) (list "--check" "--format" "json")))"#,
    );
    for args in [
        vec!["--check"],
        vec!["--check", "args.lisp", "extra"],
        vec!["--check", "args.lisp", "--format", "xml"],
        vec!["--format", "json"],
        vec!["--check", "args.lisp", "--explain-jit"],
        vec!["--explain-jit", "--check", "args.lisp"],
    ] {
        dlisp_cmd()
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .args(args)
            .assert()
            .code(2)
            .stdout("");
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    for prefix in [vec![], vec!["--explain-jit"]] {
        dlisp_cmd()
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .args(prefix)
            .args(["args.lisp", "--check", "--format", "json"])
            .assert()
            .success()
            .stdout("true\n")
            .stderr("");
    }
    fs::write(dir.path().join("--check"), "(print 17)").unwrap();
    dlisp_cmd()
        .current_dir(dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .args(["--", "--check"])
        .assert()
        .success()
        .stdout("17\n")
        .stderr("");
    dlisp_cmd()
        .args(["help", "compile"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--release"));
}

#[test]
fn runtime_location_tracks_executed_forms_and_display_width() {
    let (_dir, script, _) = write_temp_script("日本語", "; 未定義\r\n\"猫\" 未定義\r\n");
    dlisp_cmd()
        .arg(&script)
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains(
            "日本語.lisp:2:5: Error: Undefined symbol: 未定義\n\"猫\" 未定義\n     ^",
        ));
    fs::write(
        &script,
        "(try (+ 1 \"a\") (catch e (print (error-value e))))\n  (+ 1 \"a\")",
    )
    .unwrap();
    dlisp_cmd()
        .arg(&script)
        .assert()
        .code(1)
        .stdout("Arguments must be numbers\n")
        .stderr(predicate::str::contains(
            "日本語.lisp:2:3: Error: Arguments must be numbers",
        ));
}

#[test]
fn runtime_location_prefers_inner_module_and_discards_caught_locations() {
    let (dir, script, _) = write_temp_script("outer", "(require \"./middle.lisp\")");
    fs::write(dir.path().join("middle.lisp"), "(require \"./inner.lisp\")").unwrap();
    let inner = dir.path().join("inner.lisp");
    fs::write(&inner, "; comment\n  missing").unwrap();
    for form in ["require", "load"] {
        fs::write(
            dir.path().join("middle.lisp"),
            format!("({form} \"./inner.lisp\")"),
        )
        .unwrap();
        dlisp_cmd()
            .arg(&script)
            .assert()
            .code(1)
            .stderr(predicate::str::contains(
                "inner.lisp:2:3: Error: Undefined symbol: missing",
            ))
            .stderr(predicate::str::contains("outer.lisp").not())
            .stderr(predicate::str::contains("middle.lisp").not());
    }
    fs::write(&inner, "(throw :caught)").unwrap();
    fs::write(&script, "(try (require \"./middle.lisp\") (catch e (print (error-value e))))\n(print (loop (i 0) (try (if (< i 2) (recur (+ i 1)) i) (catch e 99))))\nother").unwrap();
    dlisp_cmd()
        .arg(&script)
        .assert()
        .code(1)
        .stdout(":caught\n2\n")
        .stderr(predicate::str::contains("inner.lisp").not())
        .stderr(predicate::str::contains(
            "outer.lisp:3:1: Error: Undefined symbol: other",
        ));
}

#[test]
fn runtime_location_in_interpreted_function_survives_module_return() {
    let (dir, script, _) = write_temp_script(
        "caller",
        "(require \"./lib.lisp\")\n(defun main () (broken))",
    );
    fs::write(
        dir.path().join("lib.lisp"),
        "(defun broken ()\n  (print 1)\n  (unknown-call))",
    )
    .unwrap();
    dlisp_cmd()
        .arg(&script)
        .assert()
        .code(1)
        .stdout("1\n")
        .stderr(predicate::str::contains(
            "lib.lisp:3:3: Error in main: Undefined symbol: unknown-call",
        ));
    fs::write(
        &script,
        "(require \"./lib.lisp\")\n(setq broken (lambda () replacement))\n(broken)",
    )
    .unwrap();
    dlisp_cmd()
        .arg(&script)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("lib.lisp").not())
        .stderr(predicate::str::contains(
            "caller.lisp:3:1: Error: Undefined symbol: replacement",
        ));
}

#[test]
fn runtime_location_repl_continues_after_parse_and_eval_errors() {
    let dir = TempDir::new().unwrap();
    dlisp_cmd()
        .env("XDG_STATE_HOME", dir.path())
        .write_stdin("]\n(+ 1\n \"猫\")\n(+ 2 3)\n")
        .assert()
        .success()
        .stderr(predicate::str::contains("<repl>:1:1: Parse Error:"))
        .stderr(predicate::str::contains(
            "<repl>:1:1: Error: Arguments must be numbers\n(+ 1\n^",
        ))
        .stdout(predicate::str::contains("=> 5\n"));
}

#[test]
fn runtime_location_compiled_throw_never_replays_effects() {
    let (_dir, script, binary) =
        write_temp_script("once", "(defun fail () (print 7) (throw :boom))\n  (fail)");
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&script)
        .assert()
        .code(1)
        .stdout("7\n")
        .stderr(predicate::str::contains("JIT fail: compiled"))
        .stderr(predicate::str::contains("once.lisp:2:3: Error: :boom"));
    fs::write(&script, "(defun main () (print 7) (throw :boom))").unwrap();
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&script)
        .assert()
        .code(1)
        .stdout("7\n")
        .stderr(predicate::str::contains("JIT main: compiled"))
        .stderr(predicate::str::contains("Error in main: :boom"))
        .stderr(predicate::str::contains("once.lisp:").not());
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().code(1).stdout("7\n");
}

#[test]
fn repl_help_follows_live_bindings_without_running_them() {
    let dir = TempDir::new().unwrap();
    dlisp_cmd()
        .current_dir(dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .write_stdin(
            r#"\doc map
\doc json-parse
\doc interleave
\apropos interleave
(require "core")
\doc interleave
\apropos json-
(defun print (x &rest xs) (write-file "ran" "bad"))
\doc print
(defmacro sample (form) (write-file "ran" "bad"))
\doc sample
\doc
\apropos a b
(+ 1 2)
"#,
        )
        .assert()
        .success()
        .stderr("")
        .stdout(predicate::str::contains("special form: (map f coll)"))
        .stdout(predicate::str::contains("builtin: (json-parse text)"))
        .stdout(predicate::str::contains("No binding: interleave").count(1))
        .stdout(predicate::str::contains("No matches: interleave").count(1))
        .stdout(predicate::str::contains("function: (interleave a b)"))
        .stdout(predicate::str::contains("json-parse\njson-stringify\n").count(1))
        .stdout(predicate::str::contains("function: (print x &rest xs)"))
        .stdout(predicate::str::contains("macro: (sample form)"))
        .stdout(predicate::str::contains("Usage: \\doc NAME"))
        .stdout(predicate::str::contains("Usage: \\apropos TEXT"))
        .stdout(predicate::str::contains("=> 3\n"));
    assert!(!dir.path().join("ran").exists());
}

#[test]
fn repl_help_leaves_reader_syntax_and_continuations_alone() {
    let dir = TempDir::new().unwrap();
    dlisp_cmd()
        .env("XDG_STATE_HOME", dir.path())
        .write_stdin(
            r#":doc
; \doc map
"\doc map"
"start
\doc map
end"
`(1 ,(+ 1 1))
(list
\doc map
(+ 2 3)
"#,
        )
        .assert()
        .success()
        .stdout(predicate::str::contains("=> :doc"))
        .stdout(predicate::str::contains("=> \\doc map"))
        .stdout(predicate::str::contains("=> start\n\\doc map\nend"))
        .stdout(predicate::str::contains("=> (1 2)"))
        .stdout(predicate::str::contains("special form:").not())
        .stderr(predicate::str::contains("<repl>:2:1: Parse Error:"))
        .stdout(predicate::str::contains("=> 5"));
}

#[test]
fn overwritten_map_value_still_checks_nul_in_compiled_strings() {
    let (_dir, script, output) = write_temp_script(
        "nul_map",
        "(defun main () (print (get {:a \"a\0b\" :a 2} :a)))",
    );
    dlisp_cmd().arg(&script).assert().success().stdout("2\n");
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .failure()
        .stderr(predicate::str::contains("string literal contains NUL"));
    assert!(!output.exists());
}

#[test]
fn local_imports_bundle_nested_dependencies_once_without_compile_time_effects() {
    let (dir, script, binary) = write_temp_script(
        "entry",
        r#"
        (import "./sub/left.lisp" :as left)
        (import "./sub/right.lisp" :as right)
        (import "./sub/../shared.lisp" :as common)
        (defvar + (lambda (x y) 99))
        (defun hidden () 99)
        (defun main () (print [(left/value) (right/value) common/n (hidden)]))"#,
    );
    let cwd = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    fs::write(
        dir.path().join("shared.lisp"),
        r#"(print "init") (defvar n 20) (export n)"#,
    )
    .unwrap();
    for (file, delta) in [("left", 1), ("right", 2)] {
        fs::write(
            dir.path().join(format!("sub/{file}.lisp")),
            format!(
                r#"
        (import "../shared.lisp" :as shared)
        (defun hidden () (+ shared/n {delta}))
        (defun value () (hidden)) (export value)"#
            ),
        )
        .unwrap();
    }
    let expected = "init\n[21 22 20 99]\n";
    dlisp_cmd()
        .current_dir(cwd.path())
        .arg("--explain-jit")
        .arg(&script)
        .assert()
        .success()
        .stdout(expected)
        .stderr(
            predicate::str::contains("JIT main: compiled")
                .and(predicate::str::contains("interpreter boundary").not()),
        );
    dlisp_cmd()
        .current_dir(cwd.path())
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success()
        .stdout(predicate::str::contains("init\n").not());
    fs::remove_dir_all(dir.path().join("sub")).unwrap();
    fs::remove_file(dir.path().join("shared.lisp")).unwrap();
    fs::remove_file(script).unwrap();
    Command::new(binary)
        .current_dir(cwd.path())
        .assert()
        .success()
        .stdout(expected);
}

#[test]
fn local_imports_link_lexical_forms_before_any_initialization() {
    let (dir, script, binary) = write_temp_script(
        "entry",
        r#"(defun + (x y) 99)
           (defmacro choose (x) 999)
           (import "./math.lisp" :as m)
           (defun main () (print (m/calc [1 2 3])))"#,
    );
    let lib = dir.path().join("math.lisp");
    fs::write(
        &lib,
        r#"
        (defvar k 2)
        (defun choose (x) (+ x k))
        (defun invoke (f x) (f x))
        (defun calc (xs)
          (let ((n 0))
            (dolist (x xs) (setq n (+ n x)))
            (dotimes (i k) (setq n (+ n i)))
            (loop [k 1 acc k]
              (try (cond ((> k 0) (recur 0 (+ acc n)))
                         (true (throw acc)))
                   (catch k
                     [(error-value k) (map choose xs)
                      (invoke (lambda (x) (+ x n)) 3)
                      (reduce + 0 xs)])))))
        (export calc)
        (print (calc [4]))"#,
    )
    .unwrap();
    dlisp_cmd()
        .arg("--check")
        .arg(&script)
        .arg("--modules")
        .assert()
        .success()
        .stdout("");
    let expected = "[7 [6] 8 4]\n[9 [3 4 5] 10 6]\n";
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&script)
        .assert()
        .success()
        .stdout(expected)
        .stderr(
            predicate::str::contains("JIT main: compiled")
                .and(predicate::str::contains("interpreter boundary").not()),
        );
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success()
        .stdout(predicate::str::contains("[7 ").not());
    fs::remove_file(lib).unwrap();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn local_imports_core_collections_need_no_runtime_initializer() {
    let (dir, entry, binary) = write_temp_script(
        "entry",
        r#"(import "./ops.lisp" :as ops)
        (defun main () (print (ops/chunks [1 2.0 1.0 2 3])))"#,
    );
    fs::write(
        dir.path().join("ops.lisp"),
        r#"(require "core")
        (defun chunks (xs) (partition 2 (distinct xs)))
        (export chunks)"#,
    )
    .unwrap();
    dlisp_cmd()
        .arg("--check")
        .arg(&entry)
        .arg("--modules")
        .assert()
        .success();
    let expected = "((1 2) (3))\n";
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&entry)
        .assert()
        .success()
        .stdout(expected)
        .stderr(predicate::str::contains("JIT ops/chunks: compiled\n"));
    dlisp_cmd()
        .arg("compile")
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn local_imports_keep_library_helpers_and_macro_expansion_private() {
    let (dir, entry, binary) = write_temp_script(
        "entry",
        r#"
        (defun inc (x) 999)
        (defmacro pick (x) :caller)
        (import "./rows.lisp" :as rows)
        (import "./ops.lisp" :as ops)
        (defun main ()
          (print [(ops/twice 6) (rows/ids [{"id" 0} {} {"id" 4}]) (inc 0) (pick 0)]))"#,
    );
    fs::write(
        dir.path().join("ops.lisp"),
        r#"
        (defvar factor 2)
        (defmacro twice (x) `(* ,factor ,x))
        (export twice)"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("rows.lisp"),
        r#"
        (require "core")
        (import "./ops.lisp" :as ops)
        (defmacro pick (x) `(get ,x "id" 0))
        (defun ids (rows)
          (map (lambda (row)
            (match row
              ({"id" n} (ops/twice (inc (pick row))))
              (_ :none))) rows))
        (export ids)"#,
    )
    .unwrap();
    dlisp_cmd()
        .arg("--check")
        .arg(&entry)
        .arg("--modules")
        .assert()
        .success()
        .stdout("");
    let expected = "[12 [2 :none 10] 999 :caller]\n";
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&entry)
        .assert()
        .success()
        .stdout(expected)
        .stderr(predicate::str::contains("JIT rows/ids: compiled"));
    dlisp_cmd()
        .arg("compile")
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    fs::remove_file(dir.path().join("rows.lisp")).unwrap();
    fs::remove_file(dir.path().join("ops.lisp")).unwrap();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn local_imports_protect_nested_macro_sources() {
    let (dir, entry, _) = write_temp_script(
        "entry",
        r#"(import "lib/mac.lisp" :as m) (print (m/number))"#,
    );
    let lib = dir.path().join("lib");
    fs::create_dir(&lib).unwrap();
    let source = lib.join("helper.lisp");
    for op in ["load", "require"] {
        fs::write(&source, "42").unwrap();
        fs::write(
            lib.join("mac.lisp"),
            format!(r#"(defmacro number () ({op} "./helper.lisp")) (export number)"#),
        )
        .unwrap();
        dlisp_cmd()
            .arg("compile")
            .arg(&entry)
            .arg("-o")
            .arg(&source)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("same file"));
        assert_eq!(fs::read_to_string(&source).unwrap(), "42");
    }
}

#[test]
fn local_imports_expand_nested_macros_in_their_defining_scope() {
    let (dir, entry, binary) = write_temp_script(
        "entry",
        r#"
        (import "dep.lisp" :as d)
        (import "lib.lisp" :as m)
        (defun main () (print [(m/outer 9) (m/caught 9) (m/generated 9)]))"#,
    );
    fs::write(
        dir.path().join("dep.lisp"),
        "(defun incr (x) (+ x 1)) (export incr)",
    )
    .unwrap();
    fs::write(
        dir.path().join("lib.lisp"),
        r#"
        (defvar n 42)
        (defmacro inner () n)
        (defmacro outer (n) (inner))
        (defmacro catch (x y) 5)
        (defun caught (x) (try (throw x) (catch e (+ (error-value e) 1))))
        (defmacro generated (x) `(d/incr ,x))
        (import "dep.lisp" :as d)
        (export outer caught generated)"#,
    )
    .unwrap();
    dlisp_cmd()
        .arg("--check")
        .arg(&entry)
        .arg("--modules")
        .assert()
        .success();
    let expected = "[42 10 10]\n";
    dlisp_cmd().arg(&entry).assert().success().stdout(expected);
    dlisp_cmd()
        .arg("compile")
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn local_imports_resolve_macro_results_and_lexical_callbacks() {
    let (dir, entry, binary) = write_temp_script(
        "entry",
        r#"
        (import "dep.lisp" :as d)
        (import "lib.lisp" :as m)
        (defun main ()
          (print [(m/run) (m/answer) (m/sum 1) (m/sum 1 2 3)
                  (let ((m/f (lambda (x) (+ x 1)))) (m/f 1))]))"#,
    );
    fs::write(
        dir.path().join("dep.lisp"),
        "(defun advance (x) (+ x 1)) (export advance)",
    )
    .unwrap();
    fs::write(
        dir.path().join("lib.lisp"),
        r#"
        (import "dep.lisp" :as d)
        (defvar key :n)
        (defvar n 42)
        (defmacro kv () (hash-map 'key 'n))
        (defmacro answer () (d/advance 41))
        (defmacro f (x) 99)
        (defun sum (x &rest xs) (reduce + x xs))
        (defun run ()
          (let ((s 0))
            (dotimes (f 3) (setq s (+ s f)))
            [s (get (kv) :n) ((lambda (f) (f 9)) (lambda (x) (+ x 1)))]))
        (export run answer sum f)"#,
    )
    .unwrap();
    let expected = "[[3 42 10] 42 1 6 2]\n";
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&entry)
        .assert()
        .success()
        .stdout(expected)
        .stderr(predicate::str::contains("JIT m/sum: compiled"));
    dlisp_cmd()
        .arg("compile")
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn local_imports_validate_generated_syntax_before_initialization() {
    let (dir, entry, binary) = write_temp_script("entry", r#"(import "lib.lisp" :as m)"#);
    fs::write(
        dir.path().join("dep.lisp"),
        "(defmacro incr (x) 2) (export incr)",
    )
    .unwrap();
    for (source, reason) in [
        (
            "(defmacro id (x) x) (defun run () (id (d/incr 1))) (import \"dep.lisp\" :as d)",
            "before import",
        ),
        (
            "(defmacro kv () (hash-map :n 'missing)) (defun run () (kv))",
            "missing",
        ),
        (
            "(defmacro ret () (lambda (x) x)) (defun run () ((ret) 3))",
            "syntax",
        ),
        (
            "(defmacro ret () (list 'quote +)) (defun run () (ret))",
            "syntax",
        ),
    ] {
        fs::write(
            dir.path().join("lib.lisp"),
            format!(
                r#"
            (write-file "ran" "bad")
            (defmacro probe () (write-file "expanded" "yes") 1)
            (defun helper () (probe))
            {source} (export run)"#
            ),
        )
        .unwrap();
        dlisp_cmd()
            .current_dir(dir.path())
            .arg("--check")
            .arg(&entry)
            .arg("--modules")
            .assert()
            .success();
        assert!(!dir.path().join("expanded").exists());
        for mode in [vec![], vec!["compile", "-o", binary.to_str().unwrap()]] {
            dlisp_cmd()
                .current_dir(dir.path())
                .args(mode)
                .arg(&entry)
                .assert()
                .code(1)
                .stderr(predicate::str::contains(reason));
            assert!(!dir.path().join("ran").exists());
        }
        fs::remove_file(dir.path().join("expanded")).unwrap();
    }
    fs::write(
        dir.path().join("lib.lisp"),
        "(defmacro ret () (lambda (x) x)) (export ret)",
    )
    .unwrap();
    fs::write(
        &entry,
        r#"(import "lib.lisp" :as m) (defun main () (print ((m/ret) 3)))"#,
    )
    .unwrap();
    for mode in [vec![], vec!["compile", "-o", binary.to_str().unwrap()]] {
        dlisp_cmd()
            .args(mode)
            .arg(&entry)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("syntax"));
    }
}

#[test]
fn local_imports_check_library_declarations_without_running_macros() {
    let (dir, entry, binary) = write_temp_script("entry", r#"(import "lib.lisp" :as m)"#);
    fs::write(dir.path().join("dep.lisp"), "(defvar n 42) (export n)").unwrap();
    for (source, reason) in [
        (r#"(require "./dep.lisp") (export n)"#, "use import"),
        (r#"(require "clojure") (export iterate)"#, "re-export"),
        (r#"(require "clojure") (export *hierarchy*)"#, "re-export"),
        (r#"(require "core") (export inc)"#, "re-export"),
        (
            "(defmacro id (x) x) (defun run () (id)) (export run)",
            "argument count",
        ),
        (
            r#"(defmacro get-n () d/n) (import "dep.lisp" :as d) (export get-n)"#,
            "before import",
        ),
        (
            r#"(defmacro get-n () `(+ ,d/n 1)) (import "dep.lisp" :as d) (export get-n)"#,
            "before import",
        ),
    ] {
        fs::write(dir.path().join("lib.lisp"), source).unwrap();
        for mode in [
            vec!["--modules", "--check"],
            vec![],
            vec!["compile", "-o", binary.to_str().unwrap()],
        ] {
            dlisp_cmd()
                .args(mode)
                .arg(&entry)
                .assert()
                .code(1)
                .stderr(predicate::str::contains(reason));
        }
    }

    fs::write(
        dir.path().join("lib.lisp"),
        r#"
        (import "dep.lisp" :as d)
        (defmacro update-n () (setq d/n 0) d/n)
        (export update-n)"#,
    )
    .unwrap();
    fs::write(&entry, r#"(import "lib.lisp" :as m) (print (m/update-n))"#).unwrap();
    for mode in [vec![], vec!["compile", "-o", binary.to_str().unwrap()]] {
        dlisp_cmd()
            .args(mode)
            .arg(&entry)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("d/n"));
    }
}

#[test]
fn local_imports_jit_relayed_hierarchy_updates() {
    let (dir, entry, binary) = write_temp_script(
        "entry",
        r#"
        (import "relay.lisp" :as r)
        (import "types.lisp" :as t)
        (defun main ()
          (print (t/classify :kitten))
          (r/attach :kitten :cat)
          (r/attach :cat :animal)
          (print [(t/classify :kitten) (r/related :kitten :animal)])
          (print (try (r/attach :animal :kitten) (catch e :cycle)))
          (r/detach :cat :animal)
          (print [(t/classify :kitten) (r/related :kitten :cat)]))"#,
    );
    fs::write(
        dir.path().join("types.lisp"),
        r#"
        (require "clojure")
        (defmulti kind identity)
        (defmethod kind :animal [x] :known)
        (defmethod kind :default [x] :unknown)
        (defun classify (x) (kind x))
        (defun add-link (x y) (derive x y))
        (defun drop-link (x y) (underive x y))
        (defun related (x y) (isa? x y))
        (export classify add-link drop-link related)"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("relay.lisp"),
        r#"
        (import "types.lisp" :as t)
        (defun attach (x y) (t/add-link x y))
        (defun detach (x y) (t/drop-link x y))
        (defun related (x y) (t/related x y))
        (export attach detach related)"#,
    )
    .unwrap();
    let expected = ":unknown\n[:known true]\n:cycle\n[:unknown true]\n";
    let result = dlisp_cmd()
        .arg("--explain-jit")
        .arg(&entry)
        .assert()
        .success()
        .stdout(expected);
    let log = String::from_utf8_lossy(&result.get_output().stderr);
    for name in ["main", "r/attach", "r/detach", "r/related", "t/classify"] {
        assert!(log.contains(&format!("JIT {name}: compiled")), "{log}");
    }
    assert!(!log.contains("interpreter boundary"), "{log}");
    dlisp_cmd()
        .arg("compile")
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().success().stdout(expected);

    // An unrelated variable with the same printed name can store a closure.
    fs::write(
        &entry,
        r#"
        (import "relay.lisp" :as r)
        (defvar *hierarchy* nil)
        (defun install ()
          (r/attach :kitten :cat)
          (setq *hierarchy* (lambda () (r/related :kitten :cat)))
          nil)
        (install)
        (print (*hierarchy*))"#,
    )
    .unwrap();
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&entry)
        .assert()
        .success()
        .stdout("true\n")
        .stderr(predicate::str::contains(
            "JIT install: compiled (interpreter boundary: possible closure storage",
        ));
}

#[test]
fn aot_eval_callbacks_validate_before_running_and_preserve_bindings() {
    let (_dir, entry, binary) = write_temp_script(
        "entry",
        r#"
        (defun apply-form (form) (eval form))
        (defvar saved [apply-form])
        (defvar bias 2)
        (print (map (lambda (x) (eval '(+ x bias))) [3 4]))
        (print ((nth saved 0) '(if (= 3 3) (* 2 4) (/ 1 0))))
        (print (map (lambda (x) (eval (list '+ x 1))) [1 3]))
        (print (try ((nth saved 0) '(+ 1 (load "unused"))) (catch e :unsupported)))
        (print ((nth saved 0) 7))
        (defvar form 1)
        (dotimes (i 63) (setq form (list '+ 1 form)))
        (print (apply-form form))
        (print (try (apply-form (list '+ 1 form)) (catch e :limit)))
        (print (apply-form '(+ 1 2)))
        (if false (defvar missing 4))
        (print (try ((lambda () (eval 'missing))) (catch e :unbound)))"#,
    );
    dlisp_cmd()
        .args(["compile", "-O"])
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary)
        .assert()
        .success()
        .stdout("[5 6]\n8\n[2 4]\n:unsupported\n7\n64\n:limit\n3\n:unbound\n");
}

#[test]
fn aot_eval_catches_missing_globals_returned_by_helpers() {
    let (_dir, entry, binary) = write_temp_script(
        "entry",
        r#"
        (if false (defvar x 4))
        (defun g () x)
        (print (try ((lambda () (eval (g)))) (catch e :missing)))
        (print (try ((lambda (p) (eval p)) (g)) (catch e :argument)))
        (print (try ((lambda () (eval (list '+ 1 (g))))) (catch e :list)))
        (print (try ((lambda () (eval '(g)))) (catch e :quoted)))
        (print (try ((lambda () (eval 'later))) (catch e :early)))
        (print (try ((lambda () (eval '(setq later 4)))) (catch e :write)))
        (defun writer () (setq later 8))
        (print (try ((lambda () (eval '(writer)))) (catch e :indirect)))
        (defvar later nil)
        (print ((lambda () (eval 'later))))"#,
    );
    let expected = ":missing\n:argument\n:list\n:quoted\n:early\n:write\n:indirect\nnil\n";
    dlisp_cmd().arg(&entry).assert().success().stdout(expected);
    dlisp_cmd()
        .arg("compile")
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn aot_eval_rejects_noncallbacks_and_invalid_quoted_code() {
    let (dir, entry, binary) = write_temp_script("entry", "");
    fs::write(dir.path().join("m.lisp"), "(defvar n 1) (export n)").unwrap();
    for source in [
        "(eval '(+ 1 2))",
        "(defun f (x) (eval x)) (f 1)",
        "(defun + (x) (eval x)) (print (+ 33))",
        "(defvar eval (lambda (z) 99)) (print (eval '(+ 2 3)))",
        "(defun normal (eval) (eval '(+ 2 3))) (normal (lambda (z) 77))",
        "(print ((lambda () (eval 'map))))",
        "(print ((lambda () (eval '(+ x 1)))))",
        "(defun f (x) (eval x)) (print 'f) (let ((f 2)) (print f))",
        "(map (lambda (x) (eval '(load x))) [1])",
        "(map (lambda (x) (eval '(unknown x))) [1])",
        "(map (lambda (x) (eval '(defvar n x))) [1])",
        "(defmacro m (x) x) (map (lambda (x) (eval '(m x))) [1])",
        r#"(import "m.lisp" :as m) (map (lambda (x) (eval '(setq m/n x))) [1])"#,
    ] {
        fs::write(&entry, source).unwrap();
        dlisp_cmd()
            .arg("compile")
            .arg(&entry)
            .arg("-o")
            .arg(&binary)
            .assert()
            .failure()
            .stderr(predicate::str::contains("eval"));
        assert!(!binary.exists(), "{source}");
    }
}

#[test]
fn local_imports_eval_callbacks_match_jit_and_aot() {
    let (dir, entry, binary) = write_temp_script(
        "entry",
        r#"
        (import "types.lisp" :as t)
        (defun register ()
          (t/install (lambda (x)
            (eval (progn (print :eval) x)))))
        (register)
        (print (t/report '(+ 5 6)))
        (print (try (t/report '(load "unused")) (catch e :rejected)))
        (print (t/report 12))
        (defvar amount 10)
        (t/install (lambda (x) (eval '(+ amount x))))
        (setq amount 20)
        (print (t/report 2))
        (let ((n 3))
          (t/install (lambda (x) (eval '(setq n (+ n x)))))
          (setq n 40)
          (print (t/report 2))
          (print n))
        (print (t/report 1))
        (defun run-form (x) (eval x))
        (t/install run-form)
        (print (try (t/report '(/ 1 0)) (catch e :caught)))
        (print (t/report '(if (< 2 3) (* 2 3) (/ 1 0))))
        (setq + (lambda (a b) 77))
        (print (t/report '(+ 1 2)))"#,
    );
    fs::write(
        dir.path().join("types.lisp"),
        r#"
        (require "clojure")
        (defmulti classify (lambda (x) :v))
        (defun install (f) (defmethod classify :v [x] (f x)))
        (defun report (x) (classify x))
        (export install report)"#,
    )
    .unwrap();
    let expected = ":eval\n11\n:eval\n:rejected\n:eval\n12\n22\n42\n42\n43\n:caught\n6\n77\n";
    let result = dlisp_cmd()
        .arg("--explain-jit")
        .arg(&entry)
        .assert()
        .success()
        .stdout(expected);
    let log = String::from_utf8_lossy(&result.get_output().stderr);
    for name in ["register", "t/install", "t/report"] {
        assert!(log.contains(&format!("JIT {name}: compiled")), "{log}");
    }
    assert!(!log.contains("interpreter boundary"), "{log}");
    dlisp_cmd()
        .arg("compile")
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success()
        .stdout(predicate::str::contains(":eval").not());
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn local_imports_registry_links_existing_globals_and_public_names() {
    let (dir, entry, binary) = write_temp_script("entry", "");
    fs::write(
        dir.path().join("methods.lisp"),
        r#"(require "clojure")
        (defmulti act (lambda (x) :v))
        (defun install (f) (defmethod act :v [x] (f x)))
        (defun report (x) (act x))
        (defvar base 3)
        (defun twice (x) (* 2 x))
        (export install report twice base)"#,
    )
    .unwrap();
    // Repeated defun is specific to regular execution. The second f
    // already has a JIT slot by the time the registry becomes available.
    fs::write(
        &entry,
        r#"(defun g () 1) (defun f () 0) (defun f () (g))
        (import "methods.lisp" :as m)
        (m/install (lambda (x) (f)))
        (defun g () 2)
        (print (f)) (print (m/report nil))"#,
    )
    .unwrap();
    dlisp_cmd().arg(&entry).assert().success().stdout("2\n2\n");
    for (source, expected) in [
        (
            r#"(defvar alias (lambda () (+ 3 2)))
            (defun use-alias () (alias))
            (import "methods.lisp" :as m)
            (m/install (lambda (x) (alias)))
            (setq + (lambda (a b) 88))
            (print (use-alias)) (print (m/report nil))"#,
            "88\n88\n",
        ),
        (
            r#"(require "clojure")
            (defun f () (+ 1 2))
            (import "methods.lisp" :as m)
            (m/install (lambda (x) (f)))
            (setq + (lambda (a b) 88))
            (print (f)) (print (m/report nil))"#,
            "88\n88\n",
        ),
        (
            r#"(import "methods.lisp" :as m)
            (m/install (lambda (x) (m/twice m/base)))
            (print (m/report nil))
            (m/install (lambda (x) (eval '(m/twice m/base))))
            (print (m/report nil))
            (let ((m/base 4)) (m/install (lambda (x) (m/twice m/base))))
            (print (m/report nil))"#,
            "6\n6\n8\n",
        ),
        (
            r#"(import "methods.lisp" :as m)
            (m/install (lambda (x) (eval '(if x (throw :hello) 42))))
            (print (try (m/report true) (catch e (error-value e))))
            (print (m/report false))"#,
            ":hello\n42\n",
        ),
    ] {
        fs::write(&entry, source).unwrap();
        let result = dlisp_cmd()
            .arg("--explain-jit")
            .arg(&entry)
            .assert()
            .success()
            .stdout(expected);
        let log = String::from_utf8_lossy(&result.get_output().stderr);
        for name in ["m/install", "m/report"] {
            assert!(log.contains(&format!("JIT {name}: compiled")), "{log}");
        }
        dlisp_cmd()
            .arg("compile")
            .arg(&entry)
            .arg("-o")
            .arg(&binary)
            .assert()
            .success();
        Command::new(&binary).assert().success().stdout(expected);
    }
}

#[test]
fn local_imports_jit_registry_callbacks_follow_rebindings() {
    let (dir, entry, binary) = write_temp_script(
        "entry",
        r#"
        (defun early () (+ 4 2))
        (import "relay.lisp" :as r)
        (import "types.lisp" :as t)
        (defun earlier () (r/install (lambda () (early))))
        (defun register () (r/install (lambda () (+ 3 2))))
        (defun build (n) (lambda () (+ n 2)))
        (defvar saved (lambda () (+ 3 2)))
        (defun from-global () (r/install saved))
        (defun cb () (+ 3 2))
        (defun install-named () (r/install cb) nil)
        (defun outer () (install-named))
        (earlier)
        (print (t/report))
        (register)
        (print (t/report))
        (setq + (lambda (x y) 88))
        (print (t/report))
        (r/install (lambda () (+ 3 2)))
        (setq + (lambda (x y) 89))
        (print (t/report))
        (r/install (build 4))
        (setq + (lambda (x y) (- x y)))
        (print (t/report))
        (from-global)
        (setq + (lambda (x y) 90))
        (print (t/report))
        (outer)
        (setq + (lambda (x y) 91))
        (print (t/report))
        (r/install-many [early])
        (setq + (lambda (x y) 92))
        (print (t/report))
        (r/install (lambda () 55))
        (print (t/report))"#,
    );
    fs::write(
        dir.path().join("types.lisp"),
        r#"
        (require "clojure")
        (defmulti classify identity)
        (defmethod classify :default [x] :unregistered)
        (defun install (f)
          (derive :cat :animal)
          (defmethod classify :animal [x] (f)))
        (defun report () [(isa? :cat :animal) (classify :cat)])
        (export install report)"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("relay.lisp"),
        r#"
        (import "types.lisp" :as t)
        (defun install (f) (t/install f))
        (defun install-many (fs) (t/install (nth fs 0)))
        (export install install-many)"#,
    )
    .unwrap();
    let expected = concat!(
        "[true 6]\n[true 5]\n[true 88]\n[true 89]\n[true 2]\n",
        "[true 90]\n[true 91]\n[true 92]\n[true 55]\n"
    );
    let result = dlisp_cmd()
        .arg("--explain-jit")
        .arg(&entry)
        .assert()
        .success()
        .stdout(expected);
    let log = String::from_utf8_lossy(&result.get_output().stderr);
    for name in [
        "earlier",
        "register",
        "r/install",
        "r/install-many",
        "cb",
        "build",
        "from-global",
        "outer",
        "t/report",
    ] {
        assert!(log.contains(&format!("JIT {name}: compiled")), "{log}");
    }
    assert!(!log.contains("interpreter boundary"), "{log}");
    dlisp_cmd()
        .arg("compile")
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn local_imports_clojure_isolates_dispatch_and_bundles_sequences() {
    let (dir, entry, binary) = write_temp_script(
        "entry",
        r#"
        (defun inc (x) 999)
        (import "left.lisp" :as l)
        (import "right.lisp" :as r)
        (import "./left.lisp" :as again)
        (defun snapshots () [(again/report) (r/report)])
        (print (l/readings))
        (print [(l/report) (r/report)])
        (l/attach)
        (print (snapshots))
        (l/detach)
        (print [(l/report) (map inc [1])])"#,
    );
    let source = r#"
        (require "clojure")
        (defprotocol Describe (describe [x]))
        (extend-type :integer Describe (describe [x] (inc x)))
        (defmulti render :kind)
        (defmethod render :parent [x] (describe (get x :value)))
        (defmethod render :default [x] :unknown)
        (defun attach () (derive :child :parent))
        (defun detach () (underive :child :parent))
        (defun report ()
          [(render {:kind :child :value 41}) (isa? :child :parent)
           (satisfies? Describe 1) (count (methods render))])
        (defun readings ()
          (into [] (comp (filter positive?) (map inc) (take 3)) (iterate inc -1)))
        (export report readings attach detach)
        (print :initialized)"#;
    let left = dir.path().join("left.lisp");
    let right = dir.path().join("right.lisp");
    fs::write(&left, source).unwrap();
    fs::write(&right, source).unwrap();
    dlisp_cmd()
        .arg("--check")
        .arg(&entry)
        .arg("--modules")
        .assert()
        .success()
        .stdout("");
    let expected = concat!(
        ":initialized\n:initialized\n[2 3 4]\n",
        "[[:unknown false true 2] [:unknown false true 2]]\n",
        "[[42 true true 2] [:unknown false true 2]]\n",
        "[[:unknown false true 2] [999]]\n"
    );
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&entry)
        .assert()
        .success()
        .stdout(expected)
        .stderr(
            predicate::str::contains("JIT l/report: compiled")
                .and(predicate::str::contains("JIT l/readings: compiled"))
                .and(predicate::str::contains("JIT snapshots: compiled"))
                .and(predicate::str::contains("JIT l/attach: compiled"))
                .and(predicate::str::contains("interpreter boundary").not()),
        );
    dlisp_cmd()
        .arg("compile")
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success()
        .stdout(predicate::str::contains(":initialized").not());
    fs::remove_file(left).unwrap();
    fs::remove_file(right).unwrap();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn local_imports_clojure_coexists_with_entry_require() {
    let (dir, entry, binary) = write_temp_script(
        "entry",
        r#"
        (import "lib.lisp" :as lib)
        (require "clojure")
        (defmulti classify identity)
        (defmethod classify :parent [x] :outer)
        (defmethod classify :default [x] :unknown)
        (print [(lib/probe) (classify :child)])
        (derive :child :parent)
        (lib/remove-parent)
        (print [(lib/probe) (classify :child)])"#,
    );
    fs::write(
        dir.path().join("lib.lisp"),
        r#"
        (require "clojure")
        (defmulti classify identity)
        (defmethod classify :parent [x] :inner)
        (defmethod classify :default [x] :unknown)
        (derive :child :parent)
        (defun probe () (classify :child))
        (defun remove-parent () (remove-method classify :parent))
        (export probe remove-parent)"#,
    )
    .unwrap();
    let expected = "[:inner :unknown]\n[:unknown :outer]\n";
    dlisp_cmd().arg(&entry).assert().success().stdout(expected);
    dlisp_cmd()
        .arg("compile")
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn local_imports_clojure_guards_registry_writes_and_uninitialized_dispatch() {
    let (dir, entry, binary) = write_temp_script("entry", r#"(import "lib.lisp" :as m)"#);
    let lib = dir.path().join("lib.lisp");
    for (body, reason) in [
        (
            "(print P) (defprotocol P (describe [x]))",
            "before declaration",
        ),
        (
            "(print (render 1)) (defmulti render identity)",
            "before declaration",
        ),
        ("(defun first (x) x)", "reserved"),
        ("(defmacro map (x) x)", "reserved"),
        (
            "(defmulti render identity) (defun render (x) x)",
            "duplicate",
        ),
        ("(defvar *hierarchy* 1)", "reserved"),
        (
            r#"(import "dep.lisp" :as *clojure-ops*)"#,
            "duplicate module alias",
        ),
        (
            r#"(import "dep.lisp" :as clojure-op)"#,
            "duplicate module alias",
        ),
    ] {
        fs::write(
            &lib,
            format!(r#"(require "clojure") {body} (defvar n 1) (export n)"#),
        )
        .unwrap();
        for mode in [
            vec!["--modules", "--check"],
            vec![],
            vec!["compile", "-o", binary.to_str().unwrap()],
        ] {
            dlisp_cmd()
                .args(mode)
                .arg(&entry)
                .assert()
                .failure()
                .stderr(predicate::str::contains(reason));
        }
    }
    // Registry macros quote the name. Resolve it after expansion, before
    // any initializer can run, even when another macro generated the call.
    for body in [
        "(defun report () (methods foo))",
        "(defmethod foo :ok [x] :yes)",
        "(defmacro probe () '(get-method foo :ok)) (probe)",
    ] {
        fs::write(
            &lib,
            format!(
                r#"(require "clojure") (print :before) {body}
                (defmulti foo identity) (defvar n 1) (export n)"#
            ),
        )
        .unwrap();
        for mode in [vec![], vec!["compile", "-o", binary.to_str().unwrap()]] {
            dlisp_cmd()
                .args(mode)
                .arg(&entry)
                .assert()
                .failure()
                .stdout("")
                .stderr(predicate::str::contains("before declaration"));
        }
    }
    for key in ["*hierarchy*", "*multifns*"] {
        fs::write(
            &lib,
            format!(
                r#"
            (require "clojure")
            (defmacro corrupt () '(setq {key} 42))
            (defun f () (corrupt)) (export f)"#
            ),
        )
        .unwrap();
        for mode in [vec![], vec!["compile", "-o", binary.to_str().unwrap()]] {
            dlisp_cmd()
                .args(mode)
                .arg(&entry)
                .assert()
                .failure()
                .stderr(predicate::str::contains("cannot assign non-local"));
        }
    }
    // A forward call can indirectly read a private slot before initialization.
    fs::write(
        &lib,
        r#"(require "clojure") (print (probe)) (defprotocol P (describe [x]))
        (defun probe () P) (export probe)"#,
    )
    .unwrap();
    dlisp_cmd().arg(&entry).assert().failure().stdout("");
    dlisp_cmd()
        .arg("compile")
        .arg(&entry)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().failure().stdout("");
}

#[test]
fn local_imports_reject_out_of_scope_references_without_side_effects() {
    let (dir, entry, binary) =
        write_temp_script("entry", r#"(defvar leaked 9) (import "lib.lisp" :as lib)"#);
    for (body, reason) in [
        ("(loop [leaked 1 x leaked] x)", "leaked"),
        ("(dotimes (leaked leaked) leaked)", "leaked"),
        ("(dolist (leaked []) leaked) leaked", "leaked"),
        ("(try leaked (catch leaked 42))", "leaked"),
        ("(cond (true 1) (false leaked))", "leaked"),
        ("(loop [x 0] (lambda () (recur 1)))", "recur"),
        ("(loop [x 0 y] x)", "even number"),
        ("(setq constant 2)", "constant"),
        ("(lambda (load) (load 1))", "load"),
        ("(lambda (x) (leaked x))", "leaked"),
        ("((if true leaked abs) 0)", "leaked"),
    ] {
        fs::write(
            dir.path().join("lib.lisp"),
            format!(
                r#"(write-file "ran" "bad") (defvar constant 1) (defun f () {body}) (export f)"#
            ),
        )
        .unwrap();
        for mode in [
            vec!["--modules", "--check"],
            vec![],
            vec!["compile", "-o", binary.to_str().unwrap()],
        ] {
            dlisp_cmd()
                .current_dir(dir.path())
                .args(mode)
                .arg(&entry)
                .assert()
                .failure()
                .stderr(predicate::str::contains(reason));
            assert!(!dir.path().join("ran").exists());
        }
    }
}

#[test]
fn local_imports_reject_dynamic_paths_private_calls_and_cycles() {
    let (dir, script, binary) = write_temp_script("entry", "");
    for (src, module, reason) in [
        (r#"(import (str "m.lisp") :as m)"#, "", "import"),
        (
            r#"(defun main () (print (m/add 1))) (import "m.lisp" :as m)"#,
            "(defun add (x) (+ x 1)) (export add)",
            "used before import",
        ),
        (
            r#"(print (m/add 1)) (import "m.lisp" :as m)"#,
            "(defun add (x) (+ x 1)) (export add)",
            "m/add",
        ),
        (
            r#"(import "m.lisp" :as m)"#,
            r#"(defun bad (load) (load "x.lisp")) (export bad)"#,
            "load",
        ),
        (r#"(defun run () (import "m.lisp" :as m))"#, "", "top-level"),
        (
            r#"(import "m.lisp" :as m) (print (m/private))"#,
            "(defun private () 0) (defvar n 1) (export n)",
            "m/private",
        ),
        (
            r#"(import "m.lisp" :as m)"#,
            r#"(import "./m.lisp" :as x) (export bad)"#,
            "import cycle",
        ),
        (
            r#"(import "m.lisp" :as m)"#,
            r#"(load "x.lisp") (defvar n 1) (export n)"#,
            "load",
        ),
        (
            r#"(defvar m 3) (import "m.lisp" :as m)"#,
            "(defvar n 1) (export n)",
            "alias conflict",
        ),
    ] {
        fs::write(&script, src).unwrap();
        fs::write(dir.path().join("m.lisp"), module).unwrap();
        for compile in [true, false] {
            let mut cmd = dlisp_cmd();
            if compile {
                cmd.arg("compile").arg("-o").arg(&binary);
            }
            cmd.arg(&script)
                .assert()
                .failure()
                .stderr(predicate::str::contains(reason));
            assert!(!binary.exists());
        }
    }
}

#[test]
fn local_imports_enforce_declaration_order_inside_dependencies() {
    let (dir, script, binary) = write_temp_script("entry", r#"(import "m.lisp" :as m)"#);
    fs::write(
        dir.path().join("dep.lisp"),
        r#"(print "init") (defvar n 7) (defun add (x) (+ n x)) (export n add)"#,
    )
    .unwrap();
    for early in [
        "(defun f () (d/add 1))",
        "(print d/n)",
        "(let ((d/n 1) (x d/n)) x)",
    ] {
        fs::write(
            dir.path().join("m.lisp"),
            format!(r#"{early} (import "dep.lisp" :as d) (defvar ok 1) (export ok)"#),
        )
        .unwrap();
        for args in [
            &["--modules", "--check"][..],
            &[],
            &["compile", "-o", binary.to_str().unwrap()],
        ] {
            dlisp_cmd()
                .args(args)
                .arg(&script)
                .assert()
                .code(1)
                .stdout("")
                .stderr(
                    predicate::str::contains("m.lisp")
                        .and(predicate::str::contains("used before import")),
                );
        }
        assert!(!binary.exists());
    }
}

#[test]
fn local_imports_reject_writes_before_expanding_their_values() {
    let (dir, script, _) = write_temp_script("entry", "");
    fs::write(dir.path().join("m.lisp"), "(defvar n 7) (export n)").unwrap();
    for expr in [
        "(setq m/n (side))",
        "(defun f () (setq m/n (side)))",
        "(let ((m/n (setq m/n (side)))) m/n)",
    ] {
        fs::write(
            &script,
            format!(
                r#"
            (import "m.lisp" :as m)
            (defmacro side () (write-file "ran" "yes") 42)
            {expr}"#
            ),
        )
        .unwrap();
        for compile in [false, true] {
            let mut cmd = dlisp_cmd();
            if compile {
                cmd.arg("compile");
            }
            cmd.current_dir(dir.path())
                .arg(&script)
                .assert()
                .code(1)
                .stderr(predicate::str::contains("cannot redefine imported name"));
            assert!(!dir.path().join("ran").exists(), "{expr}");
        }
    }
}

#[test]
fn local_imports_validate_bindings_after_macro_expansion() {
    let (dir, script, binary) = write_temp_script("entry", "");
    fs::write(dir.path().join("dep.lisp"), "(defvar n 7) (export n)").unwrap();
    let import = r#"(import "dep.lisp" :as d)"#;
    for forbidden in [
        "(defmacro bind (a b c) '(x 2)) (loop (bind 1 d/n 2) (setq d/n 55))",
        "(defmacro catch (a b) '(setq d/n 55)) (try (catch d/n 0))",
    ] {
        fs::write(&script, format!("{import} {forbidden}")).unwrap();
        for compile in [true, false] {
            let mut cmd = dlisp_cmd();
            if compile {
                cmd.arg("compile").arg("-o").arg(&binary);
            }
            cmd.arg(&script)
                .assert()
                .code(1)
                .stderr(predicate::str::contains("cannot redefine imported name"));
            assert!(!binary.exists());
        }
    }
    fs::write(
        &script,
        format!(
            "{import}
        (defmacro bind () '(d/n 2))
        (defmacro handler () '(catch d/n (setq d/n 55)))
        (defmacro local-name () 'd/n)
        (defun main ()
          (print (loop (bind) (setq d/n 11)))
          (print (try (throw 7) (handler)))
          (print (try (throw 7) (catch (local-name) (setq d/n 22))))
          (print (let* ((bind) (v (setq d/n 33))) v))
          (print d/n))"
        ),
    )
    .unwrap();
    let expected = "11\n55\n22\n33\n7\n";
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&script)
        .assert()
        .success()
        .stdout(expected)
        .stderr(predicate::str::contains("JIT main: compiled"));
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn local_imports_respect_qualified_lexical_bindings() {
    let (dir, script, binary) = write_temp_script(
        "entry",
        r#"(import "m.lisp" :as m)
           (defmacro with-local (x body) `(let ((,x 9)) ,body))
           (defun main ()
             (with-local m/n (progn (setq m/n (+ m/n 1)) (print (m/f m/n))))
             (print m/n))"#,
    );
    fs::write(dir.path().join("dep.lisp"), "(defvar n 7) (export n)").unwrap();
    fs::write(
        dir.path().join("m.lisp"),
        r#"(defun local (d/n) d/n)
           (defun earlier () (let* ((d/n 2) (x d/n)) x))
           (defun quoted () 'd/n)
           (import "dep.lisp" :as d)
           (defun f (x) (let ((d/n x) (old d/n)) [(local d/n) old (earlier) (quoted)]))
           (defvar n 42) (export f n)"#,
    )
    .unwrap();
    dlisp_cmd()
        .args(["--modules", "--check"])
        .arg(&script)
        .assert()
        .success();
    let expected = "[10 7 2 d/n]\n42\n";
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&script)
        .assert()
        .success()
        .stdout(expected)
        .stderr(
            predicate::str::contains("JIT main: compiled")
                .and(predicate::str::contains("interpreter boundary").not()),
        );
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().success().stdout(expected);
}

#[test]
fn local_imports_ignore_unrelated_local_parameters_and_redefined_builtins() {
    let (dir, script, binary) = write_temp_script(
        "entry",
        r#"
        (defun + (x y) 99)
        (defun identity (m/add) m/add)
        (import "m.lisp" :as m)
        (defun main () (print (identity (m/add 1))))"#,
    );
    fs::write(
        dir.path().join("m.lisp"),
        "(defun add (x) (+ x 1)) (export add)",
    )
    .unwrap();
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&script)
        .assert()
        .success()
        .stdout("2\n")
        .stderr(
            predicate::str::contains("JIT main: compiled")
                .and(predicate::str::contains("interpreter boundary").not()),
        );
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success();
    Command::new(binary).assert().success().stdout("2\n");
}

fn fmt_cmd(dir: &TempDir, flag: &str) -> Command {
    let mut cmd = dlisp_cmd();
    cmd.current_dir(dir.path())
        .env("HOME", dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .arg(flag);
    cmd
}

#[test]
fn fmt_preserves_source_and_never_executes_or_creates_files() {
    let source = r#" ; 猫
( defmacro expand () (write-file "expanded" "bad") ) (expand)
(import "./absent.lisp" :as missing)
(require "none") (load "absent")
(write-file "ran" "bad")
(defun main () (print  {:a  01 :a 2}))"#;
    let expected = r#"; 猫
(defmacro expand () (write-file "expanded" "bad"))
(expand)
(import "./absent.lisp" :as missing)
(require "none")
(load "absent")
(write-file "ran" "bad")
(defun main () (print {:a 01 :a 2}))
"#;
    let (dir, file, _) = write_temp_script("input", source);
    fmt_cmd(&dir, "--fmt")
        .arg("input.lisp")
        .assert()
        .success()
        .stdout(expected)
        .stderr("");
    fmt_cmd(&dir, "--fmt-check")
        .arg("input.lisp")
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("input.lisp"));
    assert_eq!(fs::read_to_string(&file).unwrap(), source);
    fs::write(&file, expected).unwrap();
    fmt_cmd(&dir, "--fmt-check")
        .arg("input.lisp")
        .assert()
        .success()
        .stdout("")
        .stderr("");
    fmt_cmd(&dir, "--fmt")
        .arg("input.lisp")
        .assert()
        .success()
        .stdout(expected)
        .stderr("");
    assert_eq!(fs::read_to_string(&file).unwrap(), expected);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn fmt_errors_are_atomic_and_keep_source_diagnostics() {
    let source = "(print  1)\r\n猫 [";
    let (dir, file, _) = write_temp_script("bad", source);
    for flag in ["--fmt", "--fmt-check"] {
        fmt_cmd(&dir, flag)
            .arg("bad.lisp")
            .assert()
            .code(3)
            .stdout("")
            .stderr(predicate::str::contains("bad.lisp:2:4: Parse Error"));
        fmt_cmd(&dir, flag)
            .arg("missing.lisp")
            .assert()
            .code(3)
            .stdout("")
            .stderr(predicate::str::contains("Read Error"));
        assert_eq!(fs::read_to_string(&file).unwrap(), source);
    }
    fs::write(&file, [0xff]).unwrap();
    for flag in ["--fmt", "--fmt-check"] {
        fmt_cmd(&dir, flag)
            .arg("bad.lisp")
            .assert()
            .code(3)
            .stdout("")
            .stderr(predicate::str::contains("Read Error"));
    }
    assert_eq!(fs::read(file).unwrap(), [0xff]);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn fmt_flags_do_not_capture_script_arguments_or_file_names() {
    let (dir, _, _) = write_temp_script(
        "args",
        r#"(print (= (script-args) (list "--fmt" "--fmt-check")))"#,
    );
    for flag in ["--fmt", "--fmt-check"] {
        for rest in [
            vec![],
            vec!["args.lisp", "extra"],
            vec!["args.lisp", "--check", "args.lisp"],
            vec!["args.lisp", "--test", "args.lisp"],
            vec!["args.lisp", "--explain-jit"],
            vec!["args.lisp", "--format", "json"],
            vec!["args.lisp", "--write"],
            vec!["args.lisp", "--fmt-check", "args.lisp"],
        ] {
            fmt_cmd(&dir, flag).args(rest).assert().code(2).stdout("");
        }
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    for prefix in [vec![], vec!["--explain-jit"]] {
        dlisp_cmd()
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path())
            .args(prefix)
            .args(["args.lisp", "--fmt", "--fmt-check"])
            .assert()
            .success()
            .stdout("true\n");
    }
    fs::write(dir.path().join("--fmt"), "(print  17)").unwrap();
    fmt_cmd(&dir, "--")
        .arg("--fmt")
        .assert()
        .success()
        .stdout("17\n");
    fmt_cmd(&dir, "--fmt")
        .arg("./--fmt")
        .assert()
        .success()
        .stdout("(print 17)\n");
}

#[test]
fn check_modules_follows_relative_imports_without_evaluation() {
    let (dir, _, _) = write_temp_script(
        "entry",
        r#"
        (defmacro touch () (write-file "expanded" "bad"))
        (touch)
        (require "absent.lisp")
        (load "absent.lisp")
        (import "sub/api.lisp" :as api)
        (import "./sub/api.lisp" :as other)
        (print (api/run))
        (defun main () (write-file "called" "bad"))
    "#,
    );
    fs::create_dir(dir.path().join("sub")).unwrap();
    fs::write(
        dir.path().join("sub/api.lisp"),
        r#"
        (import "base.lisp" :as b)
        (defun run () b/x)
        (export run)
    "#,
    )
    .unwrap();
    fs::write(
        dir.path().join("sub/base.lisp"),
        r#"
        (defvar x 3) (export x) (write-file "initialized" "bad") (throw "stop")
    "#,
    )
    .unwrap();
    check_cmd(&dir)
        .args(["entry.lisp", "--modules"])
        .assert()
        .success()
        .stdout("")
        .stderr("");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    fs::write(dir.path().join("sub/base.lisp"), "(export missing)").unwrap();
    check_cmd(&dir).arg("entry.lisp").assert().success();
    let output = check_cmd(&dir)
        .args(["entry.lisp", "--modules", "--format", "json"])
        .assert()
        .code(1)
        .stderr("");
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    let error = &report["diagnostics"][0];
    assert_eq!(error["code"], "module_error");
    assert_eq!(error["line"], 6);
    assert_eq!(error["column"], 9);
    for part in ["api.lisp", "base.lisp", "undefined export"] {
        assert!(error["message"].as_str().unwrap().contains(part));
    }
}

#[test]
fn check_modules_rejects_invalid_graphs_and_aliases() {
    let (dir, entry, _) = write_temp_script("entry", r#"(import "lib.lisp" :as lib)"#);
    let lib = dir.path().join("lib.lisp");
    for (source, reason) in [
        ("", "lib.lisp"),
        ("(", "Parse Error"),
        ("(defvar x 1) (export x x)", "duplicate export"),
        ("(defun f () missing) (export f)", "unbound module name"),
        (r#"(import "lib.lisp" :as again)"#, "import cycle"),
    ] {
        if !source.is_empty() {
            fs::write(&lib, source).unwrap();
        }
        check_cmd(&dir)
            .args(["entry.lisp", "--modules"])
            .assert()
            .code(1)
            .stdout("")
            .stderr(
                predicate::str::contains("entry.lisp:1:1").and(predicate::str::contains(reason)),
            );
    }
    fs::write(lib, "(defvar x 1) (export x)").unwrap();
    for source in [
        r#"(import "lib.lisp" :as lib) (import "lib.lisp" :as lib)"#,
        r#"(defvar lib/x 1) (import "lib.lisp" :as lib)"#,
        r#"(import "lib.lisp" :as lib) (defun lib () 1)"#,
        r#"(import "lib.lisp" :as lib) (setq lib/x 2)"#,
        r#"(import "lib.lisp" :as print)"#,
        r#"(import path :as lib)"#,
    ] {
        fs::write(&entry, source).unwrap();
        check_cmd(&dir)
            .args(["entry.lisp", "--modules"])
            .assert()
            .code(1)
            .stdout("");
    }
    dlisp_cmd().arg("--modules").assert().code(2);
}

#[test]
fn check_modules_uninitialized_defvar_does_not_reserve_alias() {
    let (dir, _, _) = write_temp_script(
        "entry",
        r#"(defvar lib) (import "lib.lisp" :as lib) (print lib/x)"#,
    );
    fs::write(dir.path().join("lib.lisp"), "(defvar x 42) (export x)").unwrap();
    dlisp_cmd()
        .current_dir(dir.path())
        .arg("entry.lisp")
        .assert()
        .success()
        .stdout("42\n");
    let output = check_cmd(&dir)
        .args(["entry.lisp", "--modules", "--format", "json"])
        .assert()
        .success()
        .stderr("");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.get_output().stdout).unwrap(),
        serde_json::json!({"version": 1, "file": "entry.lisp", "diagnostics": []})
    );
}

#[test]
fn repl_keeps_tasks_live_and_redefinitions_visible_between_submissions() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;
    let state = TempDir::new().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_dlisp"))
        .env("XDG_STATE_HOME", state.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        for line in BufReader::new(output).lines() {
            let line = line.unwrap();
            if line.ends_with("ready") {
                let _ = tx.send(());
            }
            text.push_str(&line);
            text.push('\n');
        }
        text
    });
    writeln!(input,"(defun price () 1)\n(defun total () (+ 10 (price)))\n(total)\n(spawn (lambda () (sleep 25) (print \"ready\")))").unwrap();
    let ready = rx.recv_timeout(Duration::from_secs(5));
    writeln!(input, "(defun price () 2)\n(total)").unwrap();
    drop(input);
    assert!(child.wait().unwrap().success());
    let text = reader.join().unwrap();
    assert!(ready.is_ok(), "{text}");
    assert!(
        text.contains("=> 11\n") && text.contains("=> 12\n"),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn compile_only_selects_a_linker_on_request() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, script, output) = write_temp_script("linker", "(print 42)");
    let driver = dir.path().join("cc");
    let args = dir.path().join("args");
    fs::write(
        &driver,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$ARGS_FILE\"\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&driver, fs::Permissions::from_mode(0o755)).unwrap();
    for linker in [None, Some("lld"), Some("mold"), Some("bfd"), Some("gold")] {
        let mut cmd = dlisp_cmd();
        cmd.env("PATH", dir.path())
            .env("ARGS_FILE", &args)
            .arg("compile")
            .arg(&script)
            .arg("-o")
            .arg(&output);
        if let Some(linker) = linker {
            cmd.args(["--linker", linker]);
        }
        cmd.assert()
            .code(1)
            .stderr(predicate::str::contains("Linking failed"));
        let actual = fs::read_to_string(&args).unwrap();
        assert_eq!(
            actual
                .lines()
                .filter_map(|s| s.strip_prefix("-fuse-ld="))
                .collect::<Vec<_>>(),
            linker.into_iter().collect::<Vec<_>>()
        );
        assert!(!output.exists());
    }
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .args(["--linker", "unknown"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("invalid value"));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compiled_recursion_reports_low_stack_and_recovers() {
    let source = r#"
        (defun walk (n a) (if (= n 0) a (walk (- n 1) (+ a 1))))
        (defun even-step (n) (if (= n 0) true (odd-step (- n 1))))
        (defun odd-step (n) (if (= n 0) false (even-step (- n 1))))
        (defun run (n)
          (let ((f (lambda (self n) (if (= n 0) 7 (self self (- n 1))))))
            (f f n)))
        (print (try (walk 1000000 0) (catch e (error-value e))))
        (print (try (even-step 1000000) (catch e (error-value e))))
        (print (try (run 1000000) (catch e (error-value e))))
        (print (walk 10 0) (even-step 10) (run 10))
    "#;
    let (_dir, script, output) = write_temp_script("stack_check", source);
    let expected =
        "Maximum evaluation depth exceeded (low stack space)\n".repeat(3) + "10 true 7\n";
    // Bound the CLI main stack independently of the parent shell's limit.
    Command::new("sh")
        .args(["-c", r#"ulimit -S -s 4096 && exec "$@""#, "sh"])
        .arg(env!("CARGO_BIN_EXE_dlisp"))
        .arg("--explain-jit")
        .arg(&script)
        .assert()
        .success()
        .stdout(expected.clone())
        .stderr(concat!(
            "JIT even-step: compiled after retry\n",
            "JIT odd-step: compiled after retry\n",
            "JIT run: compiled\n",
            "JIT walk: compiled\n",
        ));
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();
    // AOT runs its entry on a Tokio blocking worker.
    Command::new(output)
        .env("RUST_MIN_STACK", "2097152")
        .assert()
        .success()
        .stdout(expected);
}

#[test]
fn compiled_recursion_guard_does_not_reserve_a_lisp_name() {
    let (_dir, script, output) = write_temp_script(
        "stack_guard_name",
        "(defun dlisp_check_stack () 42)
         (print (dlisp_check_stack) (apply dlisp_check_stack []))",
    );
    dlisp_cmd()
        .arg("--explain-jit")
        .arg(&script)
        .assert()
        .success()
        .stdout("42 42\n")
        .stderr("JIT dlisp_check_stack: compiled\n");
    dlisp_cmd()
        .arg("compile")
        .arg(&script)
        .arg("-o")
        .arg(&output)
        .assert()
        .success();
    Command::new(output).assert().success().stdout("42 42\n");
}

#[cfg(unix)]
#[test]
fn compile_runtime_selection_is_independent_of_working_directory() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, script, output) = write_temp_script("runtime", "(print 42)");
    let root = dir.path().canonicalize().unwrap();
    let bin = root.join("bin/release");
    let debug = root.join("target/debug");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&debug).unwrap();
    let cli = bin.join("dlisp");
    fs::copy(env!("CARGO_BIN_EXE_dlisp"), &cli).unwrap();
    let adjacent = bin.join("libdlisp_runtime.a");
    let override_path = debug.join("libdlisp_runtime.a");
    fs::write(&adjacent, "release").unwrap();
    fs::write(&override_path, "debug").unwrap();

    let driver = root.join("cc");
    fs::write(&driver, "#!/bin/sh\nprintf '%s\\n' \"$@\" > args\n").unwrap();
    fs::set_permissions(&driver, fs::Permissions::from_mode(0o755)).unwrap();
    let compile = || {
        let mut cmd = Command::new(&cli);
        cmd.current_dir(&root)
            .env("PATH", &root)
            .arg("compile")
            .arg(&script);
        cmd
    };
    compile()
        .arg("-o")
        .arg(&output)
        .assert()
        .success()
        .stderr("");
    let args = || fs::read_to_string(root.join("args")).unwrap();
    assert!(args().lines().any(|arg| arg == adjacent.to_str().unwrap()));

    compile()
        .args([
            "--runtime",
            "target/debug/libdlisp_runtime.a",
            "--explain-link",
            "--linker",
            "lld",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            override_path.display().to_string(),
        ))
        .stderr(predicate::str::contains("profile=debug"))
        .stderr(predicate::str::contains("linker=lld"));
    assert!(args()
        .lines()
        .any(|arg| arg == override_path.to_str().unwrap()));
    compile()
        .args(["--runtime", "missing.a"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("missing.a"));
    compile()
        .arg("-o")
        .arg(&adjacent)
        .assert()
        .failure()
        .stderr(predicate::str::contains("same file"));
    assert_eq!(fs::read_to_string(adjacent).unwrap(), "release");

    fs::write(
        &script,
        r#"(defmacro move () (set-cwd "bin") 42) (print (move))"#,
    )
    .unwrap();
    compile()
        .args([
            "--runtime",
            "target/debug/libdlisp_runtime.a",
            "--explain-link",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            override_path.display().to_string(),
        ));
}
