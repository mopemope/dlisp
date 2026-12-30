use assert_cmd::cargo_bin_cmd;
use serde_json::Value;
use std::fs;
use tempfile::TempDir;

#[test]
fn catalog_is_filtered_and_distinguishes_execution_paths() {
    let all = cargo_bin_cmd!("dlisp").arg("--api").output().unwrap();
    assert!(all.status.success());
    assert!(all.stderr.is_empty());
    let data: Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!(data["version"], 1);
    let entries = data["functions"].as_array().unwrap();
    assert!(entries.len() > 200);
    assert!(!entries.iter().any(|item| item["name"] == "setq"));
    assert!(entries
        .windows(2)
        .all(|pair| pair[0]["name"].as_str() < pair[1]["name"].as_str()));
    for (name, compiled) in [
        ("apply", true),
        ("mapcat", true),
        ("reduce-kv", true),
        ("local-cell", true),
        ("sort-by", true),
        ("error-data", true),
        ("eval", false),
        ("-", true),
    ] {
        let out = cargo_bin_cmd!("dlisp")
            .arg(format!("--api={name}"))
            .output()
            .unwrap();
        assert!(out.status.success());
        let filtered: Value = serde_json::from_slice(&out.stdout).unwrap();
        let item = &filtered["functions"][0];
        assert_eq!(item, entries.iter().find(|e| e["name"] == name).unwrap());
        assert_eq!(item["aot"], compiled);
        assert_eq!(item["jit"], compiled);
        assert!(item["arguments"].is_array() && item["returns"].is_string());
        assert!(item["example"].as_str().unwrap().contains(name));
    }
    cargo_bin_cmd!("dlisp")
        .args(["--api", "not-a-function"])
        .assert()
        .code(1)
        .stdout("{\"functions\":[],\"version\":1}\n");
}

#[test]
fn structured_diagnostics_cover_read_parse_eval_and_compile_errors() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("code.lisp");
    for (body, compile, code) in [
        (None, false, "read_error"),
        (Some("("), false, "parse_error"),
        (Some("("), true, "parse_error"),
        (Some("\n  (missing)"), false, "runtime_error"),
        (Some("(defun main (x) x)"), true, "compile_error"),
    ] {
        if let Some(src) = body {
            fs::write(&file, src).unwrap();
        }
        let mut cmd = cargo_bin_cmd!("dlisp");
        if compile {
            cmd.arg("compile");
        }
        let out = cmd
            .current_dir(dir.path())
            .env("DLISP_DIAGNOSTICS", "json")
            .arg(&file)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let report: Value = serde_json::from_slice(&out.stderr).unwrap();
        let d = &report["diagnostics"][0];
        assert_eq!(d["code"], code);
        assert_eq!(report["file"], file.to_str().unwrap());
        if code == "runtime_error" {
            assert_eq!(d["line"], 2);
            assert_eq!(d["column"], 3);
            assert_eq!(d["byte_start"], 3);
        }
    }
}

