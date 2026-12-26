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
              [(hash-map :connections 0) (hash-map :workers 225)
               (hash-map :workers "2") (hash-map :io-timeout-ms -1)
               (hash-map :shutdown-timeout-ms 0) (hash-map :bogus 1)
               (hash-map :request-timeout-ms -1) (hash-map :request-timeout-ms 86400001)
               (hash-map :native-workers 0) (hash-map :native-workers "2")
               (hash-map :native-workers 257) (hash-map :request-timeout-ms "10")])
            (print (= (http-native-worker-limit) 32))
            (for-each (lambda (n)
              (try (http-set-native-worker-limit n) (catch e (print (error? e)))))
              [0 257 "2"])
            (print (= (http-native-worker-limit) 32))
            (http-configure listener "start" (hash-map :native-workers 32))
            (print (http-reconfigure listener (hash-map :native-workers 1)))
            (try (http-reconfigure listener (hash-map :native-workers 33))
                 (catch e (print (error? e))))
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
            .env("DLISP_NATIVE_WORKERS", "32")
            .timeout(Duration::from_secs(6))
            .assert()
            .success()
            .stdout("true\n".repeat(20));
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
        assert!(
            start.elapsed() >= Duration::from_millis(1100),
            "{mode} drained in {:?}, child status {:?}",
            start.elapsed(),
            child.try_wait()
        );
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
                          (http-body-next body)
                          (http-reconfigure listener (hash-map :workers 2))
                          (http-stream-write out (http-body-next body))
                          (sleep 25)))))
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
                // Grow while the first worker remains occupied. The queued
                // HTTP/3 request must finish before the HTTP/2 upload ends.
                send.send_data(bytes::Bytes::from_static(b"grow"), false)
                    .unwrap();
                assert_eq!(received.await.unwrap().status(), 200);
                send.send_data(bytes::Bytes::from_static(b"end"), true)
                    .unwrap();
                assert_eq!(response.data().await.unwrap().unwrap().as_ref(), b"end");
                // Flushing the last bytes before the producer returns can
                // put END_STREAM on a separate empty DATA frame.
                while let Some(frame) = response.data().await {
                    assert!(
                        frame.unwrap().is_empty(),
                        "{mode} unexpected response bytes"
                    );
                }
                let idle = Instant::now();
                let mut pending = h3.send_request(post("/")).await.unwrap();
                assert!(
                    tokio::time::timeout(Duration::from_secs(3), pending.recv_response())
                        .await
                        .unwrap()
                        .is_err()
                );
                // Expiry of an idle HTTP/2 connection must not close the listener.
                let closed = tokio::time::timeout(Duration::from_secs(4), driver)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(idle.elapsed() >= Duration::from_millis(1800), "{mode}");
                // The final TLS alert may race the peer after idle GOAWAY.
                if let Err(e) = closed {
                    assert_eq!(
                        e.get_io().map(std::io::Error::kind),
                        Some(std::io::ErrorKind::BrokenPipe),
                        "{mode} {e}"
                    );
                }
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

