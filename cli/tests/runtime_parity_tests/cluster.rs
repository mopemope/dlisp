use super::*;

#[test]
fn node_and_client_share_registry_and_metrics() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../example-lisp");
    with_http_server(&examples.join("cluster_node.lisp"), &[], |mode, addr, _| {
        let dir = TempDir::new().unwrap();
        let url = format!("http://{addr}/rpc");
        // An older registration must not redirect the example client.
        let mut first = http_socket(addr);
        let registration = serde_json::json!({
            "jsonrpc": "2.0", "method": "service.register", "id": 10,
            "params": {"name":"echo","url":format!("http://{addr}/wrong"),"ttl-ms":60000}
        })
        .to_string();
        write!(first, "POST /rpc HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{registration}",registration.len()).unwrap();
        let mut registered = String::new();
        first.read_to_string(&mut registered).unwrap();
        assert!(registered.contains(r#""result":1"#), "{registered}");
        source_command(&examples.join("cluster_client.lisp"), mode, &dir)
            .current_dir(dir.path())
            .args([&url, &url])
            .timeout(Duration::from_secs(12))
            .assert()
            .success()
            .stdout("[42]\ntrue\n");
        for (path, expected) in [
            ("/metrics", r#""echo_total":{"type":"counter","value":1}"#),
            ("/live", r#"{"ok":true}"#),
            ("/ready", r#"{"ok":true}"#),
        ] {
            let mut socket = http_socket(addr);
            write!(
                socket,
                "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).unwrap();
            assert!(
                response.starts_with("HTTP/1.1 200") && response.contains(expected),
                "{mode} {response}"
            );
        }
    });
}

#[test]
fn cluster_contract() {
    let body = r#"
    (let* ((r (service-registry)) (m (metrics))
           (a (service-register! r "x" "http://a" 30000))
           (b (service-register! r "x" "http://a" 30000))
           (methods (hash-map "bad" (lambda (p) (throw "private")))))
      (print (service-remove! r a))
      (print (service-discover r "x"))
      (print (service-remove! r b))
      (service-register! r "x" "http://a" 1)
      (sleep 20)
      (print (service-discover r "x"))
      (print (get (health-response (lambda () (throw :failed))) :status))
      (print (get (rpc-response methods {:body nil}) :body))
      (print (rpc-result 1 {"jsonrpc" "2.0" "id" 1 "result" false}))
      (print (try (rpc-result 1 {"jsonrpc" "2.0" "id" 2 "result" nil}) (catch e (error-value e))))
      (print (get (get (rpc-dispatch methods {"jsonrpc" "2.0" "id" 1 "method" "bad"}) "error") "code"))
      (print (get (get (rpc-dispatch methods {"jsonrpc" "2.0" "id" 1 "method" "eval"}) "error") "code"))
      (let ((job (task counter-add! m "count" 1)))
        (counter-add! m "count" 2)
        (join job)
        (print (counter-add! m "count" 0)))
      (print (try (gauge-set! m "count" 1) (catch e (error-value e))))
      (print (gauge-set! m "depth" -1))
      (print (try (counter-add! m "count" 9223372036854775807) (catch e (error-value e))))
      (print (get (get (rpc-dispatch (discovery-methods r)
        {"jsonrpc" "2.0" "id" "x" "method" "service.discover" "params" {}}) "error") "code"))
      (print (try (rpc-result 1 {"jsonrpc" "2.0" "id" 1 "result" nil "error" nil})
               (catch e (error-value e))))
      (print (try (rpc-result 1 {"jsonrpc" "2.0" "id" 1 "error" {"code" -32601 "message" "missing"}})
               (catch e (get (error-value e) "code"))))
      (print (try (service-register! r "x" "http://a" 0) (catch e (error-value e))))
      (let ((handler (cluster-handler methods (lambda () true) (lambda () false) m)))
        (print (get (handler {:target "/live" :method "GET"}) :status))
        (print (get (handler {:target "/ready" :method "GET"}) :status)))
      (log-json "info" "demo" {"id" 42}))"#;
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("cluster_case.lisp");
        let script = if mode == "interpreter" {
            body.to_owned()
        } else {
            format!("(defun main () {body})")
        };
        fs::write(&path, format!("(require \"cluster\")\n{script}")).unwrap();
        let result = source_command(&path, mode, &dir)
            .current_dir(dir.path())
            .timeout(Duration::from_secs(12))
            .assert()
            .success()
            .stdout(concat!(
                "false\n[http://a]\ntrue\n[]\n503\n",
                r#"{"error":{"code":-32700,"message":"Parse error"},"id":null,"jsonrpc":"2.0"}"#,
                "\nfalse\n:invalid-rpc-response\n-32603\n-32601\n3\n:metric-type\n-1\n",
                ":counter-overflow\n-32602\n:invalid-rpc-response\n-32601\n:invalid-service\n200\n503\n"
            ));
        let log = String::from_utf8_lossy(&result.get_output().stderr);
        let event: serde_json::Value =
            serde_json::from_str(log.lines().find(|line| line.starts_with('{')).unwrap()).unwrap();
        assert_eq!(event["event"], "demo");
        assert_eq!(event["level"], "info");
        assert_eq!(event["fields"]["id"], 42);
        assert!(event["time_ms"].is_u64());
        if mode == "checked-jit" {
            for name in [
                "main",
                "rpc-call",
                "rpc-dispatch",
                "service-register!",
                "counter-add!",
                "cluster-handler",
            ] {
                assert!(
                    log.contains(&format!("JIT {name}: compiled")),
                    "{mode} {log}"
                );
            }
        }
    }
}
