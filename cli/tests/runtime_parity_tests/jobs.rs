use super::*;

fn all(body: &str, expected: &str) {
    run_case_in_modes(
        body,
        expected,
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn tasks_report_results_failures_and_cancellation() {
    all(r#"
    (let ((t (task + 2 3)))
      (print [(task? t) (await t) (join t) (task-status t) (cancel t)]))
    (print (join (task (lambda () (throw :broken)))))
    (print (try (await (task (lambda () (throw :bad)))) (catch e (error-value e))))
    (let* ((q (chan)) (job (task recv q)))
      (print (join job 0))
      (print (cancel job))
      (print (join job)))
    (print (join (task-timeout 20 sleep 3000)))"#,
    "[true 5 [:ok 5] :ok false]\n[:error :broken]\n:bad\n[:timeout nil]\ntrue\n[:cancelled nil]\n[:cancelled nil]\n");
}

#[test]
fn bytes_and_clocks() {
    all(
        r#"
    (print (utf8-encode "猫"))
    (print (utf8-decode [231 140 171]))
    (print (try (utf8-decode [255]) (catch e :bad)))
    (print (try (utf8-decode [0]) (catch e :bad)))
    (let ((now (monotonic-ms)))
      (print [(>= (monotonic-ms) now) (> (unix-ms) 0) (= (remaining-ms now) 0)]))"#,
        "[231 140 171]\n猫\n:bad\n:bad\n[true true true]\n",
    );
}

#[test]
fn job_scopes_timers_and_compute_deadlines() {
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("timers.lisp");
        let body = r#"
    (let* ((q (chan)) (r (chan))
           (p (task (lambda ()
               (with-task (t (lambda () (send r true) (sleep 5000)))
                 (send q t) (while true 1)))))
           (c (recv q)))
       (recv r) (cancel p) (print (join p 2000)) (print (task-status c)))
    (print (await (after-ms 1 + 2 3)))
    (let* ((q (chan 1)) (ticks (every-ms 5 send q 42)))
      (print (recv-timeout q 2000))
      (cancel ticks)
      (print (join ticks)))
    (print (with-task (t + 1 2) (await t)))
    (print (try (with-task (t sleep 10000) (throw :quit)) (catch e (error-value e))))
    (print (join (task-timeout 10 (lambda () (while true 1)))))"#;
        let program = if mode == "interpreter" {
            body.to_string()
        } else {
            format!("(defun main () {body})")
        };
        fs::write(&source, format!("(require \"core\")\n{program}")).unwrap();
        let mut cmd = source_command(&source, mode, &dir);
        cmd.current_dir(dir.path())
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("[:cancelled nil]\n:cancelled\n5\n[:value 42]\n[:cancelled nil]\n3\n:quit\n[:cancelled nil]\n");
    }
}

#[test]
fn roots_are_released_after_jobs_and_spawn() {
    run_case_in_modes(
        r#"
    (let ((done (chan)))
      (dotimes (i 200)
        (let ((cell (atom (ref (chan 1)))))
          (unless (channel? (deref (deref cell))) (throw :lost))
          (spawn send done i)
          (recv done)
          (await (task + i 1))))
      (sleep 50)
      (print (< (gc-root-count) 10)))"#,
        "true\n",
        0,
        &["interpreter", "jit", "aot", "aot-release"],
    );
}

#[test]
fn two_dlisp_processes_round_trip_json() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example-lisp");
    with_http_server(&examples.join("http_server.lisp"), &[], |mode, addr, _| {
        let dir = TempDir::new().unwrap();
        let mut client = source_command(&examples.join("service_request.lisp"), mode, &dir);
        client
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path())
            .arg(format!("http://{addr}/echo"))
            .timeout(Duration::from_secs(12))
            .assert()
            .success()
            .stdout("200\n猫\n");
    });
}

#[test]
fn zero_timeout_and_sleep_results_are_consistent() {
    all(
        r#"
        (dotimes (i 300)
          (let ((t (task-timeout 0 + 1 2)))
            (unless (= (task-status t) :cancelled) (throw :running))))
        (print (join (task (lambda () (sleep 1)))))
        (print (join (task (lambda () (sleep -1))) 1000))"#,
        "[:ok nil]\n[:error sleep duration cannot be negative]\n",
    );
}

