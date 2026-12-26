use dlisp_core::{
    ast::Value,
    builtins::sys::init_script_args,
    forms::require::{normalize_source_dir, require_form},
    interpreter::{default_env, Interpreter},
    parser::diagnostics::{escape_source_name, line_column, parse_located_with_diagnostics},
};
use std::{fs, path::Path};

pub async fn run(file: &Path) -> i32 {
    match run_suite(file).await {
        Ok(status) => status,
        Err(message) => {
            eprintln!("{message}");
            1
        }
    }
}

async fn run_suite(file: &Path) -> Result<i32, String> {
    let name = escape_source_name(file.display());
    let source = fs::read_to_string(file).map_err(|e| format!("{name}: Read Error: {e}"))?;
    let forms = parse_located_with_diagnostics(file.display(), &source)?;
    init_script_args(Vec::new());
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    if let Some(parent) = file.parent() {
        env.borrow_mut()
            .push_source_dir(normalize_source_dir(parent));
    }
    require_form(&mut interpreter, &[Value::String("test".into())], &mut env)
        .await
        .map_err(|err| err.to_string())?;

    // Only direct declarations in this file belong to this suite. Explicit
    // imports can supply helpers but cannot add tests to the run.
    let mut tests = Vec::new();
    for form in forms {
        let declaration = matches!(&form.value, Value::List(items)
            if matches!(items.first(), Some(Value::Symbol(op)) if op == "deftest"));
        if declaration {
            tests.push(form);
        } else {
            interpreter
                .eval_located(form, &mut env)
                .await
                .map_err(|err| err.diagnostic("Setup error", interpreter.last_error.as_ref()))?;
        }
    }
    if tests.is_empty() {
        println!("No tests found");
        return Ok(3);
    }

    let mut passed = 0;
    let mut failed = 0;
    for form in tests {
        let offset = form.span.range.start;
        let location = || {
            let (line, column) = line_column(&source, offset);
            format!("{name}:{line}:{column}")
        };
        let declaration = interpreter.eval_located(form, &mut env).await;
        let (test, function) = match declaration {
            Ok(value) => match test_parts(value) {
                Some(parts) => parts,
                None => {
                    eprintln!("{}: expected (deftest name body...)", location());
                    failed += 1;
                    continue;
                }
            },
            Err(err) => {
                eprintln!(
                    "{}",
                    err.diagnostic("Invalid test", interpreter.last_error.take().as_ref())
                );
                failed += 1;
                continue;
            }
        };

        // Use the ordinary application path, in a fresh lambda scope per test.
        match interpreter
            .eval(Value::List(vec![function].into()), &mut env)
            .await
        {
            Ok(_) => {
                passed += 1;
                println!("PASS {test}");
            }
            Err(err) => {
                failed += 1;
                println!("FAIL {test}");
                let thrown = interpreter.last_error.take();
                eprintln!("{}: {}", location(), err.diagnostic(&test, thrown.as_ref()));
            }
        }
    }
    println!("{passed} passed, {failed} failed");
    Ok(i32::from(failed > 0))
}

fn test_parts(declaration: Value) -> Option<(String, Value)> {
    let Value::List(pair) = declaration else {
        return None;
    };
    let [Value::Symbol(name), Value::List(function)]: [Value; 2] = pair.to_vec().try_into().ok()?
    else {
        return None;
    };
    if !matches!(function.as_slice(), [Value::Symbol(op), Value::List(params), _, ..] if op == "lambda" && params.is_empty())
    {
        return None;
    }
    Some((name, Value::List(function)))
}
