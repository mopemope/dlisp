use super::*;

const MODES: &[&str] = &["interpreter", "checked-jit", "aot", "aot-release"];

fn service_case(body: &str, expected: &str) {
    for &mode in MODES {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("service.lisp");
        let program = if mode == "interpreter" {
            body.to_string()
        } else {
            format!("(defun main () {body})")
        };
        fs::write(
            &path,
            format!("(require \"db\") (require \"supervisor\")\n{program}"),
        )
        .unwrap();
        let result = source_command(&path, mode, &dir)
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path())
            .timeout(Duration::from_secs(12))
            .assert()
            .success()
            .stdout(expected.to_owned());
        let log = String::from_utf8_lossy(&result.get_output().stderr);
        if mode == "checked-jit" {
            for name in [
                "main",
                "supervisor-loop",
                "supervisor-start",
                "retry",
                "queue-claim!",
                "call-with-db",
            ] {
                assert!(
                    log.contains(&format!("JIT {name}: compiled\n")),
                    "{mode} {log}"
                );
            }
        } else {
            assert_eq!(log, "", "{mode}");
        }
    }
}

#[test]
fn sql_bindings_transactions_and_lifetimes() {
    service_case(r#"
    (let ((saved (atom nil)))
      (print (try (with-db (db "notes.db")
        (reset! saved db)
        (print (db-execute db "CREATE TABLE notes (id INTEGER PRIMARY KEY, name TEXT UNIQUE, data BLOB, missing, cost, done)" []))
        (let ((s "猫'; DELETE FROM notes; --"))
          (print (db-execute db "INSERT INTO notes VALUES (?, ?, ?, ?, ?, ?)" [1 s [0 255] nil 1.25 true]))
          (let ((row (db-query-one db "SELECT * FROM notes WHERE name = ?" [s])))
            (print [(= (get row "name") s) (get row "data") (get row "missing") (get row "cost") (get row "done")])))
        (print (try (db-transaction db [["DELETE FROM notes" []] ["INSERT INTO notes(id) VALUES (2),(2)" []]]) (catch e (error-value e))))
        (print (try (db-transaction db [["DELETE FROM notes" []] ["COMMIT" []]]) (catch e :denied)))
        (print (try (db-query db "DELETE FROM notes RETURNING id" []) (catch e :readonly)))
        (print (try (db-execute db "DELETE FROM notes RETURNING id" []) (catch e :rows)))
        (print (try (db-execute db "DELETE FROM notes; SELECT 1" []) (catch e :multiple)))
        (print (try (db-query db "SELECT ? as a" []) (catch e :args)))
        (print (try (db-query db "SELECT 1 as a,2 as a" []) (catch e :duplicate)))
        (print (try (db-query db "SELECT char(0) as a" []) (catch e :nul)))
        (print (try (db-query db "SELECT ? as a" [[999]]) (catch e :invalid)))
        (print (try (db-query db "SELECT 1 AS n UNION ALL SELECT 2" []) (catch e :error)))
        (throw :leave)) (catch e (error-value e))))
      (print (try (db-close (deref saved)) (catch e :closed))))
    (with-db (db "notes.db")
      (print (get (db-query-one db "SELECT id FROM notes" []) "id"))
      (print (db-query-one db "SELECT id FROM notes WHERE id=0" []))
      (let ((rows (db-transaction db [["UPDATE notes SET done = ?" [false]] ["SELECT done FROM notes" []]])))
        (print [(nth rows 0) (get (nth (nth rows 1) 0) "done")])))"#,
        "0\n1\n[true [0 255] nil 1.25 1]\ndb: constraint violation\n:denied\n:readonly\n:rows\n:multiple\n:args\n:duplicate\n:nul\n:invalid\n[{n 1} {n 2}]\n:leave\n:closed\n1\nnil\n[1 0]\n");
}

