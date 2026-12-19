//! Tests of item 02: configurable provider, API key variables, retries and
//! backoff.
//!
//! Two test doubles stand in for the provider. [`MockServer`] is a small HTTP
//! server on a real socket, used in real time to count requests and see where
//! they went, also by the binary. [`FakeTransport`] replaces rig's transport
//! in-process and is used under a paused clock for every test that measures
//! time.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rig::http_client::{
    self, Bytes, DynHttpClient, HeaderMap, HeaderValue, HttpClientExt, LazyBody, MultipartForm,
    Request as HttpRequest, Response, StatusCode, StreamingResponse,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

use dag_agent::config::{AgentSpec, NodeBudget, NodeSpec, ProviderSpec};
use dag_agent::engine::{self, EngineError, NodeError, NodeExecutor, NodeOutput};
use dag_agent::nodes::{
    Jitter, Provider, RetryEvent, RetryObserver, RigNodeExecutor, DEFAULT_BASE_URL,
};
use dag_agent::state::RunContext;

const PIPELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/pipeline.toml");

/// What the mock server does with one request.
#[derive(Debug, Clone)]
enum Reply {
    /// A successful chat completion whose message is this text.
    Ok(String),
    /// A failure with this status, headers and body.
    Status(u16, Vec<(&'static str, String)>, String),
}

impl Reply {
    fn ok(text: &str) -> Self {
        Self::Ok(text.to_owned())
    }

    fn status(code: u16) -> Self {
        Self::Status(code, vec![], String::new())
    }
}

/// Returns the body of a chat completion whose message is `text`.
fn completion(text: &str) -> String {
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
struct Request {
    path: String,
    authorization: Option<String>,
}

/// An HTTP/1.1 server that answers from a script and records every request.
///
/// Each reply closes its connection, so a client never reuses a socket the
/// server has closed, which would look like a spurious retry. Once the script
/// is used up, its last reply is repeated.
struct MockServer {
    url: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl MockServer {
    async fn start(script: Vec<Reply>) -> Self {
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

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

async fn serve(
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
        });
        if script.len() > 1 {
            script.pop_front()
        } else {
            script.front().cloned()
        }
    };
    let (code, extra, body) = match reply.unwrap_or(Reply::status(500)) {
        Reply::Ok(text) => (200, vec![], completion(&text)),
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

/// A node of `pipeline.toml`'s shape with the default budget.
fn node(id: &str) -> NodeSpec {
    NodeSpec {
        id: id.into(),
        agent: AgentSpec {
            model: "openai:auto".into(),
            preamble: "p".into(),
            tools: vec![],
            providers: vec![],
            model_overrides: Default::default(),
        },
        inputs: vec![],
        budget: NodeBudget::default(),
    }
}

/// No environment variable is set.
fn no_env(_: &str) -> Result<String, std::env::VarError> {
    Err(std::env::VarError::NotPresent)
}

/// An executor for `spec` with base URL `url` and a key given in code.
fn executor(url: &str, spec: ProviderSpec) -> RigNodeExecutor {
    let spec = ProviderSpec {
        base_url: Some(url.into()),
        ..spec
    };
    RigNodeExecutor::with_provider(
        Provider::from_config(Some(&spec), &no_env).with_api_key("test-key"),
    )
}

/// Runs the binary in `dir` with `args`, with none of dag-agent's variables
/// set except `env`.
async fn run_binary(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dag-agent"));
    command
        .args(args)
        .current_dir(dir)
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL")
        .env_remove("MY_KEY");
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().await.unwrap()
}

/// Writes `pipeline.toml` with `section` appended to `dir` and returns its path.
fn pipeline_with(dir: &Path, section: &str) -> PathBuf {
    let path = dir.join("pipeline.toml");
    let text = std::fs::read_to_string(PIPELINE).unwrap();
    std::fs::write(&path, format!("{text}\n{section}")).unwrap();
    path
}

fn provider_section(url: &str, extra: &str) -> String {
    format!("[provider]\nbase_url = \"{url}\"\nbackoff_base_ms = 1\nbackoff_max_ms = 1\n{extra}")
}

/// Runs `pipeline.toml` with `section` live, caching into the temp dir.
async fn run_pipeline(dir: &Path, section: &str, flags: &[&str], env: &[(&str, &str)]) -> Output {
    let config = pipeline_with(dir, section);
    let config = config.to_str().unwrap();
    let mut args = vec!["--config", config, "--cache", "run.jsonl"];
    args.extend_from_slice(flags);
    run_binary(dir, &args, env).await
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

// AC1 — endpoint

#[tokio::test]
async fn endpoint_from_toml() {
    let mock = MockServer::start(vec![Reply::ok("x")]).await;
    let dir = tempfile::tempdir().unwrap();
    let output = run_pipeline(
        dir.path(),
        &provider_section(&mock.url, ""),
        &[],
        &[("DAG_AGENT_API_KEY", "k")],
    )
    .await;
    assert!(output.status.success(), "{}", stderr(&output));
    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests.iter().all(|r| r.path == "/v1/chat/completions"),
        "{requests:?}"
    );
}

#[tokio::test]
async fn env_overrides_toml_endpoint() {
    let (a, b) = (
        MockServer::start(vec![Reply::ok("a")]).await,
        MockServer::start(vec![Reply::ok("b")]).await,
    );
    let dir = tempfile::tempdir().unwrap();
    let output = run_pipeline(
        dir.path(),
        &provider_section(&a.url, ""),
        &[],
        &[("DAG_AGENT_API_KEY", "k"), ("DAG_AGENT_BASE_URL", &b.url)],
    )
    .await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!((a.count(), b.count()), (0, 3));
}

#[tokio::test]
async fn invalid_env_endpoint_fails_before_run() {
    let mock = MockServer::start(vec![Reply::ok("x")]).await;
    let dir = tempfile::tempdir().unwrap();
    let output = run_pipeline(
        dir.path(),
        &provider_section(&mock.url, ""),
        &[],
        &[
            ("DAG_AGENT_API_KEY", "k"),
            ("DAG_AGENT_BASE_URL", "localhost:3001/v1"),
        ],
    )
    .await;
    let message = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{message}");
    assert!(
        message.contains(
            "provider `default`: DAG_AGENT_BASE_URL must start with http:// or https://, got `localhost:3001/v1`"
        ),
        "{message}"
    );
    // Refused by `main` before the run, not by a node during it.
    assert!(message.contains("invalid provider settings"), "{message}");
    assert!(!message.contains("node `"), "{message}");
    assert!(!message.contains("pipeline run failed"), "{message}");
    assert_eq!(mock.count(), 0);
    assert!(!dir.path().join("run.jsonl").exists());

    // A replay whose cache holds every response needs no endpoint.
    std::fs::copy(BASELINE, dir.path().join("full.jsonl")).unwrap();
    let config = pipeline_with(dir.path(), "");
    let replay = run_binary(
        dir.path(),
        &[
            "--config",
            config.to_str().unwrap(),
            "--replay",
            "--cache",
            "full.jsonl",
        ],
        &[("DAG_AGENT_BASE_URL", "localhost:3001/v1")],
    )
    .await;
    assert!(replay.status.success(), "{}", stderr(&replay));

    let output = run_binary(
        dir.path(),
        &["plan", "write a haiku", "--dry-run"],
        &[
            ("DAG_AGENT_API_KEY", "k"),
            ("DAG_AGENT_BASE_URL", "ftp://x"),
        ],
    )
    .await;
    let message = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{message}");
    assert!(message.contains("invalid provider settings"), "{message}");
    assert!(
        message.contains("DAG_AGENT_BASE_URL must start with"),
        "{message}"
    );
    assert!(
        !message.contains("could not generate a pipeline"),
        "{message}"
    );
}

/// Variable through which [`defaults_share_endpoint_resolution`] hands the
/// expected endpoint to its child process.
const CHILD_ENDPOINT: &str = "DAG_AGENT_TEST_CHILD_ENDPOINT";

/// Both defaults honour `DAG_AGENT_BASE_URL` through the same resolution. The
/// variable is set only in a child process running
/// [`defaults_agree_in_child`], so no test here changes the environment.
#[test]
fn defaults_share_endpoint_resolution() {
    let url = "http://env.example/v1";
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "defaults_agree_in_child",
            "--ignored",
            "--nocapture",
        ])
        .env("DAG_AGENT_BASE_URL", url)
        .env(CHILD_ENDPOINT, url)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}{}", stderr(&output));
    assert!(stdout.contains("1 passed"), "{stdout}");
}

/// Run by [`defaults_share_endpoint_resolution`] with `DAG_AGENT_BASE_URL` set.
#[test]
#[ignore = "run in a child process by defaults_share_endpoint_resolution"]
fn defaults_agree_in_child() {
    let expected = std::env::var(CHILD_ENDPOINT).expect("run by the parent test");
    assert_eq!(Provider::default().base_url(), expected);
    assert_eq!(RigNodeExecutor::default().provider().base_url(), expected);
    assert_eq!(RigNodeExecutor::new().provider().base_url(), expected);
}

/// Checks the resolution only: a real request to port 3001 could reach a
/// developer's own endpoint.
#[test]
fn default_endpoint_is_unchanged() {
    assert_eq!(DEFAULT_BASE_URL, "http://localhost:3001/v1");
    assert_eq!(
        Provider::from_config(None, &no_env).base_url(),
        "http://localhost:3001/v1"
    );
}

// AC2 — API key

#[tokio::test]
async fn api_key_from_env() {
    let mock = MockServer::start(vec![Reply::ok("x")]).await;
    let dir = tempfile::tempdir().unwrap();
    let output = run_pipeline(
        dir.path(),
        &provider_section(&mock.url, ""),
        &[],
        &[("DAG_AGENT_API_KEY", "k1"), ("FREELLMAPI_API_KEY", "old")],
    )
    .await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!stderr(&output).contains("deprecated"));

    let custom = MockServer::start(vec![Reply::ok("x")]).await;
    let dir = tempfile::tempdir().unwrap();
    let output = run_pipeline(
        dir.path(),
        &provider_section(&custom.url, "api_key_env = \"MY_KEY\"\n"),
        &[],
        &[("MY_KEY", "k2"), ("DAG_AGENT_API_KEY", "k1")],
    )
    .await;
    assert!(output.status.success(), "{}", stderr(&output));

    let keys = |mock: &MockServer| -> Vec<Option<String>> {
        mock.requests()
            .into_iter()
            .map(|r| r.authorization)
            .collect()
    };
    assert_eq!(keys(&mock), vec![Some("Bearer k1".to_owned()); 3]);
    assert_eq!(keys(&custom), vec![Some("Bearer k2".to_owned()); 3]);
}

#[tokio::test]
async fn legacy_key_warns_once() {
    let mock = MockServer::start(vec![Reply::ok("x")]).await;
    let dir = tempfile::tempdir().unwrap();
    let output = run_pipeline(
        dir.path(),
        &provider_section(&mock.url, ""),
        &[],
        &[("FREELLMAPI_API_KEY", "old")],
    )
    .await;
    let stderr = stderr(&output);
    assert!(output.status.success(), "{stderr}");
    let keys: Vec<_> = mock
        .requests()
        .into_iter()
        .map(|r| r.authorization)
        .collect();
    assert_eq!(keys, vec![Some("Bearer old".to_owned()); 3]);
    let warnings: Vec<&str> = stderr
        .lines()
        .filter(|l| l.contains("deprecated"))
        .collect();
    assert_eq!(
        warnings,
        ["warning: FREELLMAPI_API_KEY is deprecated; set DAG_AGENT_API_KEY instead"]
    );
}

#[tokio::test]
async fn in_process_executor_uses_configured_endpoint() {
    use dag_agent::engine::NodeExecutor;
    let mock = MockServer::start(vec![Reply::ok("hello")]).await;
    let result = executor(&mock.url, ProviderSpec::default())
        .execute(&node("a"), &HashMap::new(), &RunContext::default())
        .await;
    assert_eq!(result, Ok("hello".into()));
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].authorization.as_deref(),
        Some("Bearer test-key")
    );
}