#[test]
fn http_live_resize_and_cooperative_cancellation() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("resize.lisp");
    fs::write(&source,r#"
      (require "http")
      (defun main ()
        (let ((listener (tcp-listen "127.0.0.1:0")) (done (chan)))
          (print (tcp-local-addr listener))
          (http-serve-with listener
            (lambda (r)
              (cond
                ((= (get r :target) "/shrink")
                  (progn
                    (http-reconfigure listener (hash-map :connections 1 :shutdown-timeout-ms 300))
                    (try (http-reconfigure listener (hash-map :connections 2 :workers 225))
                         (catch e nil))))
                ((= (get r :target) "/grow")
                  (http-reconfigure listener (hash-map :connections 2 :stream-path "/upload")))
                ((= (get r :target) "/stop")
                  (progn
                    (http-shutdown listener)
                    (try (http-cancellable-sleep r 30000)
                         (catch e (send done (and (http-cancelled? r)
                                                  (= (error-value e) "HTTP handler cancelled"))))))))
              (http-response 200 (if (get r :body-stream) "up" "ok")))
            (hash-map :connections 224 :workers 224))
          (unless (recv done) (throw "missing cancellation"))))"#).unwrap();
    with_http_server(&source, &[], |mode, addr, child| {
        let mut first = BufReader::new(http_socket(addr));
        let request = |s: &mut BufReader<std::net::TcpStream>, path: &str| {
            write!(
                s.get_mut(),
                "GET /{path} HTTP/1.1\r\nHost: localhost\r\n\r\n"
            )
            .unwrap();
            let mut line = String::new();
            while !line.ends_with("\r\n\r\n") {
                assert_ne!(s.read_line(&mut line).unwrap(), 0, "{mode} {line}");
            }
            let mut buf = [0; 2];
            s.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"ok", "{mode}");
        };
        request(&mut first, "shrink");
        let mut queued = http_socket(addr);
        queued.write_all(b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx").unwrap();
        queued
            .set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        assert!(
            matches!(queued.peek(&mut [0]),Err(e) if matches!(e.kind(),std::io::ErrorKind::WouldBlock|std::io::ErrorKind::TimedOut)),
            "{mode}"
        );
        request(&mut first, "grow");
        queued
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reply = String::new();
        queued.read_to_string(&mut reply).unwrap();
        assert!(reply.ends_with("up"), "{mode} {reply}");
        let start = Instant::now();
        first
            .get_mut()
            .write_all(b"GET /stop HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        exited(mode, child);
        assert!(start.elapsed() >= Duration::from_millis(250), "{mode}");
    });
}

#[test]
fn http_dual_handlers_cancel_after_grace() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = localhost_identity(&dir);
    let source = dir.path().join("cancel.lisp");
    fs::write(
        &source,
        r#"
      (require "http")
      (defun main ()
        (let ((args (script-args)) (started (chan)) (done (chan)))
          (let ((listener (https-listen (nth args 0) (nth args 1) (nth args 2))))
            (print (tcp-local-addr listener))
            (http-serve-with listener
              (lambda (r)
                (if (= (get r :target) "/h2")
                    (send started true)
                    (progn (recv started) (http-shutdown listener)))
                (try (if (= (get r :target) "/h2") (sleep 30000) (recv (chan)))
                     (catch e (send done (and (http-cancelled? r)
                          (= (error-value e) "HTTP handler cancelled"))))))
              (hash-map :workers 2 :shutdown-timeout-ms 300))
            (unless (and (recv done) (recv done)) (throw "expected two cancellations")))))"#,
    )
    .unwrap();
    with_http_server(&source, &[&cert, &key], |mode, addr, child| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                let mut config = h2_client_config(&cert).with_no_client_auth();
                config.alpn_protocols = vec![b"h2".to_vec()];
                let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
                let tls = connector
                    .connect(
                        "localhost".try_into().unwrap(),
                        tokio::net::TcpStream::connect(addr).await.unwrap(),
                    )
                    .await
                    .unwrap();
                let (mut h2, driver) = h2::client::handshake(tls).await.unwrap();
                tokio::spawn(driver);
                let (_response, _body) = h2
                    .send_request(
                        http::Request::get("https://localhost/h2").body(()).unwrap(),
                        true,
                    )
                    .unwrap();
                let endpoint = http3_endpoint(h2_client_config(&cert).with_no_client_auth());
                let conn = endpoint.connect(addr, "localhost").unwrap().await.unwrap();
                let (mut transport, mut h3) = h3::client::new(h3_quinn::Connection::new(conn))
                    .await
                    .unwrap();
                tokio::spawn(async move { transport.wait_idle().await });
                let mut stop = h3
                    .send_request(http::Request::get("https://localhost/h3").body(()).unwrap())
                    .await
                    .unwrap();
                stop.finish().await.unwrap();
                while child.try_wait().unwrap().is_none() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect(mode);
        });
        exited(mode, child);
    });
}

