//! Tests of item 02: configurable provider, API key variables, retries and
//! backoff.
//!
//! Two test doubles stand in for the provider. [`MockServer`] is a small HTTP
//! server on a real socket, used in real time to count requests and see where
//! they went, also by the binary. [`FakeTransport`] replaces rig's transport
//! in-process and is used under a paused clock for every test that measures
//! time.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use dag_agent::config::{AgentSpec, NodeBudget, NodeSpec, ProviderSpec};
use dag_agent::nodes::{Provider, RigNodeExecutor, DEFAULT_BASE_URL};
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