// AC13 — `plan` endpoint

#[tokio::test]
async fn plan_uses_env_endpoint() {
    let pipeline =
        "[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\ninputs = []\n";
    let mock = MockServer::start(vec![Reply::ok(pipeline)]).await;
    let dir = tempfile::tempdir().unwrap();
    let output = run_binary(
        dir.path(),
        &["plan", "write a haiku", "--dry-run"],
        &[
            ("DAG_AGENT_API_KEY", "k"),
            ("DAG_AGENT_BASE_URL", &mock.url),
        ],
    )
    .await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(mock.count(), 1);
    assert!(String::from_utf8_lossy(&output.stdout).contains("id = \"a\""));
}

/// The provider `plan` builds: no pipeline file, no `DAG_AGENT_BASE_URL`.
#[test]
fn plan_uses_default_endpoint() {
    assert_eq!(
        Provider::from_config(None, &no_env).base_url(),
        DEFAULT_BASE_URL
    );
}

// The fake transport and helpers for in-process tests

/// What the fake transport does with one request.
#[derive(Debug, Clone)]
enum Fake {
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

fn fail(status: u16) -> Fake {
    Fake::Status(Duration::ZERO, status, vec![], "")
}

/// A rig transport that answers from a script, as rig's reqwest transport
/// would, and records when each request was sent. Once the script is used up,
/// its last step is repeated.
#[derive(Clone, Default)]
struct FakeTransport {
    script: Arc<Mutex<VecDeque<Fake>>>,
    sent: Arc<Mutex<Vec<Instant>>>,
}

impl FakeTransport {
    fn new(script: Vec<Fake>) -> Self {
        Self {
            script: Arc::new(Mutex::new(script.into())),
            sent: Arc::default(),
        }
    }

