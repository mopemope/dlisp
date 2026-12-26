//! Isolate the HTTP fixture so its GC initialization thread stays alive
//! through both evaluator and compiled socket operations.
use dlisp_core::ast::Value;
use dlisp_core::interpreter::{Interpreter, default_env};
use dlisp_core::parser::parse;

#[tokio::test]
async fn http_server_compiles_and_serves_with_and_without_jit() {
    use std::io::{Read, Write};
    for compiled in [false, true] {
        let mut env = default_env();
        let mut interpreter = Interpreter::new();
        for form in parse(include_str!("../../example-lisp/http_server.lisp")).unwrap() {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for form in parse(
            r#"
            (defun slow-native () (sh "sleep 3; echo late"))
            (defun start-waiter (ready done)
              (spawn (lambda () (send ready true)
                     (try (sleep 3000) (catch e (send done (error-value e)))))))
        "#,
        )
        .unwrap()
        {
            interpreter.eval(form, &mut env).await.unwrap();
        }
        for name in [
            "slow-native",
            "start-waiter",
            "http-body?",
            "http-chunked-response",
            "http-read-body",
            "http-length",
            "http-header-name?",
            "http-reject-headers",
            "http-read-headers",
            "http-read-request",
            "http-response",
            "http-reason",
            "http-write-response",
            "http-persistent?",
            "http-send",
            "http-invoke",
            "http-exchange-inner",
            "http-validate-timeout",
            "http-request-timeout",
            "http-exchange",
            "http-dispatch",
            "http2-handle",
            "http-client",
            "http2-worker",
            "http-stop-pool",
            "http-accept",
            "http-setting",
            "http-configure",
            "http-reconfigure",
            "http-native-worker-limit",
            "http-set-native-worker-limit",
            "http-cancelled?",
            "http-check-cancelled",
            "http-cancellable-sleep",
            "http-run",
            "http-serve-with",
            "http-serve-stream",
            "http-parse-length",
            "http-request",
            "http-framing",
            "http-status-line",
            "http-send-buffered",
            "http-produce",
            "http-stream-response",
            "send-parts",
            "http-websocket",
            "websocket-stream-response",
            "echo-parts",
            "websocket-select",
            "websocket-protocol",
            "echo-options",
            "websocket-deflate",
            "websocket-response",
            "http-upgrade",
            "echo-messages",
            "body-size",
            "http2-process",
            "http2-serve",
            "http-serve-one",
            "http-worker",
            "http-serve",
            "route",
            "open-listener",
            "main",
        ] {
            let mut function = env.borrow().get(name).unwrap();
            let Value::UserFunc { jit_code, .. } = &mut function else {
                panic!()
            };
            assert!(jit_code.is_some(), "{name} must compile");
            if !compiled {
                *jit_code = None;
            }
            env.borrow_mut().set(name.to_string(), function);
        }
        let eval = |s: &str| parse(s).unwrap().remove(0);
        let listener = interpreter
            .eval(eval(r#"(tcp-listen "127.0.0.1:0")"#), &mut env)
            .await
            .unwrap();
        env.borrow_mut().set("listener".into(), listener);
        let Value::String(addr) = interpreter
            .eval(eval("(tcp-local-addr listener)"), &mut env)
            .await
            .unwrap()
        else {
            panic!()
        };
        let mut client = std::net::TcpStream::connect(&addr).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        interpreter
            .eval(eval("(http-serve-one listener route)"), &mut env)
            .await
            .unwrap();
        let mut post = std::net::TcpStream::connect(&addr).unwrap();
        post.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        post.write_all(
            b"POST /echo HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 4\r\n\r\n\x00\xff\x80\n",
        )
        .unwrap();
        interpreter
            .eval(eval("(http-serve-one listener route)"), &mut env)
            .await
            .unwrap();
        let mut bytes = Vec::new();
        post.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes,b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 4\r\nConnection: close\r\n\r\n\x00\xff\x80\n");
        let mut pipeline = std::net::TcpStream::connect(&addr).unwrap();
        pipeline
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        pipeline.write_all(b"POST /echo HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n2\r\na\0\r\n1\r\nb\r\n0\r\n\r\nGET /chunks HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
        interpreter
            .eval(eval("(http-serve-one listener route)"), &mut env)
            .await
            .unwrap();
        let mut reply = Vec::new();
        pipeline.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 3\r\nConnection: keep-alive\r\n\r\na\0b",
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n12\r\nこんにちは、\r\n6\r\ndlisp!\r\n0\r\n\r\n"
        ).as_bytes(), "compiled={compiled}");
        let mut upload = std::net::TcpStream::connect(&addr).unwrap();
        upload
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        upload
            .write_all(b"POST /size HTTP/1.1\r\nHost: localhost\r\nContent-Length: 65537\r\n\r\n")
            .unwrap();
        upload.write_all(&[255; 65537]).unwrap();
        interpreter.eval(eval(r#"(let ((c (tcp-accept listener))) (http-exchange c route 1 "/size") (tcp-close c))"#), &mut env).await.unwrap();
        let mut size = String::new();
        upload.read_to_string(&mut size).unwrap();
        assert!(size.ends_with("\r\n\r\n65537"), "{size}");

        // Upgrade and the first fragmented text message share a TCP write.
        let mut ws = std::net::TcpStream::connect(&addr).unwrap();
        ws.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut wire=b"GET /ws HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive, Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: echo.v1, echo.v2\r\n\r\n".to_vec();
        wire.extend([
            1,
            129,
            1,
            2,
            3,
            4,
            b'h' ^ 1,
            128,
            129,
            5,
            6,
            7,
            8,
            b'i' ^ 5,
            136,
            128,
            9,
            10,
            11,
            12,
        ]);
        ws.write_all(&wire).unwrap();
        interpreter
            .eval(eval("(http-serve-one listener route)"), &mut env)
            .await
            .unwrap();
        let mut messages = Vec::new();
        ws.read_to_end(&mut messages).unwrap();
        assert!(
            String::from_utf8_lossy(&messages)
                .to_ascii_lowercase()
                .contains("sec-websocket-protocol: echo.v2\r\n")
        );
        assert!(messages.starts_with(b"HTTP/1.1 101 "));
        assert!(
            messages.ends_with(b"\r\n\r\n\x81\x02hi\x88\x00"),
            "{messages:?}"
        );

        // A UTF-8 scalar split across fragments, with a Ping between.
        let mut pieces = std::net::TcpStream::connect(&addr).unwrap();
        pieces
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut frames=b"GET /ws-stream HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n".to_vec();
        frames.extend([
            1,
            129,
            1,
            2,
            3,
            4,
            0xe7 ^ 1,
            137,
            129,
            5,
            6,
            7,
            8,
            b'x' ^ 5,
            128,
            130,
            9,
            10,
            11,
            12,
            0x8c ^ 9,
            0xab ^ 10,
            136,
            128,
            1,
            2,
            3,
            4,
        ]);
        pieces.write_all(&frames).unwrap();
        interpreter
            .eval(eval("(http-serve-one listener route)"), &mut env)
            .await
            .unwrap();
        let mut reply = Vec::new();
        pieces.read_to_end(&mut reply).unwrap();
        assert!(
            reply.ends_with(b"\x01\x01\xe7\x8a\x01x\x80\x02\x8c\xab\x88\x00"),
            "{reply:?}"
        );

        let mut streamed = std::net::TcpStream::connect(&addr).unwrap();
        streamed
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        streamed
            .write_all(b"GET /stream HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        interpreter
            .eval(eval("(http-serve-one listener route)"), &mut env)
            .await
            .unwrap();
        let mut reply = Vec::new();
        streamed.read_to_end(&mut reply).unwrap();
        assert!(reply.ends_with(b"2\r\n\x00\xff\r\n3\r\nend\r\n0\r\n\r\n"));
        // A request can still receive its response after a TCP half-close.
        let mut half = std::net::TcpStream::connect(&addr).unwrap();
        half.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        half.shutdown(std::net::Shutdown::Write).unwrap();
        interpreter
            .eval(eval("(http-serve-one listener route)"), &mut env)
            .await
            .unwrap();
        let mut reply = String::new();
        half.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200 "), "{compiled} {reply}");

        env.borrow_mut()
            .set("items".into(), Value::vector(vec![Value::Integer(1); 1024]));
        env.borrow_mut()
            .set("batch".into(), Value::vector(vec![Value::Integer(1); 256]));
        env.borrow_mut()
            .set("text".into(), Value::String("ab".repeat(1024)));
        let mut waits = vec![
            "(slow-native)".to_string(),
            "(sleep 3000)".into(),
            "(recv (chan))".into(),
            "(dotimes (i 1000000) (+ i 1))".into(),
        ];
        for (i, body) in [
            r#"(string-split text "a")"#,
            r#"(string-replace text "a" "b")"#,
            "(some (lambda (x) true) items)",
            "(map (lambda (x) x) items)",
            "(apply + items)",
            "(sort-by (lambda (x) x) items)",
            "(apply append [items])",
            "(apply (lambda (xs) (reverse xs)) [batch])",
            "(flatten items)",
            "(json-stringify items)",
            r#"(json-parse "true")"#,
            r#"(read-file "absent")"#,
            r#"(file-exists? "absent")"#,
            r#"(list-dir ".")"#,
            "(reverse items)",
            "(dolist (i items) (+ i 1))",
        ]
        .iter()
        .enumerate()
        {
            let name = format!("cancel-probe-{i}");
            let form = format!("(defun {name} (items text batch) {body})");
            interpreter.eval(eval(&form), &mut env).await.unwrap();
            let mut function = env.borrow().get(&name).unwrap();
            let Value::UserFunc { jit_code, .. } = &mut function else {
                panic!()
            };
            assert!(jit_code.is_some(), "{body} must compile");
            if !compiled {
                *jit_code = None;
                env.borrow_mut().set(name.clone(), function);
            }
            waits.push(format!(
                "(sleep 5) (http-request-timeout r 1) ({name} items text batch)"
            ));
        }
        for wait in waits {
            let mut socket = std::net::TcpStream::connect(&addr).unwrap();
            socket
                .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .unwrap();
            let caught = interpreter.eval(eval("(chan)"), &mut env).await.unwrap();
            env.borrow_mut().set("caught".into(), caught);
            let call = format!(
                "(http-serve-one listener (lambda (r) (http-request-timeout r 40) (try (progn {wait}) (catch e (send caught (and (http-cancelled? r) (= (error-value e) \"HTTP handler cancelled\"))))) (http-response 200 \"late\")))"
            );
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                interpreter.eval(eval(&call), &mut env),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(
                matches!(
                    interpreter
                        .eval(eval("(try-recv caught)"), &mut env)
                        .await
                        .unwrap(),
                    Value::Bool(true)
                ),
                "{compiled} did not interrupt {wait}"
            );
            let mut reply = String::new();
            socket.read_to_string(&mut reply).unwrap();
            assert!(
                reply.starts_with("HTTP/1.1 504 "),
                "{compiled} {wait} {reply}"
            );
        }
        // The evaluator and compiled child must both see a deadline
        // set after the child has started.
        {
            let mut socket = std::net::TcpStream::connect(&addr).unwrap();
            socket
                .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .unwrap();
            let program = if compiled {
                r#"
              (let ((ready (chan)) (done (chan)))
                (http-serve-one listener (lambda (r)
                  (start-waiter ready done)
                  (recv ready)
                  (http-request-timeout r 50)
                  (sleep 3000)))
                (= (recv done) "HTTP handler cancelled"))"#
            } else {
                r#"
              (let ((ready (chan)) (result (chan)))
                (http-serve-one listener (lambda (r)
                  (spawn (lambda ()
                    (spawn (lambda ()
                      (send ready true)
                      (try (recv (chan))
                           (catch e (send result (= (error-value e) "HTTP handler cancelled"))))))))
                  (recv ready)
                  (http-request-timeout r 50)
                  (sleep 3000)))
                (recv result))"#
            };
            let tasks = tokio::task::LocalSet::new();
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                tasks.run_until(interpreter.eval(eval(program), &mut env)),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(matches!(result, Value::Bool(true)), "{result:?}");
        }
        interpreter
            .eval(eval("(tcp-close listener)"), &mut env)
            .await
            .unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert_eq!(
            response,
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: 24\r\nConnection: close\r\n\r\nこんにちは、dlisp!"
        );
    }
}
