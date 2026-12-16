mod check;
mod compile;
mod config;
mod repl;

// Rustyline temporarily changes the process-wide umask while saving history.
// Serialize CLI tests that create files/directories or mutate the environment.
#[cfg(test)]
static TEST_PROCESS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

use clap::{Parser, Subcommand};
use config::setup_logging;
use dlisp_core::ast::Value;
use dlisp_core::builtins::sys::init_script_args;
use dlisp_core::forms::require::normalize_source_dir;
use dlisp_core::interpreter::{default_env, Interpreter};
use dlisp_core::parser::diagnostics::parse_with_diagnostics;
use std::ffi::OsString;
use std::path::PathBuf;
use std::{env, fs};
use tracing::info;

#[derive(Parser, Debug)]
#[command(
    version,
    args_conflicts_with_subcommands = true,
    override_usage = "dlisp [--explain-jit] [FILE [[--] ARG...]]\n       dlisp --check FILE [--format text|json]\n       dlisp <COMMAND>"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Optional script file to execute if no subcommand is given
    #[arg(required = false)]
    file: Option<PathBuf>,

    /// Parse one UTF-8 file without executing it
    #[arg(long, value_name = "FILE", conflicts_with_all = ["file", "explain_jit"])]
    check: Option<PathBuf>,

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

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let (args, script_args) = parse_cli();
    if let Some(file) = args.check {
        if !check::run(&file, args.format.unwrap_or(check::Format::Text)) {
            std::process::exit(1);
        }
        return Ok(());
    }

    let _guard = setup_logging();

    if let Some(cmd) = args.command {
        match cmd {
            Commands::Compile {
                file,
                output,
                optimize,
                release,
            } => {
                compile::compile_file(file, output, optimize, release).await?;
            }
        }
        return Ok(());
    }

    info!("Starting dlisp REPL...");
    let local = tokio::task::LocalSet::new();

    local
        .run_until(async move {
            if let Some(file) = args.file {
                init_script_args(script_args);
                let content = fs::read_to_string(&file)?;
                let mut env = default_env();
                if let Some(parent) = file.parent() {
                    env.borrow_mut()
                        .push_source_dir(normalize_source_dir(parent));
                }
                let mut interpreter = Interpreter::new();
                match parse_with_diagnostics(file.display(), &content) {
                    Ok(vals) => {
                        let report_jit = args.explain_jit.then(|| interpreter.explain_script_jit());
                        let explain = || {
                            if let Some(report) = report_jit {
                                report();
                            }
                        };
                        for val in vals {
                            if let Err(e) = interpreter.eval(val, &mut env).await {
                                eprintln!("\x1b[31mError:\x1b[0m {}", e);
                                explain();
                                std::process::exit(1);
                            }
                        }

                        // Check for main entry point
                        let main_val = env.borrow().get("main");
                        if let Some(main_val) = main_val {
                            if let Value::UserFunc { .. } = main_val {
                                if let Err(e) = interpreter.apply(main_val, vec![], &mut env).await
                                {
                                    eprintln!("\x1b[31mError in main:\x1b[0m {}", e);
                                    explain();
                                    std::process::exit(1);
                                }
                            }
                        }

                        explain();
                        Ok(())
                    }
                    Err(diagnostic) => {
                        eprintln!("{diagnostic}");
                        std::process::exit(1);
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