#[test]
fn http_request_deadlines_and_tcp_disconnect_interrupt_waits() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("deadline.lisp");
    fs::write(
        &source,
        r#"
      (require "http")
      (defun descendant (r ready result)
        (send ready true)
        (try (progn (sleep 3000) (send result false))
             (catch e (send result (and (http-cancelled? r)
                         (= (error-value e) "HTTP handler cancelled"))))))
      (defun start-child (r ready result)
        (spawn descendant r ready result))
      (defun main ()
        (let ((listener (tcp-listen "127.0.0.1:0"))
              (child (chan)) (started (chan)) (waiting (chan)) (observed (chan)) (empty (chan)))
          (print (tcp-local-addr listener))
          (http-serve-with listener
            (lambda (r)
              (let ((path (get r :target)))
                (cond
                  ((= path "/deadline") (recv empty))
                  ((= path "/override")
                    (progn (http-request-timeout r 70) (sleep 30000)))
                  ((= path "/update")
                    (http-reconfigure listener (hash-map :request-timeout-ms 0)))
                  ((= path "/disconnect")
                    (progn
                      (send waiting true)
                      (try (recv empty)
                           (catch e (send observed (and (http-cancelled? r)
                              (= (error-value e) "HTTP handler cancelled")))))))
                  ((= path "/finish")
                    (progn (spawn start-child r started child) (recv started)))
                  ((= path "/child") (unless (recv child) (throw "child did not cancel")))
                  ((= path "/ready") (recv waiting))
                  ((= path "/stop")
                    (progn
                      (unless (recv observed) (throw "not cancelled"))
                      (http-shutdown listener))))
                (if (= path "/producer")
                    (http-stream-response 200
                      (lambda (out)
                        (http-stream-write out "start")
                        (spawn start-child r started child)
                        (recv started)
                        (http-request-timeout r 200)
                        (sleep 30000)))
                    (http-response 200 "ok"))))
            (hash-map :connections 2 :request-timeout-ms 150))))"#,
    )
    .unwrap();
    with_http_server(&source, &[], |mode, addr, child| {
        let mut s = http_socket(addr);
        s.write_all(
            concat!(
                "GET /deadline HTTP/1.1\r\nHost: localhost\r\n\r\n",
                "GET /update HTTP/1.1\r\nHost: localhost\r\n\r\n",
                "GET /override HTTP/1.1\r\nHost: localhost\r\n\r\n",
                "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let mut response = String::new();
        s.read_to_string(&mut response).unwrap();
        assert_eq!(
            response
                .split("HTTP/1.1 ")
                .skip(1)
                .map(|r| &r[..3])
                .collect::<Vec<_>>(),
            ["504", "200", "504", "200"],
            "{mode} {response}"
        );
        let get = |path: &str| {
            let mut client = http_socket(addr);
            write!(
                client,
                "GET /{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            client
        };
        response.clear();
        get("producer").read_to_string(&mut response).unwrap();
        assert!(response.ends_with("5\r\nstart\r\n"), "{mode} {response}");
        response.clear();
        get("child").read_to_string(&mut response).unwrap();
        assert!(response.ends_with("ok"), "{mode} {response}");
        // A normal response also ends the inherited request, even while
        // the client keeps the TCP connection open.
        let mut persistent = http_socket(addr);
        persistent.write_all(b"GET /finish HTTP/1.1\r\nHost: localhost\r\n\r\nGET /child HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
        response.clear();
        persistent.read_to_string(&mut response).unwrap();
        assert_eq!(
            response.matches("HTTP/1.1 200 ").count(),
            2,
            "{mode} {response}"
        );
        let blocked = get("disconnect");
        for path in ["ready", "stop"] {
            if path == "stop" {
                blocked.shutdown(std::net::Shutdown::Both).unwrap();
            }
            response.clear();
            get(path).read_to_string(&mut response).unwrap();
            assert!(response.ends_with("ok"), "{mode} {path} {response}");
        }
        exited(mode, child);
    });
}

#[test]
fn http_stream_reset_disconnect_and_deadlines() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = localhost_identity(&dir);
    let source = dir.path().join("cancel.lisp");
    fs::write(
        &source,
        r#"
      (require "http")
      (defun main ()
        (let ((args (script-args)) (started (chan)) (done (chan)))
          (let ((listener (https-listen (nth args 0) (nth args 1) (nth args 2))))
            (print (tcp-local-addr listener))
            (http-serve-with listener
              (lambda (r)
                (let ((path (get r :target)))
                  (cond
                    ((= path "/upload")
                      (progn (http-request-timeout r 100) (http-body-next (get r :body-stream))))
                    ((= path "/spin")
                      (progn
                        (send started true)
                        (try (loop [n 0] (recur (+ n 1)))
                             (catch e (send done (http-cancelled? r))))))
                    ((= path "/block")
                      (progn
                        (send started true)
                        (try (sleep 30000)
                             (catch e (send done (http-cancelled? r))))))
                    ((= path "/ready") (recv started))
                    ((= path "/observed") (unless (recv done) (throw "missing cancellation")))
                    ((= path "/deadline") (progn (http-request-timeout r 60) (recv (chan))))
                    ((= path "/stop") (http-shutdown listener)))
                  (http-response 200 "ok")))
              (hash-map :workers 2 :stream-path "/upload")))))"#,
    )
    .unwrap();
    with_http_server(&source, &[&cert, &key], |mode, addr, child| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                let mut config = h2_client_config(&cert).with_no_client_auth();
                config.alpn_protocols = vec![b"h2".to_vec()];
                let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
                let tls = connector
                    .connect(
                        "localhost".try_into().unwrap(),
                        tokio::net::TcpStream::connect(addr).await.unwrap(),
                    )
                    .await
                    .unwrap();
                let (mut h2, driver) = h2::client::handshake(tls).await.unwrap();
                tokio::spawn(driver);
                let get = |path: &str| {
                    http::Request::get(format!("https://localhost/{path}"))
                        .body(())
                        .unwrap()
                };
                let (deadline, _) = h2.send_request(get("deadline"), true).unwrap();
                assert_eq!(deadline.await.unwrap().status(), 504);
                let post = || {
                    http::Request::post("https://localhost/upload")
                        .body(())
                        .unwrap()
                };
                let (upload, _pending) = h2.send_request(post(), false).unwrap();
                assert_eq!(upload.await.unwrap().status(), 504);
                let (_blocked, mut reset) = h2.send_request(get("block"), true).unwrap();
                let (ready, _) = h2.send_request(get("ready"), true).unwrap();
                assert_eq!(ready.await.unwrap().status(), 200);
                reset.send_reset(h2::Reason::CANCEL);
                let (observed, _) = h2.send_request(get("observed"), true).unwrap();
                assert_eq!(observed.await.unwrap().status(), 200);
                let endpoint = http3_endpoint(h2_client_config(&cert).with_no_client_auth());
                let conn = endpoint.connect(addr, "localhost").unwrap().await.unwrap();
                let (mut transport, mut h3) =
                    h3::client::new(h3_quinn::Connection::new(conn.clone()))
                        .await
                        .unwrap();
                tokio::spawn(async move { transport.wait_idle().await });
                let mut deadline = h3.send_request(get("deadline")).await.unwrap();
                deadline.finish().await.unwrap();
                assert_eq!(deadline.recv_response().await.unwrap().status(), 504);
                let mut upload = h3.send_request(post()).await.unwrap();
                assert_eq!(upload.recv_response().await.unwrap().status(), 504);
                // No FIN from the server or connection close is needed to
                // cancel a handler which has never written a response.
                let mut spin = h3.send_request(get("spin")).await.unwrap();
                spin.finish().await.unwrap();
                let (ready, _) = h2.send_request(get("ready"), true).unwrap();
                assert_eq!(ready.await.unwrap().status(), 200);
                spin.stop_sending(h3::error::Code::H3_REQUEST_CANCELLED);
                let mut observed = h3.send_request(get("observed")).await.unwrap();
                observed.finish().await.unwrap();
                assert_eq!(
                    tokio::time::timeout(Duration::from_secs(2), observed.recv_response())
                        .await
                        .expect(mode)
                        .unwrap()
                        .status(),
                    200
                );
                let mut blocked = h3.send_request(get("block")).await.unwrap();
                blocked.finish().await.unwrap();
                let (ready, _) = h2.send_request(get("ready"), true).unwrap();
                assert_eq!(ready.await.unwrap().status(), 200);
                conn.close(0u32.into(), b"done");
                let (observed, _) = h2.send_request(get("observed"), true).unwrap();
                assert_eq!(observed.await.unwrap().status(), 200);
                let (stop, _) = h2.send_request(get("stop"), true).unwrap();
                assert_eq!(h2_body(stop.await.unwrap()).await, b"ok");
                while child.try_wait().unwrap().is_none() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect(mode);
        });
        exited(mode, child);
    });
}

