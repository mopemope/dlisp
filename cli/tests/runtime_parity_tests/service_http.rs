use super::*;

const SERVICE: &str = r#"
    (require "http")
    (defun route (request)
      (let ((target (get request :target)))
        (cond
          ((= target "/json") (http-json-response 202 (http-read-json request)))
          ((= target "/invalid")
            (assoc (http-response 200 "bad") :headers {"cOnTeNt-LeNgTh" "7"}))
          ((= target "/injection")
            (assoc (http-stream-response 200 (lambda (out) (http-stream-write out "bad")))
                   :headers {"X-Test" (str "first" (utf8-decode [13 10]) "X-Injected: yes")}))
          ((= target "/float") (http-response 204.0 "bad"))
          ((= target "/empty") (http-response 204 "ignored"))
          ((= target "/chunks")
            (assoc (http-chunked-response 429 ["wait"]) :headers {"Retry-After" "2"}))
          ((= target "/stream")
            (assoc (http-stream-response 200 (lambda (out) (http-stream-write out "data")))
                   :headers {"content-type" "text/event-stream"}))
          (true (assoc (http-response 503 "busy")
                       :headers {"Retry-After" "30" "Content-Type" "text/custom"})))))
    (defun main ()
      (let ((args (script-args)))
        (let ((listener (if (= (count args) 1) (tcp-listen (car args))
                            (https-listen (car args) (nth args 1) (nth args 2)))))
          (print (tcp-local-addr listener))
          (http-serve listener route))))
"#;

#[test]
fn response_headers_and_json_over_http1() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("service.lisp");
    fs::write(&source, SERVICE).unwrap();
    with_http_server(&source, &[], |mode, addr, _| {
        let post = |target: &str, body: &[u8], length: usize| {
            let mut socket = http_socket(addr);
            write!(socket, "POST {target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n").unwrap();
            socket.write_all(body).unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).unwrap();
            assert_eq!(
                response.matches("HTTP/1.1").count(),
                1,
                "{mode}: {response}"
            );
            response
        };
        let busy = post("/", b"", 0);
        assert!(
            busy.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
            "{mode}: {busy}"
        );
        assert!(busy.contains("\r\nRetry-After: 30\r\n"));
        assert!(busy.contains("\r\nContent-Type: text/custom\r\n"));
        assert_eq!(
            busy.to_ascii_lowercase().matches("content-type:").count(),
            1
        );
        let json = r#"{"message":"猫"}"#;
        let reply = post("/json", json.as_bytes(), json.len());
        assert!(
            reply.starts_with("HTTP/1.1 202 Accepted\r\n"),
            "{mode}: {reply}"
        );
        assert!(reply.contains("\r\nContent-Type: application/json\r\n"));
        assert!(reply.contains(&format!("\r\nContent-Length: {}\r\n", json.len())));
        assert!(reply.ends_with(json));
        for bad in [b"{".as_slice(), b"\xff", b""] {
            assert!(post("/json", bad, bad.len()).starts_with("HTTP/1.1 400 Bad Request\r\n"));
        }
        assert!(post("/json", b"", 65537).starts_with("HTTP/1.1 413 "));
        for target in ["/invalid", "/injection", "/float"] {
            let reply = post(target, b"", 0);
            assert!(reply.starts_with("HTTP/1.1 500 "), "{mode}: {reply}");
            assert!(!reply.contains("X-Injected"));
        }
        assert_eq!(
            post("/empty", b"", 0),
            "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"
        );
        let chunks = post("/chunks", b"", 0);
        assert!(chunks.starts_with("HTTP/1.1 429 Too Many Requests\r\n"));
        assert!(chunks.contains("\r\nRetry-After: 2\r\n"));
        assert!(chunks.ends_with("\r\n4\r\nwait\r\n0\r\n\r\n"));
        let stream = post("/stream", b"", 0).to_ascii_lowercase();
        assert!(stream.contains("\r\ncontent-type: text/event-stream\r\n"));
        assert_eq!(stream.matches("content-type:").count(), 1);
        assert!(stream.ends_with("\r\n4\r\ndata\r\n0\r\n\r\n"));
    });
}

