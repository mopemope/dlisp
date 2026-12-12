use assert_cmd::{cargo_bin_cmd, Command};
use std::fs;
use std::time::Duration;
use tempfile::TempDir;

#[test]
fn lambda_bindings_run_without_diagnostics_in_cli_and_aot() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("lambda_bindings.lisp");
    let binary = dir.path().join("lambda_bindings");
    let state = dir.path().join("state");
    let expected =
        "[7 nil 7 8 41 9 40]\n[41 2 [3 21 4 true 4] [1 5 5]]\n[4 4]\n[7 2]\n[2 2 7 7 [9 5] 10]\n";
    fs::write(
        &source,
        include_str!("../../core/tests/fixtures/lambda_bindings.lisp"),
    )
    .unwrap();

    cargo_bin_cmd!("dlisp")
        .env("XDG_STATE_HOME", &state)
        .timeout(Duration::from_secs(10))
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
        .timeout(Duration::from_secs(10))
        .assert()
        .success()
        .stdout(expected)
        .stderr("");
}
