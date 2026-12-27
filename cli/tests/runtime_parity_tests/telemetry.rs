use super::*;
use serde_json::Value;
use std::net::TcpListener;

struct Post {
    headers: String,
    body: Vec<u8>,
}

fn run(
    mode: &str,
    body: &str,
    configure: impl FnOnce(&mut Command, &str),
) -> (std::process::Output, Vec<Post>) {
    let dir = TempDir::new().unwrap();
    let mut command = program_command(body, mode, &dir);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("OTEL_") {
            command.env_remove(name);
        }
    }
    command
        .env("XDG_STATE_HOME", dir.path())
        .env_remove("DLISP_DIAGNOSTICS");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    configure(
        &mut command,
        &format!("http://{}", listener.local_addr().unwrap()),
    );
    let child = thread::spawn(move || command.timeout(Duration::from_secs(8)).output().unwrap());
    let mut posts = vec![];
    loop {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if child.is_finished() {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(e) => panic!("{e}"),
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
        }
        let headers = headers.to_ascii_lowercase();
        let length = headers
            .lines()
            .find_map(|s| s.strip_prefix("content-length: "))
            .unwrap();
        let mut body = vec![0; length.parse().unwrap()];
        reader.read_exact(&mut body).unwrap();
        let (mime, reply) = if headers.contains("content-type: application/json") {
            ("application/json", "{}")
        } else {
            ("application/x-protobuf", "")
        };
        write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        posts.push(Post { headers, body });
    }
    (child.join().unwrap(), posts)
}

fn attr<'a>(object: &'a Value, key: &str) -> &'a Value {
    &object["attributes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["key"] == key)
        .unwrap()["value"]
}

#[test]
fn correlated_run_tasks_and_workers_in_all_modes() {
    for mode in ["interpreter", "checked-jit", "aot", "aot-release"] {
        let (output, posts) = run(
            mode,
            "(print (await (task (lambda () (pmap 2 abs [-1 -2])))))",
            |cmd, base| {
                cmd.env("OTEL_EXPORTER_OTLP_ENDPOINT", format!("{base}/demo"))
                    .env(
                        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
                        format!("{base}/custom"),
                    )
                    .env("OTEL_EXPORTER_OTLP_PROTOCOL", "http/json")
                    .env("OTEL_EXPORTER_OTLP_HEADERS", "x-test=local")
                    .env("OTEL_SERVICE_NAME", "worker-test");
            },
        );
        assert!(output.status.success(), "{mode}: {output:?}");
        assert_eq!(output.stdout, b"[1 2]\n");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            if mode == "checked-jit" {
                "JIT main: compiled\n"
            } else {
                ""
            }
        );
        assert_eq!(posts.len(), 3, "{mode}");
        let json = |path: &str| -> Value {
            let post = posts
                .iter()
                .find(|p| p.headers.starts_with(&format!("post {path} ")))
                .unwrap();
            assert!(post.headers.contains("x-test: local"));
            assert!(!String::from_utf8_lossy(&post.body).contains("probe.lisp"));
            serde_json::from_slice(&post.body).unwrap()
        };
        let traces = json("/custom");
        let resource = &traces["resourceSpans"][0];
        assert_eq!(
            attr(&resource["resource"], "service.name")["stringValue"],
            "worker-test"
        );
        assert_eq!(
            attr(&resource["resource"], "dlisp.execution.mode")["stringValue"],
            if mode.starts_with("aot") {
                "aot"
            } else {
                "script"
            }
        );
        let spans = resource["scopeSpans"][0]["spans"].as_array().unwrap();
        let span = |name: &str| spans.iter().find(|s| s["name"] == name).unwrap();
        let root = span("dlisp.run");
        let task = span("dlisp.task");
        assert_eq!(task["parentSpanId"], root["spanId"]);
        assert_eq!(spans.len(), 4, "{mode}: {spans:?}");
        for s in spans {
            assert_eq!(s["traceId"], root["traceId"]);
            assert_eq!(attr(s, "dlisp.outcome")["stringValue"], "ok");
            if s["name"] == "dlisp.pmap.worker" {
                assert_eq!(s["parentSpanId"], task["spanId"], "{mode}");
            }
        }
        let logs = json("/demo/v1/logs");
        let log = &logs["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
        assert_eq!(log["body"]["stringValue"], "dlisp.run.end");
        assert_eq!(log["traceId"], root["traceId"]);
        assert_eq!(log["spanId"], root["spanId"]);
        assert_eq!(attr(log, "process.exit.code")["intValue"], "0");

        let metrics = json("/demo/v1/metrics");
        let duration = &metrics["resourceMetrics"][0]["scopeMetrics"][0]["metrics"][0];
        assert_eq!(duration["name"], "dlisp.operation.duration");
        assert_eq!(duration["unit"], "s");
        let points = duration["histogram"]["dataPoints"].as_array().unwrap();
        assert_eq!(points.len(), 3);
        let workers = points
            .iter()
            .find(|p| attr(p, "dlisp.operation")["stringValue"] == "dlisp.pmap.worker")
            .unwrap();
        assert_eq!(workers["count"].to_string().trim_matches('"'), "2");
    }
}