#[test]
fn cancellation_rolls_back_a_running_batch() {
    run_case_in_modes(
        r#"
        (let ((db (db-open ":memory:")))
          (db-execute db "CREATE TABLE t (id)" [])
          (print (join (task-timeout 50 db-transaction db
            [["INSERT INTO t VALUES (1)" []]
             ["WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<100000000) SELECT max(n) FROM seq" []]]) 5000))
          (print (apply db-query [db "SELECT id FROM t" []]))
          (print (db-close db)))"#,
        "[:cancelled nil]\n[]\ntrue\n",
        0,
        MODES,
    );
}

#[test]
fn leases_exclude_other_consumers_and_reject_stale_completions() {
    service_case(
        r#"
        (with-db (db "queue.db")
          (queue-init! db)
          (print [(enqueue! db "id1" {"n" 123}) (enqueue! db "id1" false)])
          (with-db (other "queue.db")
            (let* ((a (task queue-claim! db 3000)) (b (task queue-claim! other 3000))
                   (x (await a)) (y (await b)) (j (if x x y)))
              (print [(not (= (nil? x) (nil? y))) (get j :attempt) (get (get j :payload) "n")])
              (print [(queue-nack! db j 5000) (queue-ack! db j) (queue-claim! db 5000)])
              (db-execute db "UPDATE dlisp_jobs SET available=0" [])
              (let ((next (queue-claim! other 5000)))
                (print [(queue-ack! db j) (get next :attempt) (queue-ack! db next)]))))
          (print [(queue-claim! db 1000) (enqueue! db "id1" {})]))"#,
        "[true false]\n[true 1 123]\n[true false nil]\n[false 2 true]\n[nil false]\n",
    );
}

#[test]
fn supervisor_limits_restarts_and_cleans_up_children() {
    service_case(r#"
      (let* ((counter (atom 0)) (events (chan 3))
             (job (supervise {:name :worker :events events :delay-ms 0}
                    (lambda (value)
                      (reset! counter (+ (deref counter) 1))
                      (if (= (deref counter) 1) (throw :temporary) value)) 42)))
        (print [(join job 3000) (deref counter)])
        (dotimes (n 3) (print (get (try-recv events) :event))))
      (let ((err (try (await (supervise {:max-restarts 2 :delay-ms 1}
                               (lambda () (throw :failed)))) (catch e (error-value e)))))
        (print [(get err :code) (get err :attempt) (get err :last)]))
      (print (join (supervise {:restart :temporary} (lambda () (throw :fatal)))))
      (print (join (supervise {:restart :temporary :timeout-ms 10} sleep 5000)))
      (let ((e (try (await (supervise {:restart :permanent :max-restarts 0} + 1 2))
                    (catch e (error-value e)))))
        (print (get e :last)))
      (let* ((ready (chan)) (blocked (chan))
             (group (supervisor-start {:a [{} + 4 5] :b [{} (lambda () (send ready true) (recv blocked))]})))
        (print (recv-timeout ready 3000))
        (print (await (get group :a)))
        (print (get (supervisor-status group) :b))
        (print (get (supervisor-stop group) :b)))
      (print (try (supervise {:max-restarts -1} + 1 2) (catch e :bad)))
      (print (try (supervise {:typo 1} + 1 2) (catch e :bad)))"#,
        "[[:ok 42] 2]\n:started\n:exited\n:restarting\n[:restart-limit 3 [:error :failed]]\n[:error :fatal]\n[:error :child-cancelled]\n[:ok 3]\n[:value true]\n9\n:running\n[:cancelled nil]\n:bad\n:bad\n");
}

#[test]
fn retry_requires_an_explicit_error_predicate() {
    service_case(
        r#"
        (let* ((n (atom 0))
               (opts {:retry? (lambda (err) (= err :transient)) :delay-ms 0}))
          (print (retry opts (lambda (x) (reset! n (+ 1 (deref n)))
                                (if (< (deref n) 3) (throw :transient) x)) false))
          (print (deref n))
          (print (try (retry opts (lambda () (reset! n (+ 1 (deref n))) (throw :fatal)))
                      (catch e (error-value e))))
          (print (deref n)))
        (print (try (retry {} + 1 2) (catch e :bad)))"#,
        "false\n3\n:fatal\n4\n:bad\n",
    );
}

