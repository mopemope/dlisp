//! Interpreter-semantics tests for the concurrency builtins
//! (`chan` / `send` / `recv` / `try-recv` / `close` and `atom` family).
//!
//! Compiled-path parity is pinned by `example-lisp/concurrency.lisp` in
//! `cli/tests/parity_golden_tests.rs`.

use dlisp_core::ast::Value;
use dlisp_core::interpreter::default_interpreter;
use dlisp_core::parser::parse;
use std::cell::RefCell;
use std::rc::Rc;

fn setup() -> (
    dlisp_core::interpreter::Interpreter,
    Rc<RefCell<dlisp_core::environment::Environment>>,
) {
    (
        default_interpreter(),
        dlisp_core::interpreter::default_env(),
    )
}

async fn eval_str(
    src: &str,
    interpreter: &mut dlisp_core::interpreter::Interpreter,
    env: &mut Rc<RefCell<dlisp_core::environment::Environment>>,
) -> Value {
    let exprs = parse(src).unwrap();
    let mut result = Value::Nil;
    for expr in exprs {
        result = interpreter.eval(expr, env).await.unwrap();
    }
    result
}

#[tokio::test]
async fn test_chan_send_returns_true_and_recv_delivers() {
    let (mut i, mut e) = setup();
    let res = eval_str("(let ((ch (chan))) (send ch 42) (recv ch))", &mut i, &mut e).await;
    assert_eq!(res, Value::Integer(42));
}

#[tokio::test]
async fn test_try_recv_on_empty_channel_is_nil() {
    let (mut i, mut e) = setup();
    let res = eval_str("(try-recv (chan))", &mut i, &mut e).await;
    assert_eq!(res, Value::Nil);
}

