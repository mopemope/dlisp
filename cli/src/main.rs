mod check;
mod compile;
mod config;
mod diagnostics;
mod format;
mod repl;
mod test_runner;

// Rustyline temporarily changes the process-wide umask while saving history.
// Serialize CLI tests that create files/directories or mutate the environment.
#[cfg(test)]
static TEST_PROCESS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

use clap::{Parser, Subcommand};
use config::setup_logging;
use dlisp_core::builtins::sys::init_script_args;
use dlisp_core::forms::require::normalize_source_dir;
use dlisp_core::interpreter::{default_env, Interpreter};
use dlisp_runtime::telemetry;
use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use tracing::info;

#[derive(Parser, Debug)]
#[command(
    version,
    args_conflicts_with_subcommands = true,
    group(clap::ArgGroup::new("formatting")
        .args(["fmt", "fmt_check"])
        .conflicts_with_all(["file", "check", "format", "test", "explain_jit"])),
    override_usage = "dlisp [--explain-jit] [FILE [[--] ARG...]]\n       dlisp --api [NAME]\n       dlisp --check FILE [--modules] [--format text|json]\n       dlisp --fmt FILE\n       dlisp --fmt-check FILE\n       dlisp --test FILE\n       dlisp <COMMAND>"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Optional script file to execute if no subcommand is given
    #[arg(required = false)]
    file: Option<PathBuf>,

    /// Print all public language entries or a single named entry as JSON
    #[arg(long, value_name="NAME", num_args=0..=1,
        conflicts_with_all=["file","check","test","fmt","fmt_check","explain_jit"])]
    api: Option<Option<String>>,

    /// Parse one UTF-8 file without executing it
    #[arg(long, value_name = "FILE", conflicts_with_all = ["file", "explain_jit"])]
    check: Option<PathBuf>,

    /// Validate direct top-level imports and their transitive dependencies
    #[arg(long, requires = "check")]
    modules: bool,

    /// Print formatted source without executing or modifying the file
    #[arg(long, value_name = "FILE")]
    fmt: Option<PathBuf>,

    /// Check formatting without executing or modifying the file
    #[arg(long, value_name = "FILE")]
    fmt_check: Option<PathBuf>,

    /// Run the named Lisp tests in one file (executes code)
    #[arg(long, value_name = "FILE", conflicts_with_all = ["file", "check", "format", "explain_jit"])]
    test: Option<PathBuf>,

    /// Syntax check output format (default: text)
    #[arg(long, value_enum, requires = "check")]
    format: Option<check::Format>,

    /// Report final JIT compilation results and interpreter fallbacks on stderr
    #[arg(long, requires = "file")]
    explain_jit: bool,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Compile a script to a native executable
    Compile {
        /// Source file
        file: PathBuf,
        /// Output filename
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Enable optimization (speed)
        #[arg(short = 'O', long = "optimize")]
        optimize: bool,
        /// Release mode (speed_and_size optimization, verifier disabled)
        #[arg(long = "release")]
        release: bool,
        /// Ask cc to use this linker (default: system linker)
        #[arg(long, value_parser = ["bfd", "gold", "lld", "mold"])]
        linker: Option<String>,
        /// Link this runtime archive instead of searching for one
        #[arg(long, value_name = "PATH")]
        runtime: Option<PathBuf>,
        /// Show the runtime path, inferred profile and linker on stderr
        #[arg(long)]
        explain_link: bool,
    },
}

fn parse_cli() -> (Cli, Vec<OsString>) {
    let mut argv: Vec<_> = env::args_os().collect();
    // Once a file is selected, even recognized options and subcommands are
    // script arguments. Only send the CLI prefix through clap.
    let first = 1 + usize::from(argv.get(1).is_some_and(|arg| arg == "--explain-jit"));
    let file_index = match argv.get(first) {
        Some(arg) if arg == "--" && argv.len() > first + 1 => Some(first + 1),
        Some(arg)
            if arg != "compile"
                && arg != "help"
                && (arg == "-" || !arg.as_encoded_bytes().starts_with(b"-")) =>
        {
            Some(first)
        }
        _ => None,
    };
    let mut script_args = Vec::new();
    if let Some(index) = file_index {
        script_args = argv.split_off(index + 1);
        if index == first && script_args.first().is_some_and(|arg| arg == "--") {
            script_args.remove(0);
        }
    }
    (Cli::parse_from(argv), script_args)
}

fn main() -> anyhow::Result<()> {
    let result = run();
    telemetry::finish(i32::from(result.is_err()));
    result
}

