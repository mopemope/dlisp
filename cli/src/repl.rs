mod help;

use crate::config::get_history_path;
use chumsky::error::RichReason;
use dlisp_core::interpreter::{default_env, Interpreter};
use dlisp_core::parser::diagnostics::format_parse_errors;
use dlisp_core::parser::{parse, parse_with_source};
use help::ReplHelper;
use rustyline::error::ReadlineError;
use rustyline::{history::DefaultHistory, Editor};

type ReplEditor = Editor<help::Completion, DefaultHistory>;

pub async fn run_repl() -> anyhow::Result<()> {
    let mut rl = ReplEditor::new()?;
    let history_path = get_history_path();

    if let Some(ref path) = history_path {
        if rl.load_history(path).is_err() {
            // No previous history
        }
    }

    let env = default_env();
    let mut interpreter = Interpreter::new();
    let mut helper = ReplHelper::new(env.clone(), &interpreter.forms);
    let mut pending = String::new();

    println!("Welcome to dlisp v0.1.0");
    loop {
        let prompt = if pending.is_empty() {
            "🐕️> "
        } else {
            "... "
        };
        helper.continuation = !pending.is_empty();
        rl.set_helper(Some(helper.completion()));
        let (editor, line) = tokio::task::spawn_blocking(move || {
            let line = rl.readline(prompt);
            (rl, line)
        })
        .await?;
        rl = editor;
        match line {
            Ok(line) => {
                if let Some(reply) = helper.command(&line) {
                    println!("{reply}");
                    continue;
                }
                if !pending.is_empty() {
                    pending.push('\n');
                }
                pending.push_str(&line);

                match parse_with_source("<repl>", &pending) {
                    Ok(vals) => {
                        rl.add_history_entry(pending.as_str())?;
                        for val in vals {
                            match interpreter.eval_located(val, &mut env.clone()).await {
                                Ok(res) => println!("=> {}", res),
                                Err(e) => eprintln!(
                                    "{}",
                                    e.diagnostic("Error", interpreter.last_error.as_ref())
                                ),
                            }
                        }
                    }
                    Err(errors)
                        if errors.iter().all(|error| {
                            error.span().start == pending.len()
                                && matches!(
                                    error.reason(),
                                    RichReason::ExpectedFound { found: None, .. }
                                )
                        }) =>
                    {
                        continue;
                    }
                    Err(errors) => {
                        rl.add_history_entry(pending.as_str())?;
                        eprintln!("{}", format_parse_errors("<repl>", &pending, &errors));
                    }
                }
                pending.clear();
            }
            Err(ReadlineError::Interrupted) => {
                println!("CTRL-C");
                if pending.is_empty() {
                    break;
                }
                pending.clear();
            }
            Err(ReadlineError::Eof) => {
                if !pending.is_empty() {
                    if let Err(errors) = parse(&pending) {
                        eprintln!("{}", format_parse_errors("<repl>", &pending, &errors));
                    }
                }
                println!("CTRL-D");
                break;
            }
            Err(err) => {
                println!("Error: {:?}", err);
                break;
            }
        }
    }
    if let Some(ref path) = history_path {
        save_history_quietly(&mut rl, path);
    }
    Ok(())
}

/// Best-effort history save: a save failure must not turn a clean REPL
/// exit (CTRL-C / CTRL-D) into an error exit; warn and keep exit 0.
fn save_history_quietly(rl: &mut ReplEditor, path: &std::path::Path) -> bool {
    if let Err(err) = rl.save_history(path) {
        eprintln!(
            "Warning: could not save REPL history to {}: {}",
            path.display(),
            err
        );
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_save_history_quietly_reports_failure_without_panicking() {
        let _guard = crate::TEST_PROCESS_LOCK.lock().unwrap();
        let mut rl = ReplEditor::new().expect("editor");
        // An empty history is a no-op success in rustyline; memory one
        // entry so the save actually writes.
        rl.add_history_entry("(+ 1 2)").expect("history entry");
        let temp = tempfile::tempdir().expect("tempdir");
        // A directory named history.txt makes the save fail cleanly
        // (rustyline creates missing parent dirs, so removal games won't
        // force an error — point at an unopenable path instead).
        std::fs::create_dir(temp.path().join("history.txt")).expect("poison path");

        assert!(!save_history_quietly(
            &mut rl,
            &temp.path().join("history.txt")
        ));
    }

    #[test]
    fn test_save_history_quietly_succeeds_on_writable_path() {
        let _guard = crate::TEST_PROCESS_LOCK.lock().unwrap();
        let mut rl = ReplEditor::new().expect("editor");
        rl.add_history_entry("(+ 1 2)").expect("history entry");
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("history.txt");

        assert!(save_history_quietly(&mut rl, &path));
    }
}