#[tokio::test]
async fn test_try_recv_returns_pending_value() {
    let (mut i, mut e) = setup();
    let res = eval_str(
        "(let ((ch (chan))) (send ch :kw) (try-recv ch))",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(res, Value::Keyword("kw".to_string()));
}

#[tokio::test]
async fn test_recv_preserves_fifo_order() {
    let (mut i, mut e) = setup();
    let res = eval_str(
        "(let ((ch (chan))) (send ch 1) (send ch 2) (+ (* (recv ch) 10) (recv ch)))",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(res, Value::Integer(12));
}

#[tokio::test]
async fn recv_delivers_nil_without_consuming_the_next_message() {
    for compiled in [false, true] {
        let (mut i, mut e) = setup();
        eval_str(
            "(defun probe (ch)
               [(send ch nil) (send ch 42) (recv ch) (try-recv ch)])",
            &mut i,
            &mut e,
        )
        .await;
        let mut probe = e.borrow().get("probe").unwrap();
        let Value::UserFunc { jit_code, .. } = &mut probe else {
            panic!("expected probe function");
        };
        assert!(jit_code.is_some());
        if !compiled {
            *jit_code = None;
            e.borrow_mut().set("probe".into(), probe);
        }
        assert_eq!(
            eval_str("(probe (chan))", &mut i, &mut e).await,
            Value::vector(vec![
                Value::Bool(true),
                Value::Bool(true),
                Value::Nil,
                Value::Integer(42),
            ]),
            "compiled={compiled}"
        );
    }
}

#[tokio::test]
async fn test_close_makes_send_return_false() {
    let (mut i, mut e) = setup();
    let res = eval_str("(let ((ch (chan))) (close ch) (send ch 1))", &mut i, &mut e).await;
    assert_eq!(res, Value::Bool(false));
}

#[tokio::test]
async fn test_close_is_idempotent() {
    let (mut i, mut e) = setup();
    let res = eval_str(
        "(let ((ch (chan))) (close ch) (close ch) (send ch 1))",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(res, Value::Bool(false));
}

#[tokio::test]
async fn test_recv_drains_then_returns_nil_after_close() {
    let (mut i, mut e) = setup();
    let res = eval_str(
        "(let ((ch (chan))) (send ch 7) (close ch) (list (recv ch) (recv ch)))",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(res, Value::list(vec![Value::Integer(7), Value::Nil]));
}

#[tokio::test]
async fn test_spawned_task_communicates_via_channel() {
    let local = tokio::task::LocalSet::new();
    let res = local
        .run_until(async move {
            let (mut i, mut e) = setup();
            // The producer shares this thread. Waiting for a notification
            // must leave the executor free to run it.
            eval_str(
                "(require \"core\")\
                 (defun fill (out) (send out 99))\
                 (let ((ch (chan)))\
                   (spawn fill ch)\
                   (recv ch))",
                &mut i,
                &mut e,
            )
            .await
        })
        .await;
    assert_eq!(res, Value::Integer(99));
}

#[tokio::test]
async fn test_channel_values_are_identical_handles() {
    let (mut i, mut e) = setup();
    let res = eval_str("(let ((ch (chan))) (= ch ch))", &mut i, &mut e).await;
    assert_eq!(res, Value::Bool(true));
}

#[tokio::test]
async fn test_atom_deref_reset() {
    let (mut i, mut e) = setup();
    let res = eval_str(
        "(let ((a (atom 10))) (reset! a 20) (deref a))",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(res, Value::Integer(20));
}

#[tokio::test]
async fn test_reset_returns_new_value() {
    let (mut i, mut e) = setup();
    let res = eval_str("(reset! (atom 1) 5)", &mut i, &mut e).await;
    assert_eq!(res, Value::Integer(5));
}

#[tokio::test]
async fn test_atoms_are_independent() {
    let (mut i, mut e) = setup();
    let res = eval_str(
        "(let ((a (atom 1)) (b (atom 2))) (reset! a 100) (list (deref a) (deref b)))",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(
        res,
        Value::list(vec![Value::Integer(100), Value::Integer(2)])
    );
}

#[tokio::test]
async fn test_type_predicates() {
    let (mut i, mut e) = setup();
    let res = eval_str(
        "(list \
         (channel? (chan)) (channel? (atom 1)) (channel? 1) \
         (atom? (atom 1)) (atom? (chan)) (atom? \"s\"))",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(
        res,
        Value::list(vec![
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(false),
        ])
    );
}

#[tokio::test]
async fn test_type_of_names() {
    let (mut i, mut e) = setup();
    let res = eval_str(
        "(list (type-of (chan)) (type-of (atom nil)))",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(
        res,
        Value::list(vec![
            Value::String("channel".to_string()),
            Value::String("atom".to_string()),
        ])
    );
}

#[tokio::test]
async fn test_send_requires_channel() {
    let (mut i, mut e) = setup();
    let exprs = parse("(send 1 2)").unwrap();
    let result = i.eval(exprs[0].clone(), &mut e).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_channels_flow_through_collections() {
    let (mut i, mut e) = setup();
    let res = eval_str(
        "(require \"core\")\
         (defvar a (atom 0))\
         (defvar ch (chan))\
         (send ch {:x 1})\
         (defvar m (recv ch))\
         (reset! a (get m :x))\
         (deref a)",
        &mut i,
        &mut e,
    )
    .await;
    assert_eq!(res, Value::Integer(1));
}

#[tokio::test]
async fn recv_without_local_peers_stays_compiled() {
    let (mut i, mut e) = setup();
    eval_str("(defun receive-one (ch) (recv ch))", &mut i, &mut e).await;
    let mut f = e.borrow().get("receive-one").unwrap();
    let Value::UserFunc { jit_code, body, .. } = &mut f else {
        panic!("expected receive-one function");
    };
    assert!(jit_code.is_some());
    // Make interpreter fallback visible without relying on the diagnostic.
    *body = vec![Value::Integer(0)];
    e.borrow_mut().set("receive-one".into(), f);
    assert_eq!(
        eval_str(
            "(let ((ch (chan))) (send ch 42) (receive-one ch))",
            &mut i,
            &mut e
        )
        .await,
        Value::Integer(42)
    );
}

#[tokio::test]
async fn pmap_is_compiled_and_preserves_input_order() {
    let (mut i, mut e) = setup();
    eval_str(
        "(defun parallel (xs) (pmap 2 (lambda (x) (* x x)) xs))",
        &mut i,
        &mut e,
    )
    .await;
    assert!(matches!(
        e.borrow().get("parallel"),
        Some(Value::UserFunc {
            jit_code: Some(_),
            ..
        })
    ));
    assert_eq!(
        eval_str("(parallel [3 1 2])", &mut i, &mut e).await,
        Value::vector(vec![
            Value::Integer(9),
            Value::Integer(1),
            Value::Integer(4)
        ])
    );
}

#[tokio::test]
async fn pmap_callbacks_preserve_rebindings_in_returned_and_thrown_closures() {
    for body in [
        "(nth (pmap 1 (lambda (x) (lambda () (val))) [0]) 0)",
        "(try (pmap 1 (lambda (x) (throw (lambda () (val)))) [0]) (catch e (error-value e)))",
        "(let ((f (local-cell nil))) (pmap 1 (lambda (x) (f (lambda () (val)))) [0]) (f))",
    ] {
        let (mut i, mut e) = setup();
        let program = format!(
            "(defun val () 1)
             (defun make () {body})
             (defvar f (make))
             (defun val () 2)
             (f)"
        );
        assert_eq!(
            eval_str(&program, &mut i, &mut e).await,
            Value::Integer(2),
            "{body}"
        );
        assert!(matches!(
            e.borrow().get("make"),
            Some(Value::UserFunc {
                jit_code: Some(_),
                ..
            })
        ));
    }
}

// Drive a single poll by hand: an OS-thread operation must wake the parked
// future itself, without a timer tick or a turn of the local executor.
#[derive(Default)]
struct Signal(std::sync::atomic::AtomicBool);

impl std::task::Wake for Signal {
    fn wake(self: std::sync::Arc<Self>) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}

fn parked<F: Future + ?Sized>(future: std::pin::Pin<&mut F>) -> impl Fn() -> bool + use<F> {
    use std::sync::{Arc, atomic::Ordering};
    let signal = Arc::new(Signal::default());
    let waker = std::task::Waker::from(signal.clone());
    assert!(
        future
            .poll(&mut std::task::Context::from_waker(&waker))
            .is_pending()
    );
    signal.0.store(false, Ordering::Release);
    move || signal.0.load(Ordering::Acquire)
}

#[tokio::test]
async fn channel_changes_wake_parked_interpreter_operations() {
    use dlisp_core::builtins::concurrency::*;
    let ch = chan(&[Value::Integer(1)]).await.unwrap();
    let Value::Channel(root) = ch.clone() else {
        unreachable!()
    };
    let mut receiver = recv(std::slice::from_ref(&ch));
    let mut selector = select(&[Value::vector(vec![ch.clone()]), Value::Integer(30000)]);
    let mut timed = recv_timeout(&[ch.clone(), Value::Integer(30000)]);
    let received = parked(receiver.as_mut());
    let selected = parked(selector.as_mut());
    let timed_ready = parked(timed.as_mut());
    std::thread::spawn(move || unsafe {
        dlisp_runtime::dlisp_chan_send(root.ptr(), dlisp_runtime::dlisp_make_nil());
    })
    .join()
    .unwrap();
    assert!(received() && selected() && timed_ready());
    let mut sender = send(&[ch.clone(), Value::Integer(42)]);
    let sent = parked(sender.as_mut());
    assert_eq!(receiver.await.unwrap(), Value::Nil);
    assert!(sent());
    assert_eq!(sender.await.unwrap(), Value::Bool(true));
    assert_eq!(
        selector.await.unwrap(),
        Value::vector(vec![
            Value::Keyword("value".into()),
            Value::Integer(0),
            Value::Integer(42)
        ])
    );
    let closed = parked(timed.as_mut());
    close(&[ch]).await.unwrap();
    assert!(closed());
    assert_eq!(
        timed.await.unwrap(),
        Value::vector(vec![Value::Keyword("closed".into()), Value::Nil])
    );
}

#[tokio::test]
async fn task_completion_wakes_all_joiners_even_if_worker_never_started() {
    use dlisp_runtime::jobs::Worker;
    for run in [true, false] {
        let (job, worker) = Worker::start(None).unwrap();
        let worker = worker.unwrap();
        let (_, env) = setup();
        let Some(Value::NativeFunc(join)) = env.borrow().get("join") else {
            unreachable!()
        };
        let mut first = join(&[Value::Task(job.root())]);
        let mut second = join(&[Value::Task(job.root()), Value::Integer(30000)]);
        let a = parked(first.as_mut());
        let b = parked(second.as_mut());
        if run {
            unsafe {
                worker
                    .run(async { Ok(dlisp_runtime::dlisp_make_int(7)) })
                    .await
            };
        } else {
            drop(worker);
        }
        assert!(a() && b());
        let expected = if run {
            ("ok", Value::Integer(7))
        } else {
            ("cancelled", Value::Nil)
        };
        let expected = Value::vector(vec![Value::Keyword(expected.0.into()), expected.1]);
        assert_eq!(first.await.unwrap(), expected);
        assert_eq!(second.await.unwrap(), expected);
    }
}

#[test]
fn embedded_channel_timeout_works_without_a_host_timer() {
    use dlisp_core::builtins::concurrency::{chan, recv_timeout};
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let ch = chan(&[]).await.unwrap();
            let result = recv_timeout(&[ch, Value::Integer(2)]).await.unwrap();
            assert_eq!(
                result,
                Value::vector(vec![Value::Keyword("timeout".into()), Value::Nil])
            );
        });
}