#[test]
fn http_loop_and_blocking_io_deadlines() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("loops.lisp");
    fs::write(
        &source,
        r#"
      (require "core")
      (require "http")
      (defun main ()
        (let ((listener (tcp-listen "127.0.0.1:0")) (items (range 512)) (caught (chan)))
          (print (tcp-local-addr listener))
          (http-serve-with listener
            (lambda (r)
              (let ((path (get r :target)))
                (cond
                  ((= path "/stop") (http-shutdown listener))
                  ((= path "/sh")
                   (try (sh "sleep 5; echo late")
                        (catch e (send caught (= (error-value e) "HTTP handler cancelled")))))
                  ((= path "/map")
                   (try (map (lambda (i)
                          (when (= i 0) (sleep 5) (http-request-timeout r 1)) i) items)
                        (catch e (send caught (= (error-value e) "HTTP handler cancelled")))))
                  ((= path "/flatten")
                   (progn (sleep 5) (http-request-timeout r 1)
                          (try (flatten items)
                               (catch e (send caught (= (error-value e) "HTTP handler cancelled"))))))
                  ((= path "/apply")
                   (progn (sleep 5) (http-request-timeout r 1)
                          (try (apply + items)
                               (catch e (send caught (= (error-value e) "HTTP handler cancelled"))))))
                  ((= path "/sort-by")
                   (try (sort-by (lambda (i)
                          (when (= i 0) (sleep 5) (http-request-timeout r 1)) i) items)
                        (catch e (send caught (= (error-value e) "HTTP handler cancelled")))))
                  ((= path "/caught")
                   (dotimes (i 5) (unless (recv caught) (throw "native cancellation"))))
                  ((= path "/while") (while true 1))
                  ((= path "/loop") (loop [n 0] (recur (+ n 1))))
                  ((= path "/times") (dotimes (i 1000000000) (+ i 1)))
                  ((= path "/upload") (http-body-next (get r :body-stream))))
                (http-response 200 "ok")))
            (hash-map :connections 1 :request-timeout-ms 100 :stream-path "/upload"
                      :io-timeout-ms 15000))))"#,
    )
    .unwrap();
    with_http_server(&source, &[], |mode, addr, child| {
        for path in [
            "while", "loop", "times", "upload", "sh", "map", "flatten", "apply", "sort-by",
            "caught", "stop",
        ] {
            let mut s = http_socket(addr);
            if path == "upload" {
                s.write_all(b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 10\r\nConnection: close\r\n\r\n").unwrap();
            } else {
                write!(
                    s,
                    "GET /{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
            let mut response = String::new();
            s.read_to_string(&mut response).unwrap();
            let expected = if matches!(path, "stop" | "caught") {
                200
            } else {
                504
            };
            assert!(
                response.starts_with(&format!("HTTP/1.1 {expected} ")),
                "{mode} {path} {response}"
            );
        }
        exited(mode, child);
    });
}

#[test]
fn https_cancelled_write_releases_only_worker() {
    let dir = TempDir::new().unwrap();
    let (cert, key) = localhost_identity(&dir);
    let source = dir.path().join("tls-write.lisp");
    fs::write(
        &source,
        r#"
      (require "http")
      (defun main ()
        (let ((args (script-args)))
          (let ((listener (tls-listen (nth args 0) (nth args 1) (nth args 2)))
                (chunk (loop [n 0 s "x"] (if (= n 16) s (recur (+ n 1) (str s s))))))
            (print (tcp-local-addr listener))
            (http-serve-with listener
              (lambda (r)
                (if (= (get r :target) "/stop")
                  (progn (http-shutdown listener) (http-response 200 "stopped"))
                  (http-stream-response 200
                    (lambda (out) (dotimes (i 1024) (http-stream-write out chunk))))))
              (hash-map :connections 1 :request-timeout-ms 400 :io-timeout-ms 15000)))))"#,
    )
    .unwrap();
    with_http_server(&source, &[&cert, &key], |mode, addr, child| {
        let connect = || {
            let config = h2_client_config(&cert).with_no_client_auth();
            let conn = tokio_rustls::rustls::ClientConnection::new(
                std::sync::Arc::new(config),
                "localhost".try_into().unwrap(),
            )
            .unwrap();
            tokio_rustls::rustls::StreamOwned::new(conn, http_socket(addr))
        };
        let mut stalled = connect();
        stalled
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut prefix = [0; 12];
        stalled.read_exact(&mut prefix).unwrap();
        assert_eq!(&prefix, b"HTTP/1.1 200");
        let mut next = connect();
        next.write_all(b"GET /stop HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut reply = String::new();
        next.read_to_string(&mut reply).unwrap();
        assert!(reply.ends_with("stopped"), "{mode} {reply}");
        exited(mode, child);
    });
}

#[cfg(unix)]
#[test]
fn http_native_worker_budget_can_grow_while_busy() {
    let dir = TempDir::new().unwrap();
    let fifo = dir.path().join("fifo");
    assert!(ProcessCommand::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let source = dir.path().join("budget.lisp");
    fs::write(
        &source,
        r#"
      (require "http")
      (defun main ()
        (let ((listener (tcp-listen (nth (script-args) 0))))
          (print (tcp-local-addr listener))
          (http-serve-with listener
            (lambda (r)
              (let ((path (get r :target)))
                (cond
                  ((= path "/hold") (http-response 200 (read-file (nth (script-args) 1))))
                  ((= path "/busy")
                    (progn (http-request-timeout r 150)
                           (http-response 200 (json-stringify [1]))))
                  ((= path "/shrink")
                    (progn (http-set-native-worker-limit 1)
                           (http-response 200 "shrunk")))
                  ((= path "/expand")
                    (progn (http-set-native-worker-limit 2)
                           (http-response 200 (json-stringify [3]))))
                  ((= path "/grow")
                    (progn (http-reconfigure listener (hash-map :native-workers 2))
                           (http-response 200 (json-stringify [2]))))
                  (true (http-shutdown listener) (http-response 200 "bye")))))
            (hash-map :connections 3 :native-workers 1))))"#,
    )
    .unwrap();
    with_http_server(&source, &[&fifo], |mode, addr, child| {
        let request = |path: &str| {
            let mut socket = http_socket(addr);
            write!(
                socket,
                "GET /{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            socket
        };
        let reply = |mut socket: std::net::TcpStream| {
            let mut text = String::new();
            socket.read_to_string(&mut text).unwrap();
            text
        };
        let held = request("hold");
        // Opening the writer completes only once the handler owns the slot.
        let (tx, rx) = mpsc::channel();
        let path = fifo.clone();
        thread::spawn(move || {
            tx.send(fs::OpenOptions::new().write(true).open(path))
                .unwrap()
        });
        let mut writer = rx.recv_timeout(Duration::from_secs(4)).unwrap().unwrap();
        assert!(
            reply(request("busy")).starts_with("HTTP/1.1 504 "),
            "{mode}"
        );
        assert!(reply(request("grow")).ends_with("[2]"), "{mode}");
        assert!(reply(request("shrink")).ends_with("shrunk"), "{mode}");
        assert!(
            reply(request("busy")).starts_with("HTTP/1.1 504 "),
            "{mode}"
        );
        assert!(reply(request("expand")).ends_with("[3]"), "{mode}");
        writer.write_all(b"done").unwrap();
        drop(writer);
        assert!(reply(held).ends_with("done"), "{mode}");
        assert!(reply(request("stop")).ends_with("bye"), "{mode}");
        exited(mode, child);
    });
}

#[cfg(unix)]
#[test]
fn http_os_waits_and_atomic_files() {
    let dir = TempDir::new().unwrap();
    let fifo = dir.path().join("fifo");
    assert!(ProcessCommand::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let target = dir.path().join("target");
    let source = dir.path().join("io.lisp");
    fs::write(
        &source,
        r#"
      (require "http")
      (defun main ()
        (let ((args (script-args)) (done (chan)))
          (let ((listener (tcp-listen (nth args 0))) (fifo (nth args 1)) (file (nth args 2)))
            (print (tcp-local-addr listener))
            (http-serve-with listener
              (lambda (r)
                (let ((path (get r :target)))
                  (cond
                    ((= path "/stop") (progn (http-shutdown listener) (http-response 200 "bye")))
                    ((= path "/verify")
                      (progn
                        (http-request-timeout r 2000)
                        (http-reconfigure listener (hash-map :native-workers 8))
                        (unless (and (recv done) (recv done) (recv done) (recv done) (recv done))
                          (throw "missing cancellation"))
                        (unless (= (read-file file) "old") (throw "unexpected write"))
                        (write-file file (json-stringify (json-parse "[1,2,3]")))
                        (http-response 200 (read-line))))
                    (true
                      (http-request-timeout r 100)
                      (try
                        (cond
                          ((= path "/fifo") (read-file fifo))
                          ((= path "/tls") (tls-listen "127.0.0.1:0" fifo fifo))
                          ((= path "/line") (read-line))
                          ((= path "/stdin") (read-stdin))
                          ((= path "/write")
                            (progn (sleep 5) (http-request-timeout r 1) (write-file file "bad"))))
                        (catch e (send done (= (error-value e) "HTTP handler cancelled"))))
                      (http-response 200 "late")))))
              (hash-map :connections 1 :native-workers 4)))))"#,
    )
    .unwrap();
    with_http_server(&source, &[&fifo, &target], |mode, addr, child| {
        fs::write(&target, "old").unwrap();
        let get = |path: &str| {
            let mut s = http_socket(addr);
            write!(
                s,
                "GET /{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            let mut reply = String::new();
            s.read_to_string(&mut reply).unwrap();
            reply
        };
        let stdin = child.stdin.as_mut().unwrap();
        stdin.write_all(b"par").unwrap();
        for path in ["fifo", "tls", "line", "stdin", "write"] {
            let reply = get(path);
            assert!(reply.starts_with("HTTP/1.1 504 "), "{mode} {path} {reply}");
        }
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        stdin.write_all(b"tial\r\n").unwrap();
        let reply = get("verify");
        assert!(reply.ends_with("partial"), "{mode} {reply}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "[1,2,3]");
        assert!(get("stop").ends_with("bye"));
        exited(mode, child);
    });
}