#[test]
fn json_link_failures_clean_up_objects() {
    let dir = TempDir::new().unwrap();
    let tmp = dir.path().join("tmp");
    fs::create_dir(&tmp).unwrap();
    let file = dir.path().join("ok.lisp");
    fs::write(&file, "(defun main () 1)").unwrap();
    let out = cargo_bin_cmd!("dlisp")
        .env("TMPDIR", &tmp)
        .env("DLISP_DIAGNOSTICS", "json")
        .arg("compile")
        .arg(&file)
        .arg("--explain-link")
        .arg("-o")
        .arg(dir.path().join("missing/out"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(report["diagnostics"][0]["code"], "link_error");
    assert_eq!(fs::read_dir(tmp).unwrap().count(), 0);
}

#[test]
fn catalog_tracks_optional_results_and_parameters() {
    let out = cargo_bin_cmd!("dlisp").arg("--api").output().unwrap();
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    let entry = |name: &str| {
        data["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .unwrap()
    };
    for name in [
        "select-keys",
        "dissoc",
        "map-keys",
        "map-vals",
        "member?",
        "distinct",
        "partition",
        "interleave",
        "http-draining",
    ] {
        assert!(
            entry(name)["returns"]
                .as_str()
                .unwrap()
                .ends_with("-or-nil"),
            "{name}"
        );
    }
    for name in [
        "lazy-seq",
        "sequence",
        "transduce",
        "extend-type",
        "satisfies?",
        "derive",
        "underive",
        "isa?",
        "methods",
        "get-method",
        "prefer-method",
        "remove-method",
    ] {
        assert_eq!(entry(name)["module"], "clojure");
        assert_eq!(entry(name)["jit"], true);
    }
    for name in ["defprotocol", "defmulti", "defmethod"] {
        assert_eq!(entry(name)["top_level"], true);
        assert_eq!(entry(name)["jit"], false);
        assert_eq!(entry(name)["aot"], true);
    }
    for name in [
        "map", "filter", "reduce", "take", "drop", "cons", "first", "rest",
    ] {
        assert_eq!(entry(name)["module"], Value::Null);
        assert_eq!(entry(name)["extensions"][0]["module"], "clojure");
    }
    assert_eq!(entry("conj")["returns"], "sequence");
    assert_eq!(entry("thread-first-step")["module"], "core");
    assert_eq!(entry("thread-last-step")["module"], "core");
    assert_eq!(
        entry("reduce-kv")["arguments"],
        serde_json::json!(["f", "initial", "coll"])
    );
}

#[test]
fn aot_reports_the_innermost_uncaught_expression_without_source_files() {
    for release in [false, true] {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("start.lisp");
        let lib = dir.path().join("lib.lisp");
        let out = dir.path().join("app");
        let source =
            "(defun broken (x)\n  (try (throw :caught) (catch e nil))\n  (str \"日本\" (/ 1 x)))";
        fs::write(&lib, source).unwrap();
        fs::write(
            &file,
            "(require \"./lib.lisp\")\n(defun main () (broken 0))",
        )
        .unwrap();
        let mut cmd = cargo_bin_cmd!("dlisp");
        cmd.arg("compile");
        if release {
            cmd.arg("--release");
        }
        cmd.arg(&file).arg("-o").arg(&out).assert().success();
        let path = lib.canonicalize().unwrap();
        fs::remove_file(lib).unwrap();
        fs::remove_file(file).unwrap();
        let result = std::process::Command::new(&out)
            .env("DLISP_DIAGNOSTICS", "json")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        let report: Value = serde_json::from_slice(&result.stderr).unwrap();
        let d = &report["diagnostics"][0];
        assert_eq!(report["file"], path.to_str().unwrap());
        assert_eq!(d["phase"], "aot");
        assert_eq!(d["message"], "Division by zero");
        assert_eq!(d["line"], 3);
        assert_eq!(d["column"], 13);
        let start = source.find("(/").unwrap();
        assert_eq!(d["byte_start"], start);
        assert_eq!(d["byte_end"], start + "(/ 1 x)".len());
        let plain = std::process::Command::new(&out)
            .env_remove("DLISP_DIAGNOSTICS")
            .output()
            .unwrap();
        let msg = String::from_utf8_lossy(&plain.stderr);
        assert!(
            msg.contains("lib.lisp:3:13") && msg.contains("Division by zero"),
            "{msg}"
        );
    }
}

#[test]
fn aot_reports_top_level_import_and_callback_locations() {
    let dir = TempDir::new().unwrap();
    let lib = dir.path().join("module.lisp");
    fs::write(&lib, "(defun fail ()\n  (throw :imported))\n(defun ident (x) x)\n(defun nested () (ident\n    (/ 1 0)))\n(export fail nested)").unwrap();
    let file = dir.path().join("test.lisp");
    let bin = dir.path().join("run");
    for (body, path, line, col, message) in [
        (
            "(defun main ()\n  (println (abs false)))",
            &file,
            2,
            12,
            "abs requires a number",
        ),
        (
            "(import \"./module.lisp\" :as m)\n(m/nested)",
            &lib,
            5,
            5,
            "Division by zero",
        ),
        (
            "(defmacro bad () '[(throw :oops)])\n(bad)",
            &file,
            2,
            1,
            ":oops",
        ),
        (
            "(defmacro bad () '(defun main () (throw :oops)))\n(bad)",
            &file,
            2,
            1,
            ":oops",
        ),
        (
            "\n(progn (try (throw :caught) (catch e nil))\n  (throw :outer))",
            &file,
            3,
            3,
            ":outer",
        ),
        (
            "(import \"./module.lisp\" :as m)\n(m/fail)",
            &lib,
            2,
            3,
            ":imported",
        ),
        (
            "(defun main ()\n  (map (lambda (x)\n         (throw x)) [:callback]))",
            &file,
            3,
            10,
            ":callback",
        ),
        (
            "(defun main ()\n (try (throw :caught) (catch e\n  (throw :again))))",
            &file,
            3,
            3,
            ":again",
        ),
        (
            "(defun main ()\n  (if false (/ 1 0)\n    (/ 1 0)))",
            &file,
            3,
            5,
            "Division by zero",
        ),
        (
            "(defun main ()\n  (apply / [1 0]))",
            &file,
            2,
            3,
            "Division by zero",
        ),
    ] {
        fs::write(&file, body).unwrap();
        cargo_bin_cmd!("dlisp")
            .arg("compile")
            .arg(&file)
            .arg("-o")
            .arg(&bin)
            .assert()
            .success();
        let output = std::process::Command::new(&bin)
            .env("DLISP_DIAGNOSTICS", "json")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{body}");
        let report: Value = serde_json::from_slice(&output.stderr).unwrap();
        let d = &report["diagnostics"][0];
        assert_eq!(report["file"], path.to_str().unwrap(), "{body}");
        assert_eq!(d["message"], message, "{body}");
        assert_eq!(d["line"], line, "{body}");
        assert_eq!(d["column"], col, "{body}");
    }
}

#[test]
fn catalog_builtin_values_compile_together() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("catalog.lisp");
    let bin = dir.path().join("run");
    let output = cargo_bin_cmd!("dlisp").arg("--api").output().unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let names: Vec<_> = report["functions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["kind"] == "builtin")
        .map(|f| {
            assert_eq!(f["compiled_function_value"], true, "{f}");
            assert_eq!(f["jit"], true, "{f}");
            assert_eq!(f["aot"], true, "{f}");
            f["name"].as_str().unwrap()
        })
        .collect();
    assert!(names.len() >= 147);
    fs::write(
        &file,
        format!(
            "(defun main () (print (every (lambda (x) (= (type-of x) \"function\")) [{}])))",
            names.join(" ")
        ),
    )
    .unwrap();
    cargo_bin_cmd!("dlisp")
        .arg("--explain-jit")
        .arg(&file)
        .assert()
        .success()
        .stdout("true\n")
        .stderr("JIT main: compiled\n");
    cargo_bin_cmd!("dlisp")
        .arg("compile")
        .arg("--release")
        .arg(&file)
        .arg("-o")
        .arg(&bin)
        .assert()
        .success();
    let output = std::process::Command::new(bin).output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"true\n");
}

#[test]
fn core_data_examples_are_executable_in_jit_and_aot() {
    let dir = TempDir::new().unwrap();
    let catalog = cargo_bin_cmd!("dlisp").arg("--api").output().unwrap();
    let entries: Value = serde_json::from_slice(&catalog.stdout).unwrap();
    let mut program = String::from("(require \"core\")\n(defun main ()\n");
    let mut expected = String::new();
    let mut compiled = vec!["main"];
    for (name, result) in [
        ("if-let", "1"),
        ("if-some", "false"),
        ("when-some", "1"),
        ("some->>", "5"),
        ("comp", "4"),
        ("partial", "12"),
        ("complement", "true"),
        ("juxt", "[7 10]"),
        ("fnil", "5"),
        ("cond->", "7"),
        ("cond->>", "8"),
        ("doto", "3"),
        ("for", "[4 9]"),
        ("doseq", "1\n2\nnil"),
        ("get-in-or", "0"),
        ("index-by", "bb"),
        ("frequencies-by", "2"),
        ("distinct-by", "[-1 2]"),
        ("sum", "6"),
        ("sum-by", "3"),
        ("find-index", "1"),
        ("split-at", "[[1 2] [3]]"),
        ("not-empty", "nil"),
        ("string-blank?", "true"),
        ("string-join", "a, b"),
    ] {
        let item = entries["functions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .unwrap();
        assert_eq!(item["module"], "core");
        assert_eq!(item["jit"], true);
        assert_eq!(item["aot"], true);
        if item["kind"] == "function" {
            compiled.push(name);
        }
        let example = item["example"].as_str().unwrap();
        let expression = match name {
            "comp" | "juxt" => format!("({example} 2 5)"),
            "partial" => format!("({example} 2)"),
            "complement" => format!("({example} false)"),
            "fnil" => format!("({example} nil 5)"),
            "doto" => format!("(deref {example})"),
            "index-by" => format!("(get {example} 2)"),
            "frequencies-by" => format!("(get {example} 1)"),
            _ => example.to_string(),
        };
        program.push_str(&format!("  (println {expression})\n"));
        expected.push_str(result);
        expected.push('\n');
    }
    program.push_str(")\n");
    let file = dir.path().join("examples.lisp");
    fs::write(&file, program).unwrap();
    let run = cargo_bin_cmd!("dlisp")
        .arg("--explain-jit")
        .arg(&file)
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    assert_eq!(run.stdout, expected.as_bytes());
    let log = String::from_utf8(run.stderr).unwrap();
    for name in compiled {
        assert!(
            log.lines()
                .any(|line| line == format!("JIT {name}: compiled")),
            "{name}: {log}"
        );
    }
    for release in [false, true] {
        let out = dir.path().join("examples");
        let mut cmd = cargo_bin_cmd!("dlisp");
        cmd.arg("compile");
        if release {
            cmd.arg("--release");
        }
        cmd.arg(&file).arg("-o").arg(&out).assert().success();
        let run = std::process::Command::new(out).output().unwrap();
        assert!(run.status.success(), "{run:?}");
        assert_eq!(run.stdout, expected.as_bytes());
        assert!(run.stderr.is_empty());
    }
}