#[test]
fn response_headers_over_http2_and_http3() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("service.lisp");
    fs::write(&source, SERVICE).unwrap();
    let (cert, key) = localhost_identity(&dir);
    with_http_server(&source, &[&cert, &key], |mode, addr, _| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(12), async {
                    let mut config = h2_client_config(&cert).with_no_client_auth();
                    config.alpn_protocols = vec![b"h2".to_vec()];
                    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
                    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
                    let tls = connector
                        .connect("localhost".try_into().unwrap(), stream)
                        .await
                        .unwrap();
                    let (mut two, driver) = h2::client::handshake(tls).await.unwrap();
                    let h2_task = tokio::spawn(driver);
                    let endpoint = http3_endpoint(h2_client_config(&cert).with_no_client_auth());
                    let conn = endpoint.connect(addr, "localhost").unwrap().await.unwrap();
                    let (mut driver, mut three) = h3::client::new(h3_quinn::Connection::new(conn))
                        .await
                        .unwrap();
                    let h3_task = tokio::spawn(async move { driver.wait_idle().await });
                    let json = r#"{"message":"猫"}"#;
                    for (target, post, status, body) in [
                        ("/", "", 503, "busy"),
                        ("/stream", "", 200, "data"),
                        ("/empty", "", 204, ""),
                        ("/float", "", 500, "Internal Server Error"),
                        ("/invalid", "", 500, "Internal Server Error"),
                        ("/injection", "", 500, "Internal Server Error"),
                        ("/json", json, 202, json),
                        ("/json", "{", 400, "Bad Request"),
                    ] {
                        let request = || {
                            http::Request::builder()
                                .method(if post.is_empty() { "GET" } else { "POST" })
                                .uri(format!("https://localhost{target}"))
                                .body(())
                                .unwrap()
                        };
                        let (second, mut upload) =
                            two.send_request(request(), post.is_empty()).unwrap();
                        let mut stream = three.send_request(request()).await.unwrap();
                        if !post.is_empty() {
                            upload.send_data(post.into(), true).unwrap();
                            stream.send_data(post.into()).await.unwrap();
                        }
                        stream.finish().await.unwrap();
                        let second = second.await.unwrap();
                        let third = stream.recv_response().await.unwrap();
                        for (code, headers) in [
                            (second.status(), second.headers()),
                            (third.status(), third.headers()),
                        ] {
                            assert_eq!(code, status, "{mode}: {target}");
                            if target == "/" {
                                assert_eq!(headers["retry-after"], "30");
                                assert_eq!(headers["content-type"], "text/custom");
                            } else if target == "/stream" {
                                assert_eq!(headers["content-type"], "text/event-stream");
                            } else if status == 202 {
                                assert_eq!(headers["content-type"], "application/json");
                            } else if status == 204 {
                                assert!(!headers.contains_key("content-type"));
                            }
                            assert!(!headers.contains_key("content-length"));
                        }
                        assert_eq!(h2_body(second).await, body.as_bytes());
                        let mut data = Vec::new();
                        while let Some(mut part) = stream.recv_data().await.unwrap() {
                            use bytes::Buf;
                            data.extend_from_slice(&part.copy_to_bytes(part.remaining()));
                        }
                        assert_eq!(data, body.as_bytes());
                    }
                    h2_task.abort();
                    h3_task.abort();
                })
                .await
                .unwrap();
            });
    });
}

#[test]
fn validated_response_headers() {
    run_case_in_modes(
        r#"
        (print (= (http-format-headers {"Retry-After" "10"}) (str "Retry-After: 10" (utf8-decode [13 10]))))
        (print (= (http-format-headers {} "application/json") (str "Content-Type: application/json" (utf8-decode [13 10]))))
        (print (= (http-format-headers {"content-type" "x"} "y") (str "content-type: x" (utf8-decode [13 10]))))
        (for-each (lambda (headers)
            (try (http-format-headers headers) (catch err (print (error? err)))))
          [nil {:x "a"} {"x" 1} {"x" "a" "X" "b"} {"x" (utf8-decode [97 10 98])} {"bad name" "x"}
           {"Content-Length" "3"} {"Connection" "close"} {"Transfer-Encoding" "chunked"}])
        "#,
        &"true\n".repeat(12),
        0,
        &["interpreter", "checked-jit", "aot", "aot-release"],
    );
}

