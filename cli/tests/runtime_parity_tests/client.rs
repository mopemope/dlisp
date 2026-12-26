use super::*;
use std::net::TcpListener;

const MODES: &[&str] = &["interpreter", "checked-jit", "aot", "aot-release"];

#[test]
fn http_fetch_rejects_invalid_input_before_dispatch() {
    run_case_in_modes(
        r#"(try (http-fetch "file:///tmp/data" {}) (catch e (print (error-value e))))
           (try (http-fetch "http://localhost" {:timeout-ms 0}) (catch e (print (error-value e))))
           (try (http-fetch "http://localhost" {:connect-timeout-ms -1})
                (catch e (print (error-value e))))
           (try (http-fetch "http://localhost" {:headers {"Content-Length" "7"}})
                (catch e (print (error-value e))))
           (try (http-fetch "http://localhost" {:headers {:bad "value"}})
                (catch e (print (error-value e))))
           (try (http-fetch "http://localhost" {:body [0 256]}) (catch e (print (error-value e))))
           (try (http-fetch "http://localhost" {:typo true}) (catch e (print (error-value e))))"#,
        &"http-fetch: invalid-input\n".repeat(7),
        0,
        MODES,
    );
}

fn accept_with_timeout(listener: &TcpListener) -> std::net::TcpStream {
    listener.set_nonblocking(true).unwrap();
    let start = std::time::Instant::now();
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket.set_nonblocking(false).unwrap();
                return socket;
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    && start.elapsed() < Duration::from_secs(75) =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("test client did not connect: {e}"),
        }
    }
}

fn read_headers(input: &mut impl BufRead) -> String {
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(input.read_line(&mut headers).unwrap(), 0);
    }
    headers
}

#[test]
fn http_fetch_preserves_bytes_status_and_pool_and_bounds_chunked_responses() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/path?q=1", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        for _ in MODES {
            let socket = accept_with_timeout(&listener);
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut input = BufReader::new(socket);
            let headers = read_headers(&mut input);
            assert!(headers.starts_with("POST /path?q=1 HTTP/1.1\r\n"));
            assert!(headers.contains("\r\nx-test: yes\r\n"));
            let mut body = [0; 3];
            input.read_exact(&mut body).unwrap();
            assert_eq!(body, [0, 255, 65]);
            input
                .get_mut()
                .write_all(
                    b"HTTP/1.1 409 Conflict\r\nX-Test: ok\r\nContent-Length: 2\r\n\r\n\xff\x00",
                )
                .unwrap();
            assert!(read_headers(&mut input).starts_with("PUT /path?q=1 HTTP/1.1\r\n"));
            input.read_exact(&mut body).unwrap();
            assert_eq!(body, "猫".as_bytes());
            input
                .get_mut()
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /redirect\r\nContent-Length: 0\r\n\r\n",
                )
                .unwrap();
            assert!(read_headers(&mut input).starts_with("GET /path?q=1 HTTP/1.1\r\n"));
            input.get_mut().write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n1\r\nc\r\n0\r\n\r\n").unwrap();
        }
    });
    run_case_in_modes(
        &r#"(let ((res (http-fetch "URL" {:method "POST" :body [0 255 65]
                                      :headers {"X-Test" "yes"} :max-bytes 2})))
              (print (get res :status))
              (print (get (get res :headers) "x-test"))
              (print (get res :body)))
            (print (get (http-fetch "URL" {:method "PUT" :body "猫" :max-bytes 0}) :status))
            (try (http-fetch "URL" {:max-bytes 2}) (catch e (print (error-value e))))"#
            .replace("URL", &url),
        "409\nok\n[255 0]\n302\nhttp-fetch: body-too-large\n",
        0,
        MODES,
    );
    server.join().unwrap();
}

#[test]
fn http_fetch_times_out_during_the_body() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        for _ in MODES {
            let socket = accept_with_timeout(&listener);
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut input = BufReader::new(socket);
            read_headers(&mut input);
            input
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\na")
                .unwrap();
            assert_eq!(input.read(&mut [0]).unwrap(), 0);
        }
    });
    run_case_in_modes(
        &r#"(try (http-fetch "URL" {:timeout-ms 350}) (catch e (print (error-value e))))"#
            .replace("URL", &url),
        "http-fetch: timeout\n",
        0,
        MODES,
    );
    server.join().unwrap();
}

#[test]
fn http_fetch_verifies_tls_and_accepts_a_private_ca_and_client_identity() {
    use std::sync::Arc;
    use tokio_rustls::rustls::{
        self,
        pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    };
    let dir = TempDir::new().unwrap();
    let (cert, key) = localhost_identity(&dir);
    let der = CertificateDer::from_pem_file(&cert).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(der.clone()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        provider.clone(),
    )
    .build()
    .unwrap();
    let config = Arc::new(
        rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![der], PrivateKeyDer::from_pem_file(&key).unwrap())
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "https://localhost:{}/",
        listener.local_addr().unwrap().port()
    );
    let server = thread::spawn(move || {
        let accept = || {
            let socket = accept_with_timeout(&listener);
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            rustls::StreamOwned::new(
                rustls::ServerConnection::new(config.clone()).unwrap(),
                socket,
            )
        };
        for _ in MODES {
            assert!(accept().read(&mut [0]).is_err());
            let mut input = BufReader::new(accept());
            read_headers(&mut input);
            input
                .get_mut()
                .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                .unwrap();
            input.get_mut().flush().unwrap();
        }
    });
    run_case_in_modes(
        &r#"(try (http-fetch "URL" {}) (catch e (print (error-value e))))
           (let ((ca (read-file "CERT")))
             (print (get (http-fetch "URL"
                           (hash-map :ca-pem ca :identity-pem (string-append ca (read-file "KEY")))) :status)))"#
            .replace("URL", &url).replace("CERT", cert.to_str().unwrap()).replace("KEY", key.to_str().unwrap()),
        "http-fetch: tls\n204\n",
        0,
        MODES,
    );
    server.join().unwrap();
}

#[test]
fn tcp_connect_resolves_a_host_and_supports_existing_stream_operations() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("localhost:{}", listener.local_addr().unwrap().port());
    let server = thread::spawn(move || {
        for _ in MODES {
            let mut socket = accept_with_timeout(&listener);
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = [0; 4];
            socket.read_exact(&mut bytes).unwrap();
            assert_eq!(&bytes, b"hi\r\n");
            socket.write_all(b"ok\r\n\0\xff").unwrap();
            assert_eq!(socket.read(&mut [0]).unwrap(), 0);
        }
    });
    run_case_in_modes(
        &r#"(try (tcp-connect "ADDR" 0) (catch e (print (error-value e))))
            (let ((client (tcp-connect "ADDR" 3000)))
              (tcp-write-line client "hi")
              (print (tcp-read-line client))
              (print (tcp-read-bytes client 2))
              (print (tcp-close client)))"#
            .replace("ADDR", &addr),
        "tcp-connect: invalid arguments\nok\n[0 255]\ntrue\n",
        0,
        MODES,
    );
    server.join().unwrap();
}
