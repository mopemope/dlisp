use assert_cmd::{cargo_bin_cmd, Command};
use std::fs;
use tempfile::TempDir;

#[test]
fn lambda_bindings_run_without_diagnostics_in_cli_and_aot() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("lambda_bindings.lisp");
    let binary = dir.path().join("lambda_bindings");
    let state = dir.path().join("state");
    let expected = "[7 nil 7 8 41 9 40]\n";
    fs::write(
        &source,
        include_str!("../../core/tests/fixtures/lambda_bindings.lisp"),
    )
    .unwrap();

    cargo_bin_cmd!("dlisp")
        .env("XDG_STATE_HOME", &state)
        .arg(&source)
        .assert()
        .success()
        .stdout(expected)
        .stderr("");

    cargo_bin_cmd!("dlisp")
        .env("XDG_STATE_HOME", &state)
        .arg("compile")
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .assert()
        .success()
        .stderr("");

    Command::new(&binary)
        .assert()
        .success()
        .stdout(expected)
        .stderr("");
}
