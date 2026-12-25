use super::*;
use std::time::Instant;

fn exited(mode: &str, child: &mut std::process::Child) {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "{mode} {status}");
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "{mode} did not drain"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn http_configuration_rejects_invalid_values_before_starting_workers() {
    let program = r#"
        (require "http")
        (defun probe ()
          (let ((listener (tcp-listen "127.0.0.1:0")))
            (for-each
              (lambda (options)
                (try (http-serve-with listener (lambda (r) nil) options)
                     (catch e (print (error? e)))))
              [(hash-map :connections 0) (hash-map :workers 129)
               (hash-map :workers "2") (hash-map :io-timeout-ms -1)
               (hash-map :shutdown-timeout-ms 0) (hash-map :bogus 1)])
            (print (http-shutdown listener))))"#;
    for mode in ["interpreter", "jit", "aot", "aot-release"] {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("config.lisp");
        let entry = if mode == "interpreter" {
            "(probe)"
        } else {
            "(defun main () (probe))"
        };
        fs::write(&source, format!("{program}\n{entry}")).unwrap();
        source_command(&source, mode, &dir)
            .timeout(Duration::from_secs(6))
            .assert()
            .success()
            .stdout("true\n".repeat(7));
    }
}

#[test]
fn http_connection_budget_io_deadline_and_pipeline_shutdown() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("connections.lisp");
    fs::write(
        &source,
        r#"
        (require "http")
        (defun main ()
          (let ((listener (tcp-listen "127.0.0.1:0")))
            (print (tcp-local-addr listener))
            (http-serve-with listener
              (lambda (r)
                (when (= (get r :target) "/stop") (http-shutdown listener))
                (http-response 200 "ok"))
              (hash-map :connections 1 :workers 1 :io-timeout-ms 750))))"#,
    )
    .unwrap();
    with_http_server(&source, &[], |mode, addr, child| {
        let mut first = http_socket(addr);
        first
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut buf = [0; 2];
        let mut first = BufReader::new(first);
        loop {
            let mut line = String::new();
            assert!(first.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        first.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ok");
        let mut next = http_socket(addr);
        next.write_all(b"GET /stop HTTP/1.1\r\nHost: localhost\r\n\r\nGET / HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        next.set_read_timeout(Some(Duration::from_millis(130)))
            .unwrap();
        assert!(
            matches!(next.peek(&mut buf),Err(e) if matches!(e.kind(),std::io::ErrorKind::WouldBlock|std::io::ErrorKind::TimedOut)),
            "{mode}"
        );
        next.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut response = String::new();
        next.read_to_string(&mut response).unwrap();
        assert_eq!(
            response.matches("HTTP/1.1 200").count(),
            1,
            "{mode} {response}"
        );
        assert!(response.contains("Connection: close\r\n"));
        assert_eq!(first.read(&mut buf).unwrap(), 0);
        exited(mode, child);
    });
}

#[cfg(unix)]
#[test]
fn http_signal_drains_active_response_and_expires_stalled_body() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("drain.lisp");
    fs::write(
        &source,
        r#"
        (require "http")
        (defun produce (out)
          (http-stream-write out "start")
          (sleep 400)
          (http-stream-write out "finish"))
        (defun main ()
          (let ((listener (tcp-listen "127.0.0.1:0")))
            (http-shutdown listener "signals")
            (print (tcp-local-addr listener))
            (http-serve-with listener
              (lambda (r)
                (if (= (get r :target) "/stall")
                    (let ((body (get r :body-stream)))
                      (http-stream-response 200
                        (lambda (out)
                          (http-stream-write out "start")
                          (http-body-next body))))
                    (http-stream-response 200 produce)))
              (hash-map :stream-path "/stall" :io-timeout-ms 15000 :shutdown-timeout-ms 1400))))"#,
    )
    .unwrap();
    with_http_server(&source, &[], |mode, addr, child| {
        let mut idle = http_socket(addr);
        let started = |request: &[u8]| {
            let mut socket = http_socket(addr);
            socket.write_all(request).unwrap();
            let mut input = BufReader::new(socket);
            let mut line = String::new();
            while !line.ends_with("5\r\nstart\r\n") {
                assert_ne!(input.read_line(&mut line).unwrap(), 0, "{mode} {line}");
            }
            input
        };
        let mut stalled =
            started(b"POST /stall HTTP/1.1\r\nHost: localhost\r\nContent-Length: 100\r\n\r\n");
        let mut active = started(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let start = Instant::now();
        assert!(ProcessCommand::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap()
            .success());
        let mut result = String::new();
        active.read_to_string(&mut result).unwrap();
        assert_eq!(result, "6\r\nfinish\r\n0\r\n\r\n", "{mode}");
        assert_eq!(idle.read(&mut [0]).unwrap(), 0);
        assert!(std::net::TcpStream::connect(addr).is_err());
        result.clear();
        stalled.read_to_string(&mut result).unwrap();
        assert!(result.is_empty(), "{mode} {result}");
        assert!(start.elapsed() >= Duration::from_millis(1100));
        exited(mode, child);
    });
}

#[test]
fn http_dual_worker_budget_deadlines_and_graceful_shutdown() {
    use bytes::Buf;
    let dir = TempDir::new().unwrap();
    let (cert, key) = localhost_identity(&dir);
    let source = dir.path().join("dual.lisp");
    fs::write(
        &source,
        r#"
      (require "http")
      (defun main ()
        (let ((args (script-args)))
          (let ((listener (https-listen (nth args 0) (nth args 1) (nth args 2))))
            (print (tcp-local-addr listener))
            (http-serve-with listener
              (lambda (r)
                (cond
                  ((= (get r :target) "/hold")
                    (let ((body (get r :body-stream)))
                      (http-stream-response 200
                        (lambda (out)
                          (http-stream-write out "ready")
                          (http-stream-write out (http-body-next body))))))
                  ((= (get r :target) "/stop")
                    (progn (http-shutdown listener) (sleep 100) (http-response 200 "done")))
                  (true (http-response 200 "ok"))))
              (hash-map :connections 3 :workers 1 :stream-path "/hold"
                        :handshake-timeout-ms 700 :idle-timeout-ms 2200
                        :stream-timeout-ms 1100 :shutdown-timeout-ms 2000)))))"#,
    )
    .unwrap();
    with_http_server(&source, &[&cert, &key], |mode, addr, child| {
        let mut stalled = http_socket(addr);
        stalled
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        assert_eq!(stalled.read(&mut [0]).unwrap(), 0, "{mode}");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(14), async {
                let mut config = h2_client_config(&cert).with_no_client_auth();
                config.alpn_protocols = vec![b"h2".to_vec()];
                let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
                let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
                let tls = connector
                    .connect("localhost".try_into().unwrap(), stream)
                    .await
                    .unwrap();
                let (mut h2, driver) = h2::client::handshake(tls).await.unwrap();
                let driver = tokio::spawn(driver);
                let post = |path: &str| {
                    http::Request::post(format!("https://localhost{path}"))
                        .body(())
                        .unwrap()
                };
                let get = |path: &str| {
                    http::Request::get(format!("https://localhost{path}"))
                        .body(())
                        .unwrap()
                };
                // The total duration exceeds the stream deadline, but each
                // nonempty DATA frame arrives before the inactivity timeout.
                let (slow, mut upload) = h2.send_request(post("/"), false).unwrap();
                for i in 0..4 {
                    tokio::time::sleep(Duration::from_millis(360)).await;
                    upload
                        .send_data(bytes::Bytes::from_static(b"data"), i == 3)
                        .unwrap();
                }
                assert_eq!(h2_body(slow.await.unwrap()).await, b"ok");
                let (pending, _body) = h2.send_request(post("/"), false).unwrap();
                assert!(tokio::time::timeout(Duration::from_secs(3), pending)
                    .await
                    .unwrap()
                    .is_err());
                let endpoint = http3_endpoint(h2_client_config(&cert).with_no_client_auth());
                let conn = endpoint.connect(addr, "localhost").unwrap().await.unwrap();
                let (mut transport, mut h3) = h3::client::new(h3_quinn::Connection::new(conn))
                    .await
                    .unwrap();
                let h3_driver = tokio::spawn(async move { transport.wait_idle().await });
                let (ready, mut send) = h2.send_request(post("/hold"), false).unwrap();
                let mut response = ready.await.unwrap().into_body();
                assert_eq!(response.data().await.unwrap().unwrap().as_ref(), b"ready");
                let mut queued = h3.send_request(get("/")).await.unwrap();
                queued.finish().await.unwrap();
                let received = queued.recv_response();
                tokio::pin!(received);
                assert!(
                    tokio::time::timeout(Duration::from_millis(130), &mut received)
                        .await
                        .is_err(),
                    "{mode}"
                );
                send.send_data(bytes::Bytes::from_static(b"end"), true)
                    .unwrap();
                assert_eq!(response.data().await.unwrap().unwrap().as_ref(), b"end");
                assert_eq!(received.await.unwrap().status(), 200);
                let mut pending = h3.send_request(post("/")).await.unwrap();
                assert!(
                    tokio::time::timeout(Duration::from_secs(3), pending.recv_response())
                        .await
                        .unwrap()
                        .is_err()
                );
                // Expiry of an idle HTTP/2 connection must not close the listener.
                tokio::time::timeout(Duration::from_secs(4), driver)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                // Admit a POST before shutdown, but finish its body only after
                // the HTTP/3 handler requested GOAWAY on both transports.
                let tls = connector
                    .connect(
                        "localhost".try_into().unwrap(),
                        tokio::net::TcpStream::connect(addr).await.unwrap(),
                    )
                    .await
                    .unwrap();
                let (mut second, driver) = h2::client::handshake(tls).await.unwrap();
                let driver = tokio::spawn(driver);
                let (post_response, mut body_out) = second.send_request(post("/"), false).unwrap();
                body_out
                    .send_data(bytes::Bytes::from_static(b"first"), false)
                    .unwrap();
                let (barrier, _) = second.send_request(get("/"), true).unwrap();
                assert_eq!(h2_body(barrier.await.unwrap()).await, b"ok");
                let mut stop = h3.send_request(get("/stop")).await.unwrap();
                stop.finish().await.unwrap();
                assert_eq!(stop.recv_response().await.unwrap().status(), 200);
                let mut body = vec![];
                while let Some(mut chunk) = stop.recv_data().await.unwrap() {
                    body.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
                }
                assert_eq!(body, b"done");
                body_out
                    .send_data(bytes::Bytes::from_static(b"last"), true)
                    .unwrap();
                assert_eq!(h2_body(post_response.await.unwrap()).await, b"ok");
                // The server can close its receive side before the client
                // flushes the final TLS alert. Only tolerate EPIPE after the
                // complete response (including END_STREAM) was verified.
                if let Err(e) = driver.await.unwrap() {
                    assert_eq!(
                        e.get_io().map(std::io::Error::kind),
                        Some(std::io::ErrorKind::BrokenPipe),
                        "{mode} {e}"
                    );
                }
                use h3::ConnectionState;
                while !h3.is_closing() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert!(matches!(
                    h3.send_request(get("/")).await,
                    Err(h3::error::StreamError::RemoteClosing)
                ));
                h3_driver.abort();
            })
            .await
            .unwrap();
        });
        drop(rt);
        exited(mode, child);
    });
}