#[test]
fn jobs_survive_process_exit_and_expired_leases_are_reclaimed() {
    let dir = TempDir::new().unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example-lisp/durable_worker.lisp");
    let run = |args: &[&str], expected: &str| {
        source_command(&script, "jit", &dir)
            .current_dir(dir.path())
            .env("XDG_STATE_HOME", dir.path())
            .args(args)
            .timeout(Duration::from_secs(8))
            .assert()
            .success()
            .stdout(expected.to_owned());
    };
    run(&["q.db", "one", "猫"], "true\n");
    let abandoned = dir.path().join("abandon.lisp");
    fs::write(
        &abandoned,
        r#"(require "db")
      (with-db (db "q.db")
         (let ((job (queue-claim! db 30)))
           (print (get job :attempt))
           (sleep 50)
           (print (queue-ack! db job))))"#,
    )
    .unwrap();
    source_command(&abandoned, "interpreter", &dir)
        .current_dir(dir.path())
        .env("XDG_STATE_HOME", dir.path())
        .timeout(Duration::from_secs(8))
        .assert()
        .success()
        .stdout("1\nfalse\n");
    run(&["q.db"], "[one 猫 2]\n");
    run(&["q.db", "one", "again"], "false\n");
    run(&["q.db"], ":idle\n");
}

#[test]
fn queue_rejects_oversize_jobs_before_they_can_block_delivery() {
    service_case(
        r#"
      (with-db (db ":memory:")
        (queue-init! db)
        (let ((p (get (db-query-one db "SELECT printf('%.*c',?,'a') AS s" [1048552]) "s")))
          (print (try (enqueue! db "a" p) (catch e (error-value e)))))
        (enqueue! db "b" 42)
        (print (get (queue-claim! db 1000) :id))
        (print (try (db-query db "SELECT 1 AS x,2 AS x WHERE 0" []) (catch e :duplicate))))"#,
        "queue: payload too large\nb\n:duplicate\n",
    );
}

#[test]
fn failed_start_cannot_publish_a_started_event() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("capacity.lisp");
    fs::write(
        &source,
        r#"(require "supervisor")
      (let ((barrier (chan)) (events (chan 10)))
        (dotimes (i 255) (task recv barrier))
        (let ((s (supervise {:events events} + 1 2)))
          (print (join s 3000))
          (print (chan-count events)))
        (close barrier))"#,
    )
    .unwrap();
    source_command(&source, "interpreter", &dir)
        .current_dir(dir.path())
        .env("XDG_STATE_HOME", dir.path())
        .timeout(Duration::from_secs(10))
        .assert()
        .success()
        .stdout("[:error task limit reached]\n0\n");
}

#[test]
fn invalid_groups_start_no_children() {
    service_case(
        r#"
      (let ((q (chan)))
        (dotimes (i 30)
          (try (supervisor-start {:x [{} (lambda () (send q :ran))]
                                  :y [{} (lambda () (send q :ran))]
                                  :z [{} 0]}) (catch e nil)))
        (print (chan-count q)))"#,
        "0\n",
    );
}

#[test]
fn drop_table_with_cascading_foreign_keys_is_ddl() {
    run_case_in_modes(
        r#"(let ((db (db-open ":memory:")))
          (print (db-transaction db [
             ["CREATE TABLE p(id INTEGER PRIMARY KEY)" []]
             ["CREATE TABLE c(id INTEGER REFERENCES p(id) ON DELETE CASCADE)" []]
             ["INSERT INTO p VALUES (1)" []]
             ["INSERT INTO c VALUES (1),(1)" []]
             ["CREATE INDEX IF NOT EXISTS c_id ON c(id)" []]
             ["CREATE INDEX IF NOT EXISTS c_id ON c(id)" []]
             ["DROP TABLE p" []]
             ["DROP TABLE IF EXISTS p" []]]))
          (print (db-query db "SELECT id FROM c" []))
          (db-close db))"#,
        "[0 0 1 2 0 0 0 0]\n[]\n",
        0,
        MODES,
    );
}