    fn sent(&self) -> Vec<Instant> {
        self.sent.lock().unwrap().clone()
    }
}

fn unsupported() -> http_client::Error {
    http_client::Error::permanent("not supported by the fake transport")
}

impl HttpClientExt for FakeTransport {
    fn send(
        &self,
        _request: HttpRequest<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        self.sent.lock().unwrap().push(Instant::now());
        let step = {
            let mut script = self.script.lock().unwrap();
            if script.len() > 1 {
                script.pop_front()
            } else {
                script.front().cloned()
            }
        };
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
struct Zero;

impl Jitter for Zero {
    fn pick(&self, _bound: Duration) -> Duration {
        Duration::ZERO
    }
}

/// Always waits the whole bound.
struct Full;

impl Jitter for Full {
    fn pick(&self, bound: Duration) -> Duration {
        bound
    }
}

/// Records every retry.
#[derive(Default)]
struct Events(Mutex<Vec<RetryEvent>>);

impl RetryObserver for Events {
    fn on_retry(&self, event: &RetryEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
}

/// An executor for `spec` over the fake transport, with a key given in code.
fn fake_executor(
    spec: &ProviderSpec,
    fake: &FakeTransport,
    jitter: Arc<dyn Jitter>,
) -> RigNodeExecutor {
    RigNodeExecutor::with_provider(
        Provider::from_config(Some(spec), &no_env).with_api_key("test-key"),
    )
    .with_jitter(jitter)
    .with_http_client(DynHttpClient::new(fake.clone()))
}

/// What a run of one node through the engine did.
struct Outcome {
    result: Result<Vec<NodeOutput>, EngineError>,
    /// When the run ended, from its start.
    ended: Duration,
    /// When each request was sent, from the start.
    sent: Vec<Duration>,
}

impl Outcome {
    /// The node's own error, failing the test on any other result.
    fn node_error(&self) -> &NodeError {
        match &self.result {
            Err(EngineError::NodeFailed { source, .. }) => source,
            other => panic!("expected NodeFailed, got {other:?}"),
        }
    }

    /// Waits between consecutive requests.
    fn waits(&self) -> Vec<Duration> {
        self.sent.windows(2).map(|w| w[1] - w[0]).collect()
    }
}

/// Runs one node with `timeout_ms` through [`engine::execute`] over the fake
/// transport.
async fn run_fake(
    spec: ProviderSpec,
    timeout_ms: u64,
    jitter: Arc<dyn Jitter>,
    script: Vec<Fake>,
) -> Outcome {
    let fake = FakeTransport::new(script);
    let executor = fake_executor(&spec, &fake, jitter);
    let mut nodes = [node("a")];
    nodes[0].budget.timeout_ms = timeout_ms;
    let start = Instant::now();
    let layers = engine::topological_sort(&nodes).unwrap();
    let result = engine::execute(&layers, &executor, &RunContext::default()).await;
    Outcome {
        result,
        ended: start.elapsed(),
        sent: fake.sent().iter().map(|t| *t - start).collect(),
    }
}

/// Asserts `actual` is within 1 ms after `expected`: tokio's timer rounds
/// deadlines up to whole milliseconds.
fn assert_near(actual: Duration, expected: Duration) {
    assert!(
        actual >= expected && actual <= expected + Duration::from_millis(1),
        "{actual:?} is not {expected:?}"
    );
}

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

/// Runs one node on `executor` directly.
async fn execute(executor: &RigNodeExecutor) -> Result<String, NodeError> {
    executor
        .execute(&node("a"), &HashMap::new(), &RunContext::default())
        .await
}

// Both doubles behave alike

/// A 503 with `Retry-After`, a 401 and a refused connection come out the
/// same through the real socket and the fake transport.
#[tokio::test]
async fn fake_and_mock_agree() {
    let two = ProviderSpec {
        max_attempts: Some(2),
        ..ProviderSpec::default()
    };

    // 503 with `Retry-After: 1`, then 200.
    let mock = MockServer::start(vec![
        Reply::Status(503, vec![("Retry-After", "1".into())], String::new()),
        Reply::ok("x"),
    ])
    .await;
    let fake = FakeTransport::new(vec![
        Fake::Status(Duration::ZERO, 503, vec![("retry-after", "1")], ""),
        Fake::Ok(Duration::ZERO, "x".into()),
    ]);
    let (mock_events, fake_events) = (Arc::new(Events::default()), Arc::new(Events::default()));
    let via_mock =
        execute(&executor(&mock.url, two.clone()).with_retry_observer(mock_events.clone())).await;
    let via_fake = execute(
        &fake_executor(&two, &fake, Arc::new(Zero)).with_retry_observer(fake_events.clone()),
    )
    .await;
    assert_eq!(via_mock, Ok("x".into()));
    assert_eq!(via_fake, via_mock);
    let summary = |events: &Events| -> Vec<(u32, String, Duration)> {
        let events = events.0.lock().unwrap();
        events
            .iter()
            .map(|e| (e.attempt, e.reason.clone(), e.wait))
            .collect()
    };
    assert_eq!(summary(&mock_events), [(2, "HTTP 503".to_owned(), secs(1))]);
    assert_eq!(summary(&fake_events), summary(&mock_events));

    // 401.
    let mock = MockServer::start(vec![Reply::status(401)]).await;
    let fake = FakeTransport::new(vec![fail(401)]);
    let via_mock = execute(&executor(&mock.url, two.clone())).await;
    let via_fake = execute(&fake_executor(&two, &fake, Arc::new(Zero))).await;
    assert!(
        matches!(&via_mock, Err(NodeError::ProviderError(m)) if m.starts_with("default: ")),
        "{via_mock:?}"
    );
    assert_eq!(via_fake, via_mock);
    assert_eq!((mock.count(), fake.sent().len()), (1, 1));

    // A refused connection: a port nothing listens on.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let closed = format!("http://127.0.0.1:{port}/v1");
    let fake = FakeTransport::new(vec![Fake::Refused]);
    let via_socket = execute(&executor(&closed, two.clone()).with_jitter(Arc::new(Zero))).await;
    let via_fake = execute(&fake_executor(&two, &fake, Arc::new(Zero))).await;
    let prefix = "default: 2 attempts failed, last: connection error: ";
    for result in [&via_socket, &via_fake] {
        assert!(
            matches!(result, Err(NodeError::ProviderError(m)) if m.starts_with(prefix)),
            "{result:?}"
        );
    }
}

// AC3 — transient failures are retried

#[tokio::test]
async fn transient_errors_are_retried() {
    for status in [429, 503] {
        let mock = MockServer::start(vec![
            Reply::status(status),
            Reply::status(status),
            Reply::ok("done"),
        ])
        .await;
        let result =
            execute(&executor(&mock.url, ProviderSpec::default()).with_jitter(Arc::new(Zero)))
                .await;
        assert_eq!(result, Ok("done".into()), "{status}");
        assert_eq!(mock.count(), 3, "{status}");
    }
    let fake = FakeTransport::new(vec![Fake::Refused, Fake::Ok(Duration::ZERO, "done".into())]);
    let result = execute(&fake_executor(
        &ProviderSpec::default(),
        &fake,
        Arc::new(Zero),
    ))
    .await;
    assert_eq!(result, Ok("done".into()));
    assert_eq!(fake.sent().len(), 2);
}

// AC4 — permanent failures are not

#[tokio::test]
async fn permanent_errors_are_not_retried() {
    for status in [400, 401] {
        let mock = MockServer::start(vec![Reply::status(status), Reply::ok("never")]).await;
        let result =
            execute(&executor(&mock.url, ProviderSpec::default()).with_jitter(Arc::new(Zero)))
                .await;
        assert!(
            matches!(result, Err(NodeError::ProviderError(_))),
            "{status}: {result:?}"
        );
        assert_eq!(mock.count(), 1, "{status}");
    }
}

// Decision P3 — an exhausted quota is permanent

#[tokio::test]
async fn quota_429_is_not_retried() {
    let body = r#"{"error":{"code":"insufficient_quota","message":"You exceeded your quota."}}"#;
    let mock = MockServer::start(vec![
        Reply::Status(429, vec![], body.into()),
        Reply::ok("never"),
    ])
    .await;
    let result =
        execute(&executor(&mock.url, ProviderSpec::default()).with_jitter(Arc::new(Zero))).await;
    assert!(
        matches!(&result, Err(NodeError::ProviderError(m)) if m.contains("insufficient_quota")),
        "{result:?}"
    );
    assert_eq!(mock.count(), 1);
}

#[tokio::test]
async fn other_429_is_retried() {
    let mock = MockServer::start(vec![
        Reply::Status(
            429,
            vec![],
            r#"{"error":{"code":"rate_limit_exceeded"}}"#.into(),
        ),
        Reply::Status(429, vec![], "slow down".into()),
        Reply::ok("done"),
    ])
    .await;
    let result =
        execute(&executor(&mock.url, ProviderSpec::default()).with_jitter(Arc::new(Zero))).await;
    assert_eq!(result, Ok("done".into()));
    assert_eq!(mock.count(), 3);
}

// AC5 — attempts are limited

#[tokio::test]
async fn retries_stop_at_max_attempts() {
    let mock = MockServer::start(vec![Reply::status(500)]).await;
    let mut spec = node("a");
    spec.budget.timeout_ms = 600_000;
    let result = executor(&mock.url, ProviderSpec::default())
        .with_jitter(Arc::new(Zero))
        .execute(&spec, &HashMap::new(), &RunContext::default())
        .await;
    assert_eq!(mock.count(), 3);
    assert_eq!(
        result,
        Err(NodeError::ProviderError(
            "default: 3 attempts failed, last: HTTP 500".into()
        ))
    );
}

#[tokio::test]
async fn max_attempts_is_configurable() {
    let mock = MockServer::start(vec![Reply::status(500)]).await;
    let spec = ProviderSpec {
        max_attempts: Some(5),
        ..ProviderSpec::default()
    };
    let result = execute(&executor(&mock.url, spec).with_jitter(Arc::new(Zero))).await;
    assert_eq!(mock.count(), 5);
    assert!(
        matches!(&result, Err(NodeError::ProviderError(m)) if m.contains("5 attempts")),
        "{result:?}"
    );
}

// AC6 — backoff

#[tokio::test(start_paused = true)]
async fn backoff_is_bounded() {
    let always_500 = || vec![fail(500)];
    let zero = run_fake(
        ProviderSpec::default(),
        600_000,
        Arc::new(Zero),
        always_500(),
    )
    .await;
    assert_eq!(zero.waits(), [Duration::ZERO, Duration::ZERO]);

    let full = run_fake(
        ProviderSpec::default(),
        600_000,
        Arc::new(Full),
        always_500(),
    )
    .await;
    assert_eq!(full.waits(), [ms(500), secs(1)]);

    let ten = ProviderSpec {
        max_attempts: Some(10),
        ..ProviderSpec::default()
    };
    let full = run_fake(ten, 600_000, Arc::new(Full), always_500()).await;
    let expected: Vec<Duration> = [500, 1000, 2000, 4000, 8000, 8000, 8000, 8000, 8000]
        .map(ms)
        .into();
    assert_eq!(full.waits(), expected);
    assert!(full.waits().iter().all(|w| *w <= secs(8)));

    let custom = ProviderSpec {
        max_attempts: Some(5),
        backoff_base_ms: Some(100),
        backoff_max_ms: Some(300),
        ..ProviderSpec::default()
    };
    let full = run_fake(custom, 600_000, Arc::new(Full), always_500()).await;
    assert_eq!(full.waits(), [100, 200, 300, 300].map(ms));
}

// AC7 — `Retry-After`

#[tokio::test(start_paused = true)]
async fn retry_after_on_429_and_503() {
    for status in [429, 503] {
        let outcome = run_fake(
            ProviderSpec::default(),
            60_000,
            Arc::new(Zero),
            vec![
                Fake::Status(Duration::ZERO, status, vec![("retry-after", "12")], ""),
                Fake::Ok(Duration::ZERO, "done".into()),
            ],
        )
        .await;
        assert!(
            outcome.result.is_ok(),
            "{status}: {:?}",
            outcome.result.err()
        );
        // Longer than the 8 s backoff cap.
        assert_eq!(outcome.waits(), [secs(12)], "{status}");
    }
}

#[tokio::test(start_paused = true)]
async fn retry_after_ignored_on_other_status() {
    let outcome = run_fake(
        ProviderSpec::default(),
        60_000,
        Arc::new(Full),
        vec![
            Fake::Status(Duration::ZERO, 500, vec![("retry-after", "1")], ""),
            Fake::Ok(Duration::ZERO, "done".into()),
        ],
    )
    .await;
    assert!(outcome.result.is_ok());
    assert_eq!(outcome.waits(), [ms(500)]);
}

#[tokio::test(start_paused = true)]
async fn retry_after_past_budget_fails_at_once() {
    let outcome = run_fake(
        ProviderSpec::default(),
        55_000,
        Arc::new(Zero),
        vec![Fake::Status(
            Duration::ZERO,
            429,
            vec![("retry-after", "3600")],
            "",
        )],
    )
    .await;
    assert_eq!(
        outcome.node_error().to_string(),
        "provider error: default: 429, Retry-After 3600 s exceeds remaining budget 55 s"
    );
    assert_eq!(outcome.ended, Duration::ZERO);
    assert_eq!(outcome.sent.len(), 1);
}

// AC8 — one time budget per node

#[tokio::test(start_paused = true)]
async fn retries_respect_the_node_time_budget() {
    // The first backoff (500 ms) would end at 600 ms, past the deadline.
    let slow = run_fake(
        ProviderSpec::default(),
        500,
        Arc::new(Full),
        vec![Fake::Status(ms(100), 503, vec![], "")],
    )
    .await;
    assert_eq!(
        slow.node_error(),
        &NodeError::ProviderError(
            "default: 1 attempt made, last: HTTP 503; backoff 0.5 s exceeds remaining budget 0.4 s"
                .into()
        )
    );
    assert_eq!(slow.ended, ms(100));
    assert_eq!(slow.sent, [Duration::ZERO]);

    let fast = run_fake(
        ProviderSpec::default(),
        500,
        Arc::new(Zero),
        vec![fail(503)],
    )
    .await;
    assert_eq!(
        fast.node_error(),
        &NodeError::ProviderError("default: 3 attempts failed, last: HTTP 503".into())
    );
    assert_eq!(fast.ended, Duration::ZERO);
    assert!(fast.sent.iter().all(|t| *t <= ms(500)));
}

// AC9 — per-attempt cap

#[tokio::test(start_paused = true)]
async fn hung_attempt_is_not_retried() {
    let outcome = run_fake(
        ProviderSpec::default(),
        60_000,
        Arc::new(Zero),
        vec![Fake::Hang],
    )
    .await;
    assert_eq!(
        outcome.node_error(),
        &NodeError::Timeout(
            "no reply within 60000 ms on attempt 1; 1 attempt made on provider `default`".into()
        )
    );
    assert_near(outcome.ended, secs(60));
    assert_eq!(outcome.sent.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn slow_healthy_response_is_not_cut() {
    let outcome = run_fake(
        ProviderSpec::default(),
        60_000,
        Arc::new(Zero),
        vec![Fake::Ok(secs(45), "slow".into())],
    )
    .await;
    let outputs = outcome.result.unwrap();
    assert_eq!(outputs[0].output, "slow");
    assert_eq!(outcome.ended, secs(45));
}

#[tokio::test(start_paused = true)]
async fn attempt_timeout_ms_overrides_cap() {
    let spec = ProviderSpec {
        attempt_timeout_ms: Some(20_000),
        ..ProviderSpec::default()
    };
    let outcome = run_fake(spec, 60_000, Arc::new(Zero), vec![Fake::Hang]).await;
    assert_eq!(
        outcome.node_error(),
        &NodeError::Timeout(
            "no reply within 20000 ms on attempt 1; 1 attempt made on provider `default`".into()
        )
    );
    assert_near(outcome.ended, secs(20));
    assert_eq!(outcome.sent.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn attempt_timeout_never_exceeds_budget() {
    let spec = ProviderSpec {
        attempt_timeout_ms: Some(45_000),
        ..ProviderSpec::default()
    };
    let outcome = run_fake(spec, 30_000, Arc::new(Zero), vec![Fake::Hang]).await;
    assert!(matches!(outcome.node_error(), NodeError::Timeout(_)));
    assert_near(outcome.ended, secs(30));
}

#[tokio::test(start_paused = true)]
async fn retry_cap_is_remaining_budget() {
    // A 2 s backoff after a 503 at t = 10 s; the retry then hangs.
    let spec = ProviderSpec {
        backoff_base_ms: Some(2000),
        ..ProviderSpec::default()
    };
    let outcome = run_fake(
        spec,
        60_000,
        Arc::new(Full),
        vec![Fake::Status(secs(10), 503, vec![], ""), Fake::Hang],
    )
    .await;
    assert_eq!(outcome.sent, [Duration::ZERO, secs(12)]);
    assert_eq!(
        outcome.node_error(),
        &NodeError::Timeout(
            "no reply within 48000 ms on attempt 2; 2 attempts made on provider `default`".into()
        )
    );
    assert_near(outcome.ended, secs(60));
}

// AC10 — visibility

/// Runs a one-node pipeline against a mock answering `script`.
async fn run_one_node(script: Vec<Reply>, flags: &[&str]) -> (Output, usize) {
    let mock = MockServer::start(script).await;
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("pipeline.toml");
    std::fs::write(
        &config,
        format!(
            "[[nodes]]\nid = \"writer\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n\n{}",
            provider_section(&mock.url, "")
        ),
    )
    .unwrap();
    let mut args = vec!["--config", config.to_str().unwrap(), "--cache", "run.jsonl"];
    args.extend_from_slice(flags);
    let output = run_binary(dir.path(), &args, &[("DAG_AGENT_API_KEY", "k")]).await;
    (output, mock.count())
}

#[tokio::test]
async fn verbose_prints_one_line_per_retry() {
    let (output, requests) = run_one_node(
        vec![Reply::status(503), Reply::status(503), Reply::ok("done")],
        &["--verbose"],
    )
    .await;
    let stderr = stderr(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(requests, 3);
    let retries: Vec<&str> = stderr.lines().filter(|l| l.starts_with("retry:")).collect();
    assert_eq!(retries.len(), 2, "{stderr}");
    for (line, attempt) in retries.iter().zip(["attempt 2", "attempt 3"]) {
        assert!(
            line.contains("`writer`") && line.contains(attempt) && line.contains("HTTP 503"),
            "{line}"
        );
    }
}

#[tokio::test]
async fn quiet_without_verbose() {
    let (with_retries, requests) =
        run_one_node(vec![Reply::status(503), Reply::ok("done")], &[]).await;
    assert_eq!(requests, 2);
    let (without, _) = run_one_node(vec![Reply::ok("done")], &[]).await;
    assert!(with_retries.status.success() && without.status.success());
    assert_eq!(stderr(&with_retries), stderr(&without));
    assert_eq!(with_retries.stdout, without.stdout);
}

// AC11 — a replay miss is a live call

const BASELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ci/baseline.jsonl");

#[tokio::test]
async fn replay_miss_retries_like_live() {
    let mock = MockServer::start(vec![
        Reply::status(503),
        Reply::ok("writer"),
        Reply::status(503),
        Reply::ok("critic"),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    // Only the first node's response is recorded.
    let baseline = std::fs::read_to_string(BASELINE).unwrap();
    let researcher = baseline
        .lines()
        .find(|l| l.contains("\"researcher\""))
        .unwrap();
    std::fs::write(dir.path().join("run.jsonl"), format!("{researcher}\n")).unwrap();
    let output = run_pipeline(
        dir.path(),
        &provider_section(&mock.url, ""),
        &["--replay"],
        &[("DAG_AGENT_API_KEY", "k")],
    )
    .await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(mock.count(), 4);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "critic\n");
}

#[tokio::test]
async fn replay_without_cache_file_warns() {
    let mock = MockServer::start(vec![Reply::ok("x")]).await;
    let dir = tempfile::tempdir().unwrap();
    let output = run_pipeline(
        dir.path(),
        &provider_section(&mock.url, ""),
        &["--replay"],
        &[("DAG_AGENT_API_KEY", "k")],
    )
    .await;
    let stderr = stderr(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("warning: no cache file at"), "{stderr}");
    assert_eq!(mock.count(), 3);
}

// AC12 — only the successful response is cached

#[tokio::test]
async fn only_success_is_cached() {
    let mut script = Vec::new();
    for id in ["researcher", "writer", "critic"] {
        script.extend([
            Reply::status(503),
            Reply::status(503),
            Reply::ok(&format!("{id} output")),
        ]);
    }
    let mock = MockServer::start(script).await;
    let dir = tempfile::tempdir().unwrap();
    let output = run_pipeline(
        dir.path(),
        &provider_section(&mock.url, ""),
        &[],
        &[("DAG_AGENT_API_KEY", "k")],
    )
    .await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(mock.count(), 9);
    let cache = std::fs::read_to_string(dir.path().join("run.jsonl")).unwrap();
    let entries: Vec<(String, String)> = cache
        .lines()
        .map(|line| {
            let entry: serde_json::Value = serde_json::from_str(line).unwrap();
            (
                entry["node_id"].as_str().unwrap().to_owned(),
                entry["response"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let expected: Vec<(String, String)> = ["researcher", "writer", "critic"]
        .map(|id| (id.to_owned(), format!("{id} output")))
        .into();
    assert_eq!(entries, expected);
}

// Decision B4 — the API key never reaches output

#[tokio::test]
async fn api_key_is_redacted_from_output() {
    const KEY: &str = "sk-SECRET-XYZ";
    let echo = format!(r#"{{"error":{{"message":"Incorrect API key provided: Bearer {KEY}"}}}}"#);
    let mock = MockServer::start(vec![
        Reply::Status(503, vec![], echo.clone()),
        Reply::Status(401, vec![], echo),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let output = run_pipeline(
        dir.path(),
        &provider_section(&mock.url, ""),
        &["--verbose"],
        &[("DAG_AGENT_API_KEY", KEY)],
    )
    .await;
    let stderr = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(mock.count(), 2);
    // The provider's body is still shown, without the key.
    assert!(
        stderr.contains("Incorrect API key provided: Bearer <redacted>"),
        "{stderr}"
    );
    assert!(stderr.contains("retry:"), "{stderr}");
    assert!(!stderr.contains(KEY), "{stderr}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains(KEY));
    let cache = std::fs::read_to_string(dir.path().join("run.jsonl")).unwrap_or_default();
    assert!(!cache.contains(KEY), "{cache}");
}
