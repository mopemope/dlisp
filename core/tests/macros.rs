use dlisp_core::ast::Value;
use dlisp_core::interpreter::{Interpreter, default_env};
use dlisp_core::parser::parse;

#[tokio::test]
async fn test_macro_simple() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();

    // (defmacro unless (cond body) (list 'if cond 'nil body))
    let code = "
    (defmacro unless (cond body) 
        (list 'if cond 'nil body))
    
    (unless (> 1 2) 42)
    ";

    let vals = parse(code).unwrap();
    let mut result = Value::Nil;
    for val in vals {
        result = interpreter.eval(val, &mut env).await.unwrap();
    }

    // (> 1 2) is false (nil), so if nil nil 42 -> 42
    assert_eq!(result, Value::Integer(42));
}

#[tokio::test]
async fn test_macro_expansion() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();

    // Define a macro that doubles its argument at compile time(expansion time)? NO.
    // Macros return AST.
    // (defmacro double_val (x) (list '+ x x))
    let code = "
    (defmacro double_val (x) 
        (list '+ x x))
    
    (double_val 10)
    ";

    let vals = parse(code).unwrap();
    let mut result = Value::Nil;
    for val in vals {
        result = interpreter.eval(val, &mut env).await.unwrap();
    }

    assert_eq!(result, Value::Integer(20));
}

#[tokio::test]
async fn test_macro_recursive_expansion() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();

    // Macro expanding into another macro
    // (defmacro inc (x) (list '+ x 1))
    // (defmacro inc2 (x) (list 'inc (list 'inc x)))
    let code = "
    (defmacro inc (x) (list '+ x 1))
    (defmacro inc2 (x) (list 'inc (list 'inc x)))
    
    (inc2 10)
    ";

    let vals = parse(code).unwrap();
    let mut result = Value::Nil;
    for val in vals {
        result = interpreter.eval(val, &mut env).await.unwrap();
    }

    assert_eq!(result, Value::Integer(12));
}

#[tokio::test]
async fn macros_inspect_map_data_and_forward_ordered_syntax() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let code = r#"
        (defmacro forward (x) (if (map? x) x nil))
        (defmacro literal () '{:a (throw 2) :a 0})
        (defmacro lookup (m k) (get m k))
        (defmacro extract (x) (get x :body))
        [(try (forward {:a (throw 1) :a 0}) (catch e (error-value e)))
         (try (literal) (catch e (error-value e)))
         (try (extract {:body {:a (throw 3) :a 0}}) (catch e (error-value e)))
         (try (eval '{:a (throw 4) :a 0}) (catch e (error-value e)))
         (get (macroexpand '(forward {:a (throw 5) :a 6})) :a)
         (lookup {[{:x 1 :y 2}] 7} [{:y 2 :x 1}])]
    "#;
    let mut result = Value::Nil;
    for form in parse(code).unwrap() {
        result = interpreter.eval(form, &mut env).await.unwrap();
    }
    assert_eq!(
        result,
        Value::Vector([1, 2, 3, 4, 6, 7].map(Value::Integer).to_vec().into())
    );
}

#[tokio::test]
async fn compiled_macro_helper_preserves_forwarded_map_syntax() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    for form in
        parse("(defun wrap (x) (list 'progn (car x))) (defmacro via (x) (wrap (list x)))").unwrap()
    {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    let Some(Value::UserFunc { jit_code, .. }) = env.borrow().get("wrap") else {
        panic!()
    };
    assert!(jit_code.is_some());
    let form = parse("(try (via {:a (throw 7) :a 0}) (catch e (error-value e)))")
        .unwrap()
        .remove(0);
    assert_eq!(
        interpreter.eval(form, &mut env).await.unwrap(),
        Value::Integer(7)
    );
}

#[tokio::test]
async fn ordinary_helper_returns_quoted_map_as_data_in_both_modes() {
    for compiled in [false, true] {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        for form in parse("(defun emit () '{:a (throw 7) :a 0}) (defmacro via () (emit))").unwrap()
        {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        let mut helper = env.borrow().get("emit").unwrap();
        let Value::UserFunc { jit_code, .. } = &mut helper else {
            panic!()
        };
        assert!(jit_code.is_some());
        if !compiled {
            *jit_code = None;
        }
        env.borrow_mut().set("emit".into(), helper);
        for form in parse("(get (via) :a) (get (eval (emit)) :a)").unwrap() {
            assert_eq!(
                interpreter.eval(form, &mut env).await.unwrap(),
                Value::Integer(0)
            );
        }
    }
}

#[tokio::test]
async fn compiled_macro_helper_builds_runtime_map_keys() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    for form in parse("(defun mapper (x) (hash-map x 42)) (defmacro lookup (x) (get (mapper x) x))")
        .unwrap()
    {
        interpreter.eval(form, &mut env).await.unwrap();
    }
    let Some(Value::UserFunc { jit_code, .. }) = env.borrow().get("mapper") else {
        panic!()
    };
    assert!(jit_code.is_some());
    let form = parse("(lookup {:a 1})").unwrap().remove(0);
    assert_eq!(
        interpreter.eval(form, &mut env).await.unwrap(),
        Value::Integer(42)
    );
}