#[test]
fn exits_export_only_selected_signals_without_exception_text() {
    for (mode, body, code) in [
        ("interpreter", r#"(throw "private-message")"#, 1),
        ("aot", r#"(throw "private-message")"#, 1),
        ("jit", "(exit 7)", 7),
    ] {
        let (out, posts) = run(mode, body, |cmd, base| {
            cmd.env("OTEL_EXPORTER_OTLP_ENDPOINT", base)
                .env("OTEL_EXPORTER_OTLP_LOGS_PROTOCOL", "http/json")
                .env("OTEL_TRACES_EXPORTER", "none")
                .env("OTEL_METRICS_EXPORTER", "none")
                .env("DLISP_DIAGNOSTICS", "json");
        });
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        assert_eq!(posts.len(), 1);
        assert!(!String::from_utf8_lossy(&posts[0].body).contains("private-message"));
        let data: Value = serde_json::from_slice(&posts[0].body).unwrap();
        let log = &data["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
        assert_eq!(log["severityNumber"], 17);
        assert_eq!(attr(log, "process.exit.code")["intValue"], code.to_string());
    }
}

#[test]
fn explicit_signal_defaults_to_protobuf_and_respects_disable() {
    for disabled in [true, false] {
        let (out, posts) = run("interpreter", "(print 1)", |cmd, base| {
            cmd.env(
                "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
                format!("{base}/trace"),
            )
            .env("OTEL_SDK_DISABLED", disabled.to_string());
        });
        assert!(out.status.success());
        assert_eq!(out.stdout, b"1\n");
        assert!(out.stderr.is_empty());
        if disabled {
            assert!(posts.is_empty());
        } else {
            assert_eq!(posts.len(), 1);
            assert!(posts[0].headers.starts_with("post /trace "));
            assert!(posts[0]
                .headers
                .contains("content-type: application/x-protobuf"));
            assert!(!posts[0].body.is_empty());
        }
    }
}

#[test]
fn stalled_collector_does_not_block_exit() {
    let stalled = TcpListener::bind("127.0.0.1:0").unwrap();
    let (out, _) = run("interpreter", "(print 42)", |cmd, _| {
        cmd.env(
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            format!("http://{}", stalled.local_addr().unwrap()),
        )
        .env("OTEL_EXPORTER_OTLP_TIMEOUT", "30000");
    });
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"42\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn pmap_distinguishes_the_failed_worker_from_cancelled_peers() {
    let body = r#"(let ((q (chan)) (blocked (chan)))
        (print (try (pmap 2 (lambda (x)
          (if (= x 1) (progn (send q true) (recv blocked))
                      (progn (recv q) (throw :failed)))) [1 2])
          (catch e :caught))))"#;
    for mode in ["interpreter", "checked-jit", "aot"] {
        let (out, posts) = run(mode, body, |cmd, base| {
            cmd.env("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", base)
                .env("OTEL_EXPORTER_OTLP_PROTOCOL", "http/json");
        });
        assert!(out.status.success(), "{mode}: {out:?}");
        assert_eq!(out.stdout, b":caught\n");
        if mode == "checked-jit" {
            assert_eq!(out.stderr, b"JIT main: compiled\n");
        }
        let data: Value = serde_json::from_slice(&posts[0].body).unwrap();
        let mut outcomes: Vec<_> = data["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["name"] == "dlisp.pmap.worker")
            .map(|s| attr(s, "dlisp.outcome")["stringValue"].as_str().unwrap())
            .collect();
        outcomes.sort_unstable();
        assert_eq!(outcomes, ["cancelled", "error"], "{mode}");
    }
}

#[test]
fn empty_overrides_inherit_the_common_endpoint_and_protocol() {
    let (out, posts) = run("interpreter", "(print 1)", |cmd, base| {
        cmd.env("OTEL_EXPORTER_OTLP_ENDPOINT", format!("{base}/demo?arg=t"))
            .env("OTEL_EXPORTER_OTLP_PROTOCOL", "http/json")
            .env("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "")
            .env("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL", "")
            .env("OTEL_TRACES_EXPORTER", "")
            .env("OTEL_METRICS_EXPORTER", "none")
            .env("OTEL_LOGS_EXPORTER", "none");
    });
    assert!(out.status.success());
    assert_eq!(posts.len(), 1);
    assert!(posts[0].headers.starts_with("post /demo/v1/traces?arg=t "));
    assert!(posts[0].headers.contains("content-type: application/json"));
}

#[test]
fn worker_exit_is_not_delayed_by_a_stalled_collector() {
    let stalled = TcpListener::bind("127.0.0.1:0").unwrap();
    let (out, _) = run(
        "checked-jit",
        "(spawn (lambda () (exit 6))) (sleep 500) (print :never) (exit 7)",
        |cmd, _| {
            cmd.env(
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                format!("http://{}", stalled.local_addr().unwrap()),
            );
        },
    );
    assert_eq!(out.status.code(), Some(6), "{out:?}");
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, b"JIT main: compiled\n");
}
