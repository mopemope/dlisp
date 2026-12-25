use dlisp_core::ast::Value;
use dlisp_core::interpreter::{Interpreter, default_env};
use dlisp_core::parser::parse;

#[tokio::test]
async fn every_registered_builtin_can_cross_the_jit_boundary() {
    let mut env = default_env();
    let mut interpreter = Interpreter::new();
    let mut names: Vec<_> = env
        .borrow()
        .values
        .iter()
        .filter_map(|(name, f)| matches!(f, Value::NativeFunc(_)).then_some(name.clone()))
        .collect();
    names.sort();
    for group in names.chunks(25) {
        let name = format!("values-{}", group[0]);
        let code = format!("(defun {name} () [{}])", group.join(" "));
        interpreter
            .eval(parse(&code).unwrap().remove(0), &mut env)
            .await
            .unwrap();
        assert!(
            matches!(
                env.borrow().get(&name),
                Some(Value::UserFunc {
                    jit_code: Some(_),
                    ..
                })
            ),
            "{code}"
        );
        let result = interpreter
            .eval(parse(&format!("({name})")).unwrap().remove(0), &mut env)
            .await
            .unwrap();
        assert_eq!(
            result,
            Value::Vector(group.iter().map(|n| env.borrow().get(n).unwrap()).collect())
        );
    }
}