#[test]
fn nested_http_handler_observes_job_cancellation() {
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("nested.lisp");
        let body = r#"
          (let* ((listener (tcp-listen "127.0.0.1:0"))
                 (url (str "http://" (tcp-local-addr listener) "/"))
                 (handler (lambda (r)
                     (http-response 200 (get (get r :headers) "content-type" "empty")))))
            (let ((server (task http-serve-one listener handler)))
              (print (get (http-post url "" {:timeout-ms 3000 :headers {"Connection" "close"}}) :status))
              (await server))
            (let ((server (task http-serve-one listener handler)))
              (print (get (http-post url [] {:timeout-ms 3000 :headers {"Connection" "close"}}) :status))
              (await server))
            (let ((server (task http-serve-one listener handler)))
              (print (utf8-decode (get (http-post-json url {} {:timeout-ms 3000 :headers {"Content-Type" "text/plain" "Connection" "close"}}) :body)))
              (await server))
            (tcp-close listener))
          (let* ((listener (tcp-listen "127.0.0.1:0"))
                 (ready (chan)) (blocked (chan))
                 (handler (lambda (req) (send ready true) (recv blocked)))
                 (server (task http-serve-one listener handler))
                 (client (tcp-connect (tcp-local-addr listener) 2000)))
             (tcp-write-line client "GET / HTTP/1.1")
             (tcp-write-line client "Host: localhost")
             (tcp-write-line client "")
             (print (recv-timeout ready 3000))
             (cancel server)
             (print (join server 1500))
             (tcp-close client)
             (tcp-close listener))"#;
        let program = if mode == "interpreter" {
            body.to_string()
        } else {
            format!("(defun main () {body})")
        };
        fs::write(&source, format!("(require \"http\")\n{program}")).unwrap();
        source_command(&source, mode, &dir)
            .timeout(Duration::from_secs(8))
            .assert()
            .success()
            .stdout("200\n200\napplication/json\n[:value true]\n[:cancelled nil]\n");
    }
}

#[test]
fn cancellation_drains_the_pool_and_request_children() {
    let body = r#"
      (let* ((l (tcp-listen "127.0.0.1:0"))
             (x (tcp-connect (tcp-local-addr l) 2000))
             (c (tcp-accept l))
             (token (http-cancel c "begin"))
             (a (atom nil)) (r (chan)))
        (print (try
            (with-task (j (lambda () (send r true) (sleep 5000)))
              (reset! a j) (recv r)
              (http-cancel token "timeout" 1)
              (throw :quit))
            (catch e (error-value e))))
        (print (task-status (deref a)))
        (http-cancel c "end")
        (tcp-close c) (tcp-close x) (tcp-close l))
      (let* ((listener (tcp-listen "127.0.0.1:0"))
             (ready (chan)) (blocked (chan))
             (handler (lambda (req) (send ready true) (recv blocked)))
             (service (http-configure listener "start" {:connections 1}))
             (server (task http-run listener handler [service (chan) (chan) (chan)]))
             (client (tcp-connect (tcp-local-addr listener) 2000)))
         (tcp-write-line client "GET / HTTP/1.1")
         (tcp-write-line client "Host: localhost")
         (tcp-write-line client "")
         (print (recv-timeout ready 3000))
         (cancel server)
         (print (join server 2500))
         (print (try (http-pool service "ready-client") (catch e :released)))
         (print (try (tcp-local-addr listener) (catch e :closed)))
         (tcp-close client))"#;
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("cancel.lisp");
        let program = if mode == "interpreter" {
            body.to_string()
        } else {
            format!("(defun main () {body})")
        };
        fs::write(
            &source,
            format!("(require \"core\")\n(require \"http\")\n{program}"),
        )
        .unwrap();
        source_command(&source, mode, &dir)
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout(":quit\n:cancelled\n[:value true]\n[:cancelled nil]\n:released\n:closed\n");
    }
}
