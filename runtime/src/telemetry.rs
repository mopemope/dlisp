//! Opt-in, process-scoped OTLP export. The SDK never receives script source,
//! arguments, filenames, exception text, or the application's log stream.
use opentelemetry::{
    Context, KeyValue,
    logs::{LogRecord, Logger, LoggerProvider, Severity},
    metrics::{Histogram, MeterProvider},
    trace::{Status, TraceContextExt, Tracer, TracerProvider},
};
use opentelemetry_otlp::{
    LogExporter, MetricExporter, Protocol, SpanExporter, WithExportConfig, WithHttpConfig,
};
use opentelemetry_sdk::{
    Resource,
    logs::SdkLoggerProvider,
    metrics::SdkMeterProvider,
    resource::{EnvResourceDetector, TelemetryResourceDetector},
    trace::{SdkTracer, SdkTracerProvider},
};
use std::{
    env,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

static SESSION: OnceLock<Session> = OnceLock::new();
const FLUSH_BUDGET: Duration = Duration::from_secs(2);
const SCOPE: &str = "dlisp";

struct Session {
    traces: Option<SdkTracerProvider>,
    metrics: Option<SdkMeterProvider>,
    logs: Option<SdkLoggerProvider>,
    tracer: Option<SdkTracer>,
    duration: Option<Histogram<f64>>,
    run: Operation,
    exit_code: OnceLock<i32>,
}

pub(crate) struct Operation {
    name: &'static str,
    context: Context,
    started: Instant,
    failed: AtomicBool,
}

fn nonempty(key: &str) -> Option<String> {
    env::var(key).ok().filter(|s| !s.is_empty())
}

fn setting(signal: &str, key: &str) -> Option<String> {
    nonempty(&format!("OTEL_EXPORTER_OTLP_{signal}_{key}"))
        .or_else(|| nonempty(&format!("OTEL_EXPORTER_OTLP_{key}")))
}

fn endpoint(signal: &str) -> Option<reqwest::Url> {
    if nonempty(&format!("OTEL_{signal}_EXPORTER"))
        .is_some_and(|v| !v.split(',').any(|s| s.trim() == "otlp"))
    {
        return None;
    }
    let mut url = if let Some(value) = nonempty(&format!("OTEL_EXPORTER_OTLP_{signal}_ENDPOINT")) {
        reqwest::Url::parse(&value).ok()?
    } else {
        // Append to the path only. A collector can also require a query.
        let mut base = reqwest::Url::parse(&nonempty("OTEL_EXPORTER_OTLP_ENDPOINT")?).ok()?;
        base.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .extend(["v1", &signal.to_ascii_lowercase()]);
        base
    };
    url.set_fragment(None);
    matches!(url.scheme(), "http" | "https").then_some(url)
}

// Build outside Tokio. Do not follow redirects with configured OTLP headers.
fn client(signal: &str) -> Option<(reqwest::blocking::Client, Protocol, String)> {
    let url = endpoint(signal)?;
    let protocol = match setting(signal, "PROTOCOL").as_deref() {
        Some("http/json") => Protocol::HttpJson,
        Some("http/protobuf") | None => Protocol::HttpBinary,
        _ => return None,
    };
    let ms = setting(signal, "TIMEOUT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(10000);
    reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(ms))
        .build()
        .ok()
        .map(|http| (http, protocol, url.into()))
}

impl Session {
    fn new(mode: &'static str) -> Self {
        let mut resource = Resource::builder_empty()
            .with_service_name(SCOPE)
            .with_detector(Box::new(EnvResourceDetector::new()))
            .with_detector(Box::new(TelemetryResourceDetector));
        if let Ok(name) = env::var("OTEL_SERVICE_NAME")
            && !name.is_empty()
        {
            resource = resource.with_service_name(name);
        }
        let resource = resource
            .with_attribute(KeyValue::new("dlisp.execution.mode", mode))
            .build();
        let traces = client("TRACES").and_then(|(http, protocol, url)| {
            let exporter = SpanExporter::builder()
                .with_http()
                .with_endpoint(url)
                .with_protocol(protocol)
                .with_http_client(http)
                .build()
                .ok()?;
            Some(
                SdkTracerProvider::builder()
                    .with_resource(resource.clone())
                    .with_batch_exporter(exporter)
                    .build(),
            )
        });
        let metrics = client("METRICS").and_then(|(http, protocol, url)| {
            let exporter = MetricExporter::builder()
                .with_http()
                .with_endpoint(url)
                .with_protocol(protocol)
                .with_http_client(http)
                .build()
                .ok()?;
            Some(
                SdkMeterProvider::builder()
                    .with_resource(resource.clone())
                    .with_periodic_exporter(exporter)
                    .build(),
            )
        });
        let logs = client("LOGS").and_then(|(http, protocol, url)| {
            let exporter = LogExporter::builder()
                .with_http()
                .with_endpoint(url)
                .with_protocol(protocol)
                .with_http_client(http)
                .build()
                .ok()?;
            Some(
                SdkLoggerProvider::builder()
                    .with_resource(resource)
                    .with_batch_exporter(exporter)
                    .build(),
            )
        });
        let tracer = traces.as_ref().map(|t| t.tracer(SCOPE));
        let run = Operation::begin("dlisp.run", tracer.as_ref(), &Context::new());
        let duration = metrics.as_ref().map(|m| {
            m.meter(SCOPE)
                .f64_histogram("dlisp.operation.duration")
                .with_unit("s")
                .build()
        });
        Self {
            traces,
            metrics,
            logs,
            tracer,
            duration,
            run,
            exit_code: OnceLock::new(),
        }
    }

    fn end_run(&self, code: i32) {
        let failed = code != 0;
        self.run
            .context
            .span()
            .set_attribute(KeyValue::new("process.exit.code", code as i64));
        if let Some(logs) = &self.logs {
            let logger = logs.logger(SCOPE);
            let mut event = logger.create_log_record();
            event.set_timestamp(SystemTime::now());
            event.set_event_name("dlisp.run.end");
            event.set_severity_number(if failed {
                Severity::Error
            } else {
                Severity::Info
            });
            event.set_body("dlisp.run.end".into());
            event.add_attribute("process.exit.code", i64::from(code));
            let span = self.run.context.span();
            let sc = span.span_context();
            if sc.is_valid() {
                event.set_trace_context(sc.trace_id(), sc.span_id(), Some(sc.trace_flags()));
            }
            logger.emit(event);
        }
        self.run.end(if failed { "error" } else { "ok" });
    }
}

impl Operation {
    fn begin(name: &'static str, tracer: Option<&SdkTracer>, parent: &Context) -> Self {
        let mut context = Context::new();
        if let Some(tracer) = tracer {
            context = context.with_span(tracer.start_with_context(name, parent));
        }
        Self {
            name,
            context,
            started: Instant::now(),
            failed: AtomicBool::new(false),
        }
    }

    pub(crate) fn worker(name: &'static str, parent: Option<&Self>) -> Option<Arc<Self>> {
        let session = SESSION.get()?;
        if session.exit_code.get().is_some()
            || session.tracer.is_none() && session.duration.is_none()
        {
            return None;
        }
        Some(Arc::new(Self::begin(
            name,
            session.tracer.as_ref(),
            &parent.unwrap_or(&session.run).context,
        )))
    }

    pub(crate) fn mark_failed(&self) {
        self.failed.store(true, Ordering::Relaxed);
    }

    pub(crate) fn end(&self, outcome: &'static str) {
        let outcome = if self.failed.load(Ordering::Relaxed) {
            "error"
        } else {
            outcome
        };
        let result = KeyValue::new("dlisp.outcome", outcome);
        let span = self.context.span();
        if outcome == "error" {
            span.set_status(Status::error("execution failed"));
        }
        span.set_attribute(result.clone());
        span.end();
        if let Some(duration) = SESSION.get().and_then(|s| s.duration.as_ref()) {
            duration.record(
                self.started.elapsed().as_secs_f64(),
                &[KeyValue::new("dlisp.operation", self.name), result],
            );
        }
    }
}

/// Called once before evaluating a script. An absent endpoint never sends
/// anything, even to the SDK's default localhost collector.
pub fn start(mode: &'static str) {
    if env::var("OTEL_SDK_DISABLED").is_ok_and(|s| s.eq_ignore_ascii_case("true"))
        || !["TRACES", "METRICS", "LOGS"]
            .into_iter()
            .any(|s| endpoint(s).is_some())
    {
        return;
    }
    if let Ok(worker) = thread::Builder::new().spawn(move || Session::new(mode))
        && let Ok(session) = worker.join()
    {
        let _ = SESSION.set(session);
    }
}

/// Normal completion, after the runtime has drained its blocking workers.
pub fn finish(code: i32) {
    flush_until(code, Instant::now() + FLUSH_BUDGET);
}

/// A forced exit can race a different thread still running user code.
/// Share the existing short diagnostic budget and preserve the first code.
pub(crate) fn flush_until(code: i32, deadline: Instant) -> i32 {
    let Some(session) = SESSION.get() else {
        return code;
    };
    if session.exit_code.set(code).is_err() {
        return *session.exit_code.get().unwrap();
    }
    session.end_run(code);
    let (tx, rx) = mpsc::channel::<()>();
    fn flush(tx: &mpsc::Sender<()>, shutdown: impl FnOnce() + Send + 'static) {
        let guard = tx.clone();
        let _ = thread::Builder::new().spawn(move || {
            shutdown();
            drop(guard);
        });
    }
    if let Some(p) = &session.traces {
        flush(&tx, || {
            let _ = p.shutdown();
        });
    }
    if let Some(p) = &session.metrics {
        flush(&tx, || {
            let _ = p.shutdown();
        });
    }
    if let Some(p) = &session.logs {
        flush(&tx, || {
            let _ = p.shutdown();
        });
    }
    drop(tx);
    let _ = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    code
}
