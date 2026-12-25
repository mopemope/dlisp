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
        for name in [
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
            "http-exchange",
            "http-dispatch",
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
