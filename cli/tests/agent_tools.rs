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
    assert!(entries
        .windows(2)
        .all(|pair| pair[0]["name"].as_str() < pair[1]["name"].as_str()));
    for (name, compiled) in [
        ("apply", true),
        ("mapcat", true),
        ("reduce-kv", true),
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
    assert_eq!(entry("conj")["returns"], "sequence");
    assert_eq!(entry("thread-first-step")["module"], "core");
    assert_eq!(entry("thread-last-step")["module"], "core");
    assert_eq!(
        entry("reduce-kv")["arguments"],
        serde_json::json!(["f", "initial", "coll"])
    );
}