#[tokio::main(flavor = "current_thread")]
async fn run() -> anyhow::Result<()> {
    let (args, script_args) = parse_cli();
    if let Some(filter) = args.api {
        let entries = dlisp_core::api::catalog();
        let functions: Vec<_> = entries
            .into_values()
            .filter(|item| filter.as_ref().is_none_or(|s| item["name"] == s.as_str()))
            .collect();
        let missing = functions.is_empty();
        println!("{}", serde_json::json!({"version":1,"functions":functions}));
        if missing {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(file) = args.fmt.as_ref().or(args.fmt_check.as_ref()) {
        let status = format::run(file, args.fmt_check.is_some()).unwrap_or_else(|error| {
            eprintln!("{error}");
            3
        });
        std::process::exit(status);
    }
    if let Some(file) = args.check {
        if !check::run(
            &file,
            args.format.unwrap_or(check::Format::Text),
            args.modules,
        ) {
            std::process::exit(1);
        }
        return Ok(());
    }

    if let Some(file) = args.test {
        let local = tokio::task::LocalSet::new();
        let status = local.run_until(test_runner::run(&file)).await;
        std::process::exit(status);
    }

    let _guard = setup_logging();

    if let Some(cmd) = args.command {
        match cmd {
            Commands::Compile {
                file,
                output,
                optimize,
                release,
                linker,
                runtime,
                explain_link,
            } => {
                compile::compile_file(
                    file.clone(),
                    output,
                    optimize,
                    release,
                    linker.as_deref(),
                    runtime,
                    explain_link,
                )
                .await
                .inspect_err(|error| {
                    if diagnostics::enabled() {
                        diagnostics::fail(
                            &file.to_string_lossy(),
                            "compile_error",
                            "compile",
                            &error.to_string(),
                            None,
                        );
                    }
                })?;
            }
        }
        return Ok(());
    }

    init_script_args(script_args);
    info!("Starting dlisp REPL...");
    let local = tokio::task::LocalSet::new();

    local
        .run_until(async move {
            if let Some(file) = args.file {
                telemetry::start("script");
                let content = diagnostics::read(&file)?;
                let mut env = default_env();
                if let Some(parent) = file.parent() {
                    env.borrow_mut()
                        .push_source_dir(normalize_source_dir(parent));
                }
                let mut interpreter = Interpreter::new();
                match diagnostics::parse(&file, &content) {
                    Ok(vals) => {
                        let report_jit = args.explain_jit.then(|| interpreter.explain_script_jit());
                        let explain = || {
                            if let Some(report) = report_jit {
                                report();
                            }
                        };
                        for val in vals {
                            if let Err(e) = interpreter.eval_located(val, &mut env).await {
                                diagnostics::runtime(
                                    &file,
                                    &e,
                                    interpreter.last_error.as_ref(),
                                    "eval",
                                );
                                eprintln!(
                                    "{}",
                                    e.diagnostic("Error", interpreter.last_error.as_ref())
                                );
                                explain();
                                dlisp_runtime::sys::exit_failure();
                            }
                        }

                        if let Err(e) = interpreter.run_main(&mut env).await {
                            diagnostics::runtime(
                                &file,
                                &e,
                                interpreter.last_error.as_ref(),
                                "main",
                            );
                            eprintln!(
                                "{}",
                                e.diagnostic("Error in main", interpreter.last_error.as_ref())
                            );
                            explain();
                            dlisp_runtime::sys::exit_failure();
                        }

                        explain();
                        Ok(())
                    }
                    Err(diagnostic) => {
                        eprintln!("{diagnostic}");
                        dlisp_runtime::sys::exit_failure();
                    }
                }
            } else {
                repl::run_repl().await
            }
        })
        .await
}

#[cfg(test)]
mod tests {

    use crate::config::get_history_path;
    use std::env;

    #[test]
    fn test_get_history_path_xdg() {
        let _guard = crate::TEST_PROCESS_LOCK.lock().unwrap();

        // Create a temporary directory to act as XDG_STATE_HOME
        let temp_dir = tempfile::tempdir().expect("failed to create temp dir");
        let temp_path = temp_dir.path().to_path_buf();

        // Set XDG_STATE_HOME to the temp directory
        // unsafe block is needed because setting env vars in multi-threaded tests is unsafe
        // distinct test scope is required
        unsafe {
            env::set_var("XDG_STATE_HOME", &temp_path);
        }

        let history_path = get_history_path();

        // Cleanup env var just in case (though test isolation makes this tricky in parallel)
        unsafe {
            env::remove_var("XDG_STATE_HOME");
        }

        assert!(history_path.is_some());
        let path = history_path.unwrap();

        // expected path: $XDG_STATE_HOME/dlisp/history.txt
        let expected = temp_path.join("dlisp").join("history.txt");
        assert_eq!(path, expected);

        // Verify directory was created
        assert!(temp_path.join("dlisp").exists());
        assert!(temp_path.join("dlisp").is_dir());
    }
}
