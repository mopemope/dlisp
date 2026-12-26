//! One transport for evaluator and compiled requests. Only owned Rust data
//! crosses to the I/O driver. Lisp values stay on the caller's thread.
use crate::errors::{gc_string, raise_message};
use crate::http_cancel::{self, NativeLoop};
use crate::value::{DlispValue, ValueType};
use http::{HeaderName, HeaderValue, Method, header};
use reqwest::{Certificate, Client, Identity, Url};
use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::sync::Mutex;
use std::time::Duration;

pub const INVALID: &str = "http-fetch: invalid-input";
const TLS: &str = "http-fetch: tls";
const TIMEOUT: &str = "http-fetch: timeout";
const TRANSPORT: &str = "http-fetch: transport";
const TOO_LARGE: &str = "http-fetch: body-too-large";

pub enum OptionValue<'a> {
    Integer(i64),
    Text(&'a str),
    Bytes(Vec<u8>),
    Headers(Vec<(&'a str, &'a str)>),
}

pub struct Response {
    pub status: i64,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

pub struct Request {
    request: reqwest::Request,
    key: ClientKey,
    timeout: Duration,
    max_bytes: usize,
}

// Pool by origin as well as TLS policy. Otherwise a fixed number of clients
// could still cache an unbounded number of idle connections to unique hosts.
#[derive(PartialEq)]
struct ClientKey {
    origin: String,
    connect: Duration,
    ca: Option<String>,
    identity: Option<String>,
}

static CLIENTS: Mutex<VecDeque<(ClientKey, Client)>> = Mutex::new(VecDeque::new());

impl ClientKey {
    async fn client(self) -> Result<Client, String> {
        if let Some((_, client)) = CLIENTS.lock().unwrap().iter().find(|(key, _)| *key == self) {
            return Ok(client.clone());
        }

        // Platform trust store access and PEM parsing may block.
        tokio::task::spawn_blocking(move || {
            let mut builder = Client::builder()
                .connect_timeout(self.connect)
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .pool_max_idle_per_host(4);
            if let Some(ca) = &self.ca {
                let certs = Certificate::from_pem_bundle(ca.as_bytes()).map_err(|_| TLS)?;
                if certs.is_empty() {
                    return Err(TLS.to_string());
                }
                builder = builder.tls_certs_only(certs);
            }
            if let Some(pem) = &self.identity {
                builder = builder.identity(Identity::from_pem(pem.as_bytes()).map_err(|_| TLS)?);
            }
            let client = builder.build().map_err(|_| TLS)?;
            let mut cache = CLIENTS.lock().unwrap();
            if let Some((_, existing)) = cache.iter().find(|(key, _)| *key == self) {
                return Ok(existing.clone());
            }
            if cache.len() == 8 {
                cache.pop_front();
            }
            cache.push_back((self, client.clone()));
            Ok(client)
        })
        .await
        .map_err(|_| TRANSPORT)?
    }
}

// Don't include request URLs, user credentials or PEMs in Lisp errors.
fn classify(error: reqwest::Error) -> String {
    if error.is_timeout() {
        return TIMEOUT.into();
    }
    let mut source = error.source();
    while let Some(cause) = source {
        if cause.is::<rustls::Error>() {
            return TLS.into();
        }
        // hyper-rustls wraps the handshake error in nested io::Errors.
        // io::Error::source skips the inner error itself.
        source = match cause
            .downcast_ref::<std::io::Error>()
            .and_then(|io| io.get_ref())
        {
            Some(inner) => Some(inner),
            None => cause.source(),
        };
    }
    if error.is_connect() {
        "http-fetch: connect".into()
    } else {
        TRANSPORT.into()
    }
}

impl Request {
    pub fn new(url: &str) -> Result<Self, String> {
        let url = Url::parse(url).map_err(|_| INVALID)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(INVALID.into());
        }
        Ok(Self {
            key: ClientKey {
                origin: url.origin().ascii_serialization(),
                connect: Duration::from_secs(5),
                ca: None,
                identity: None,
            },
            request: reqwest::Request::new(Method::GET, url),
            timeout: Duration::from_secs(30),
            max_bytes: 1024 * 1024,
        })
    }

