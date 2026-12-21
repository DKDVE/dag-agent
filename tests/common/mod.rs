//! Test doubles shared by the integration tests of items 02 and 03.
//!
//! Two doubles stand in for a provider. [`MockServer`] is a small HTTP server
//! on a real socket, used in real time to count requests and see where they
//! went, also by the binary. [`FakeTransport`] replaces rig's transport
//! in-process and is used under a paused clock for every test that measures
//! time; it routes requests by URL, so one transport can stand in for several
//! providers.

// Each test crate uses only some of these helpers.
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rig::http_client::{
    self, Bytes, HeaderMap, HeaderValue, HttpClientExt, LazyBody, MultipartForm,
    Request as HttpRequest, Response, StatusCode, StreamingResponse,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

use dag_agent::nodes::{Jitter, RetryEvent, RetryObserver};

/// What the mock server does with one request.
#[derive(Debug, Clone)]
pub enum Reply {
    /// A successful chat completion whose message is this text.
    Ok(String),
    /// A chat completion that asks for these tool calls, each a tool name
    /// and its arguments as JSON text.
    Tools(Vec<(String, String)>),
    /// A failure with this status, headers and body.
    Status(u16, Vec<(&'static str, String)>, String),
}

impl Reply {
    pub fn ok(text: &str) -> Self {
        Self::Ok(text.to_owned())
    }

    pub fn status(code: u16) -> Self {
        Self::Status(code, vec![], String::new())
    }

    /// Asks for one call of `tool` per input, all in one reply.
    pub fn tools(tool: &str, inputs: &[&str]) -> Self {
        let arguments = |input| serde_json::json!({ "input": input }).to_string();
        Self::Tools(
            inputs
                .iter()
                .map(|input| (tool.to_owned(), arguments(input)))
                .collect(),
        )
    }
}

/// Returns the body of a chat completion that asks for `calls`.
fn tool_call_completion(calls: &[(String, String)]) -> String {
    let calls: Vec<_> = calls
        .iter()
        .enumerate()
        .map(|(i, (name, arguments))| {
            serde_json::json!({
                "id": format!("call_{i}"),
                "type": "function",
                "function": { "name": name, "arguments": arguments }
            })
        })
        .collect();
    serde_json::json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "created": 0,
        "model": "auto",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": null, "tool_calls": calls },
            "finish_reason": "tool_calls"
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    })
    .to_string()
}

/// Returns the body of a chat completion whose message is `text`.
pub fn completion(text: &str) -> String {
    serde_json::json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "created": 0,
        "model": "auto",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": text },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    })
    .to_string()
}

/// One request the mock server received.
#[derive(Debug, Clone)]
pub struct Request {
    pub path: String,
    pub authorization: Option<String>,
    /// The request body, parsed as JSON (`null` if it is not JSON).
    pub body: serde_json::Value,
}

impl Request {
    /// The `model` field of the request body, if any.
    pub fn model(&self) -> Option<&str> {
        self.body.get("model").and_then(|model| model.as_str())
    }
}

/// An HTTP/1.1 server that answers from a script and records every request.
///
/// Each reply closes its connection, so a client never reuses a socket the
/// server has closed, which would look like a spurious retry. Once the script
/// is used up, its last reply is repeated.
pub struct MockServer {
    pub url: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl MockServer {
    pub async fn start(script: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let script = Arc::new(Mutex::new(VecDeque::from(script)));
        let recorded = Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (script, recorded) = (Arc::clone(&script), Arc::clone(&recorded));
                tokio::spawn(serve(stream, script, recorded));
            }
        });
        Self { url, requests }
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

pub async fn serve(
    stream: TcpStream,
    script: Arc<Mutex<VecDeque<Reply>>>,
    recorded: Arc<Mutex<Vec<Request>>>,
) {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
    let mut headers = HashMap::new();
    loop {
        line.clear();
        if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    if stream.read_exact(&mut body).await.is_err() {
        return;
    }
    let reply = {
        let mut script = script.lock().unwrap();
        recorded.lock().unwrap().push(Request {
            path,
            authorization: headers.get("authorization").cloned(),
            body: serde_json::from_slice(&body).unwrap_or_default(),
        });
        if script.len() > 1 {
            script.pop_front()
        } else {
            script.front().cloned()
        }
    };
    let (code, extra, body) = match reply.unwrap_or(Reply::status(500)) {
        Reply::Ok(text) => (200, vec![], completion(&text)),
        Reply::Tools(calls) => (200, vec![], tool_call_completion(&calls)),
        Reply::Status(code, extra, body) => (code, extra, body),
    };
    let mut response = format!(
        "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in extra {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    response.push_str(&body);
    let mut stream = stream.into_inner();
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// No environment variable is set.
pub fn no_env(_: &str) -> Result<String, std::env::VarError> {
    Err(std::env::VarError::NotPresent)
}

/// What the fake transport does with one request.
#[derive(Debug, Clone)]
pub enum Fake {
    /// After the delay, a successful chat completion with this text.
    Ok(Duration, String),
    /// After the delay, a failure with this status and headers, and this body.
    Status(
        Duration,
        u16,
        Vec<(&'static str, &'static str)>,
        &'static str,
    ),
    /// At once, the error rig's reqwest transport gives for a refused
    /// connection.
    Refused,
    /// Never answers.
    Hang,
}

pub fn fail(status: u16) -> Fake {
    Fake::Status(Duration::ZERO, status, vec![], "")
}

/// One endpoint of the fake transport: the requests whose URL starts with
/// `prefix`, its script and what it received.
#[derive(Default)]
struct Route {
    prefix: String,
    script: Mutex<VecDeque<Fake>>,
    /// When each request was sent, and its body parsed as JSON.
    received: Mutex<Vec<(Instant, serde_json::Value)>>,
}

/// A rig transport that answers from a script, as rig's reqwest transport
/// would, and records when each request was sent and its body.
///
/// It has one route per endpoint, chosen by the first route whose prefix
/// starts the request's URL; [`new`](Self::new) makes a single route for
/// every URL. Once a route's script is used up, its last step is repeated.
#[derive(Clone, Default)]
pub struct FakeTransport {
    routes: Arc<Vec<Route>>,
    /// When each request was sent, over all routes.
    sent: Arc<Mutex<Vec<Instant>>>,
}

impl FakeTransport {
    /// A transport that answers every URL from `script`.
    pub fn new(script: Vec<Fake>) -> Self {
        Self::routed(vec![("", script)])
    }

    /// A transport with one script per URL prefix, e.g.
    /// `("http://a/v1", …)`. A request no prefix matches is refused.
    pub fn routed(routes: Vec<(&str, Vec<Fake>)>) -> Self {
        let routes = routes
            .into_iter()
            .map(|(prefix, script)| Route {
                prefix: prefix.to_owned(),
                script: Mutex::new(script.into()),
                received: Mutex::default(),
            })
            .collect();
        Self {
            routes: Arc::new(routes),
            sent: Arc::default(),
        }
    }

    /// When each request was sent, over all routes.
    pub fn sent(&self) -> Vec<Instant> {
        self.sent.lock().unwrap().clone()
    }

    fn route(&self, prefix: &str) -> &Route {
        self.routes
            .iter()
            .find(|route| route.prefix == prefix)
            .unwrap_or_else(|| panic!("no route {prefix}"))
    }

    /// When each request to the route `prefix` was sent.
    pub fn sent_to(&self, prefix: &str) -> Vec<Instant> {
        let received = self.route(prefix).received.lock().unwrap();
        received.iter().map(|(at, _)| *at).collect()
    }

    /// The `model` field of each request to the route `prefix`.
    pub fn models_sent_to(&self, prefix: &str) -> Vec<String> {
        let received = self.route(prefix).received.lock().unwrap();
        received
            .iter()
            .map(|(_, body)| {
                body.get("model")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_owned()
            })
            .collect()
    }
}

pub fn unsupported() -> http_client::Error {
    http_client::Error::permanent("not supported by the fake transport")
}

impl HttpClientExt for FakeTransport {
    fn send(
        &self,
        request: HttpRequest<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let now = Instant::now();
        self.sent.lock().unwrap().push(now);
        let url = request.uri().to_string();
        let step = self
            .routes
            .iter()
            .find(|route| url.starts_with(&route.prefix))
            .and_then(|route| {
                let body = serde_json::from_slice(request.body()).unwrap_or_default();
                route.received.lock().unwrap().push((now, body));
                let mut script = route.script.lock().unwrap();
                if script.len() > 1 {
                    script.pop_front()
                } else {
                    script.front().cloned()
                }
            });
        async move {
            match step.unwrap_or(Fake::Refused) {
                Fake::Ok(delay, text) => {
                    tokio::time::sleep(delay).await;
                    let body = Bytes::from(completion(&text));
                    let body: LazyBody = Box::pin(async move { Ok(body) });
                    Ok(Response::builder()
                        .status(200)
                        .header("content-type", "application/json")
                        .body(body)
                        .unwrap())
                }
                Fake::Status(delay, status, headers, body) => {
                    tokio::time::sleep(delay).await;
                    let mut map = HeaderMap::new();
                    map.insert("content-type", HeaderValue::from_static("application/json"));
                    for (name, value) in headers {
                        map.insert(name, HeaderValue::from_static(value));
                    }
                    let status = StatusCode::from_u16(status).unwrap();
                    Err(http_client::Error::non_success_with_details(
                        status,
                        map,
                        body.into(),
                    ))
                }
                Fake::Refused => Err(http_client::Error::transient("connection refused")),
                Fake::Hang => std::future::pending().await,
            }
        }
    }

    fn send_multipart(
        &self,
        _request: HttpRequest<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        std::future::ready(Err(unsupported()))
    }

    fn send_streaming(
        &self,
        _request: HttpRequest<Bytes>,
    ) -> impl Future<Output = http_client::Result<StreamingResponse>> + Send {
        std::future::ready(Err(unsupported()))
    }
}

/// Always waits zero.
pub struct Zero;

impl Jitter for Zero {
    fn pick(&self, _bound: Duration) -> Duration {
        Duration::ZERO
    }
}

/// Always waits the whole bound.
pub struct Full;

impl Jitter for Full {
    fn pick(&self, bound: Duration) -> Duration {
        bound
    }
}

/// Records every retry.
#[derive(Default)]
pub struct Events(pub Mutex<Vec<RetryEvent>>);

impl RetryObserver for Events {
    fn on_retry(&self, event: &RetryEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
}

/// Asserts `actual` is within 1 ms after `expected`: tokio's timer rounds
/// deadlines up to whole milliseconds.
pub fn assert_near(actual: Duration, expected: Duration) {
    assert!(
        actual >= expected && actual <= expected + Duration::from_millis(1),
        "{actual:?} is not {expected:?}"
    );
}

pub fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

pub fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}