#[test]
fn set_callbacks_yield_to_local_tasks() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("local.lisp");
    fs::write(
        &source,
        r#"
        (defun run (s t) (apply (get (set-items s) 0) (list t 300)))
        (defun via (s q) (let ((f (get (set-items s) 0))) (f q 2 300)))
        (print (run #{join} (task + 1 2)))
        (let ((q (chan 1))) (send q 1) (spawn recv q) (print (via (hash-set send-timeout) q)))"#,
    )
    .unwrap();
    source_command(&source, "jit", &dir)
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .stdout("[:ok 3]\n:sent\n");
}

#[test]
fn completed_parents_release_their_roots() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("chain.lisp");
    fs::write(
        &source,
        r#"
        (defun chain (n q)
          (if (> n 0)
              (progn (task chain (- n 1) q) nil)
              (send q (< (gc-root-count) 10))))
        (let ((q (chan))) (task chain 400 q) (print (recv-timeout q 3000)))"#,
    )
    .unwrap();
    source_command(&source, "interpreter", &dir)
        .timeout(Duration::from_secs(6))
        .assert()
        .success()
        .stdout("[:value true]\n");
}

#[test]
fn pmap_keeps_workers_busy_and_drains_on_failure() {
    all(r#"
    (let ((q (chan)))
      (print (pmap 2 (lambda (x)
        (cond ((= x 1) (recv q))
              ((= x 3) (send q :first) :third)
              (true :second))) [1 2 3])))
    (print (apply pmap (list 2 abs (list -2 1 -3))))
    (print [(pmap 2 abs nil) (pmap 2 abs []) (pmap 2 abs (list))])
    (print (try (pmap 0 abs []) (catch e :limit)))
    (print (try (pmap 257 abs []) (catch e :limit)))
    (print (try (pmap 2 abs 1) (catch e :collection)))
    (print (try (pmap 2 1 []) (catch e :function)))
    (let ((q (chan)) (blocked (chan)))
      (print (try (pmap 2 (lambda (x)
        (if (= x 1) (progn (send q true) (recv blocked))
                    (progn (recv q) (throw [:failed x])))) [1 2])
        (catch e (error-value e)))))
    (print (join (task-timeout 50 (lambda () (pmap 2 sleep [5000 5000]))) 2000))"#,
    "[:first :second :third]\n(2 1 3)\n[nil [] ()]\n:limit\n:limit\n:collection\n:function\n[:failed 2]\n[:cancelled nil]\n");
}

#[test]
fn pmap_reuses_slots_and_reserves_before_calling() {
    all(
        r#"
    (let ((xs (loop [i 0 acc []] (if (< i 300) (recur (+ i 1) (conj acc i)) acc)))
          (seen (chan)))
      (print (= xs (pmap 3 abs xs)))
      (print (join (task (lambda ()
        (pmap 256 (lambda (x) (send seen x)) xs)))))
      (print (chan-count seen))
      (print (pmap 1 (lambda (x) (send seen x) (chan-count seen)) [1 2 3])))"#,
        "true\n[:error task limit reached]\n0\n[1 2 3]\n",
    );
}

#[test]
fn pmap_yields_to_local_producer_when_passed_as_a_callback() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("local-map.lisp");
    fs::write(
        &source,
        r#"
      (defun consume (f g xs) (f 2 g xs))
      (let ((q (chan))) (spawn send q 42) (print (consume pmap (lambda (ch) (recv ch)) [q])))"#,
    )
    .unwrap();
    source_command(&source, "checked-jit", &dir)
        .timeout(Duration::from_secs(5))
        .assert()
        .success()
        .stdout("[42]\n")
        .stderr(
            "JIT consume: compiled (interpreter boundary: blocking script I/O with local tasks)\n",
        );
}

#[test]
fn multiple_joiners_share_completion_and_cancel_independently() {
    all(
        r#"
        (let* ((q (chan)) (ready (chan))
               (child (task recv q))
               (wait (lambda () (send ready true) (join child)))
               (a (task wait)) (b (task wait)) (c (task wait)))
          (recv ready) (recv ready) (recv ready)
          (cancel b)
          (print (join b 2000))
          (print (join child 2))
          (send q 42)
          (print [(await a) (await c) (join child 0)]))"#,
        "[:cancelled nil]\n[:timeout nil]\n[[:ok 42] [:ok 42] [:ok 42]]\n",
    );
}