    pub fn set(&mut self, key: &str, value: OptionValue<'_>) -> Result<(), String> {
        use OptionValue::*;
        match (key, value) {
            ("method", Text(method)) => {
                *self.request.method_mut() =
                    Method::from_bytes(method.as_bytes()).map_err(|_| INVALID)?;
            }
            ("headers", Headers(headers)) => {
                for (name, text) in headers {
                    let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| INVALID)?;
                    // The transport owns message framing.
                    if matches!(name, header::CONTENT_LENGTH | header::TRANSFER_ENCODING) {
                        return Err(INVALID.into());
                    }
                    let value = HeaderValue::from_str(text).map_err(|_| INVALID)?;
                    if self
                        .request
                        .headers_mut()
                        .try_insert(name, value)
                        .map_err(|_| INVALID)?
                        .is_some()
                    {
                        return Err(INVALID.into());
                    }
                }
            }
            ("body", Text(text)) => *self.request.body_mut() = Some(text.to_owned().into()),
            ("body", Bytes(data)) => *self.request.body_mut() = Some(data.into()),
            ("timeout-ms", Integer(n @ 1..=86_400_000)) => {
                self.timeout = Duration::from_millis(n as u64)
            }
            ("connect-timeout-ms", Integer(n @ 1..=86_400_000)) => {
                self.key.connect = Duration::from_millis(n as u64)
            }
            ("max-bytes", Integer(n)) => {
                self.max_bytes = usize::try_from(n).map_err(|_| INVALID)?
            }
            ("ca-pem", Text(ca)) if self.request.url().scheme() == "https" => {
                self.key.ca = Some(ca.into())
            }
            ("identity-pem", Text(pem)) if self.request.url().scheme() == "https" => {
                self.key.identity = Some(pem.into())
            }
            _ => return Err(INVALID.into()),
        }
        Ok(())
    }

    async fn execute(mut self) -> Result<Response, String> {
        // An empty body may be sent as end-of-stream with no HTTP/1.1
        // framing. The bundled server requires explicit length on POST.
        if self.request.method() == Method::POST
            && self
                .request
                .body()
                .is_none_or(|b| b.as_bytes() == Some(&[]))
        {
            self.request
                .headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        }
        let client = self.key.client().await?;
        let mut response = client.execute(self.request).await.map_err(classify)?;
        if response
            .content_length()
            .is_some_and(|size| size > self.max_bytes as u64)
        {
            return Err(TOO_LARGE.into());
        }
        let status = response.status().as_u16().into();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.to_string(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(classify)? {
            if chunk.len() > self.max_bytes - body.len() {
                return Err(TOO_LARGE.into());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Response {
            status,
            headers,
            body,
        })
    }

    pub async fn send(self) -> Result<Response, String> {
        http_cancel::check()?;
        let driver = crate::http2::DRIVER.as_ref().map_err(|_| TRANSPORT)?;
        // Keep pooled connections on a long-lived runtime even when a JIT
        // call has blocked the evaluator's current-thread executor. Dropping
        // this JoinSet cancels the transport if the evaluator future is lost.
        let mut task = tokio::task::JoinSet::new();
        task.spawn_on(
            async move {
                tokio::time::timeout(self.timeout, self.execute())
                    .await
                    .map_err(|_| TIMEOUT)?
            },
            driver.handle(),
        );
        tokio::select! {
            biased;
            message = http_cancel::cancelled(http_cancel::current()) => Err(message.into()),
            output = task.join_next() => output.ok_or(TRANSPORT)?.map_err(|_| TRANSPORT)?,
        }
    }
}

unsafe fn text(value: Option<&DlispValue>, kind: ValueType) -> Result<&str, String> {
    unsafe {
        let value = value
            .filter(|v| v.type_ == kind && !v.payload.str_val.is_null())
            .ok_or(INVALID)?;
        crate::json::runtime_string(value).map_err(|_| INVALID.into())
    }
}

unsafe fn parse(args: &[*mut DlispValue]) -> Result<Request, String> {
    let [url, options] = args else {
        return Err(INVALID.into());
    };
    unsafe {
        let mut request = Request::new(text(url.as_ref(), ValueType::String)?)?;
        let options = options
            .as_ref()
            .filter(|v| v.type_ == ValueType::Map)
            .ok_or(INVALID)?;
        for (key, value) in crate::maps::map_entries(options.payload.map_val) {
            let name = text(key.as_ref(), ValueType::Keyword)?;
            let arg = value.as_ref().ok_or(INVALID)?;
            let option = match arg.type_ {
                ValueType::Int => OptionValue::Integer(arg.payload.int_val),
                ValueType::String => OptionValue::Text(text(value.as_ref(), ValueType::String)?),
                ValueType::Vector => {
                    let vector = arg.payload.vector_val.as_ref().ok_or(INVALID)?;
                    let mut ticks = NativeLoop::default();
                    let mut bytes = Vec::with_capacity(vector.len);
                    for i in 0..vector.len {
                        ticks.step()?;
                        let item = vector
                            .data
                            .get(i)
                            .as_ref()
                            .filter(|v| v.type_ == ValueType::Int)
                            .ok_or(INVALID)?;
                        bytes.push(u8::try_from(item.payload.int_val).map_err(|_| INVALID)?);
                    }
                    OptionValue::Bytes(bytes)
                }
                ValueType::Map => OptionValue::Headers(
                    crate::maps::map_entries(arg.payload.map_val)
                        .map(|(key, val)| {
                            Ok::<_, String>((
                                text(key.as_ref(), ValueType::String)?,
                                text(val.as_ref(), ValueType::String)?,
                            ))
                        })
                        .collect::<Result<_, _>>()?,
                ),
                _ => return Err(INVALID.into()),
            };
            request.set(name, option)?;
        }
        Ok(request)
    }
}

unsafe fn output(response: Response) -> Result<*mut DlispValue, String> {
    unsafe {
        let headers = crate::dlisp_make_map();
        for (key, value) in response.headers {
            crate::maps::insert(
                (*headers).payload.map_val,
                gc_string(&key),
                gc_string(&value),
            );
        }
        let body = crate::dlisp_make_vector(response.body.len());
        let mut ticks = NativeLoop::default();
        for byte in response.body {
            ticks.step()?;
            crate::dlisp_vector_push(body, crate::dlisp_make_int(byte.into()));
        }
        let result = crate::dlisp_make_map();
        for (key, value) in [
            (c"status", crate::dlisp_make_int(response.status)),
            (c"headers", headers),
            (c"body", body),
        ] {
            let keyword = crate::dlisp_make_keyword(key.as_ptr().cast_mut());
            crate::maps::insert((*result).payload.map_val, keyword, value);
        }
        Ok(result)
    }
}

/// # Safety
/// Arguments must be null or valid, rooted runtime values for this call.
pub unsafe fn fetch(args: &[*mut DlispValue]) -> *mut DlispValue {
    let run = || unsafe {
        let request = parse(args)?;
        let _guard = crate::http2::DRIVER
            .as_ref()
            .map_err(|_| TRANSPORT)?
            .enter();
        output(futures::executor::block_on(request.send())?)
    };
    run().unwrap_or_else(|error| raise_message(&error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_server::Server;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn cancelling_a_caller_releases_a_stalled_http_connection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let request = Request::new(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let (guard, stream) = tokio::sync::watch::channel(Server::new());
        let scope = http_cancel::Request::new(http_cancel::Source::Stream(stream));
        let caller = http_cancel::task_scope(async {
            http_cancel::enter(-99, -99, scope);
            let result = request.send().await;
            http_cancel::leave(-99);
            assert!(matches!(result, Err(error) if error == http_cancel::CANCELLED));
        });
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut first = [0; 3];
            socket.read_exact(&mut first).await.unwrap();
            assert_eq!(&first, b"GET");
            drop(guard);
            socket.read_to_end(&mut Vec::new()).await.unwrap();
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(caller, server);
        })
        .await
        .unwrap();
    }
}
