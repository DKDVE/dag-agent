//! Tests of multi-provider failover (item 03): named providers, the default
//! provider, routing, failover, the warning and `--strict`, and what the cache
//! records.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rig::http_client::DynHttpClient;
use tokio::time::Instant;

use common::*;
use dag_agent::config::{AgentSpec, Dag, NodeBudget, NodeSpec};
use dag_agent::engine::{NodeError, NodeExecutor, NodeResponse, ServedBy};
use dag_agent::nodes::{
    FailoverEvent, Jitter, ProviderSet, RetryEvent, RetryObserver, RigNodeExecutor,
};
use dag_agent::replay::{CachedExecutor, ResponseCache};
use dag_agent::state::RunContext;

/// Writes `toml` to a pipeline file in a fresh temp dir and runs the binary
/// on it with `args`, with dag-agent's variables cleared.
fn run_with(toml: &str, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    run_in(dir.path(), toml, args, &[])
}

/// Like [`run_with`] in `dir`, with the variables `vars` set.
fn run_in(dir: &Path, toml: &str, args: &[&str], vars: &[(&str, &str)]) -> Output {
    let config = dir.join("pipeline.toml");
    std::fs::write(&config, toml).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_dag-agent"));
    command
        .arg("--config")
        .arg(&config)
        .args(args)
        .current_dir(dir)
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL");
    for (name, value) in vars {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Runs `--validate` on `extra` followed by one node `a` with the settings
/// `node`, and returns its stderr after checking that it failed.
fn rejected(extra: &str, node: &str) -> String {
    let toml = format!(
        "{extra}\n[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n{node}\n"
    );
    let output = run_with(&toml, &["--validate"]);
    assert!(!output.status.success(), "{toml} was accepted");
    stderr(&output)
}

const TWO: &str = "default_provider = \"primary\"\n[providers.primary]\n[providers.backup]\n";

#[test]
fn missing_default_provider_is_rejected() {
    let err = rejected("[providers.primary]\n[providers.backup]\n", "");
    assert!(err.contains("default_provider is required"), "{err}");
}

#[test]
fn unknown_provider_name_is_rejected() {
    let err = rejected("default_provider = \"ghost\"\n[providers.primary]\n", "");
    assert!(
        err.contains("default_provider names undefined provider `ghost`"),
        "{err}"
    );
    let err = rejected(TWO, "providers = [\"primary\", \"ghost\"]");
    assert!(
        err.contains("node `a`: providers names undefined provider `ghost`"),
        "{err}"
    );
}

#[test]
fn shorthand_and_full_form_together_are_rejected() {
    let err = rejected("[provider]\n[providers.primary]\n", "");
    assert!(err.contains("[provider]"), "{err}");
    assert!(err.contains("[providers.<name>]"), "{err}");
}

#[test]
fn override_for_unlisted_provider_is_rejected() {
    let err = rejected(
        TWO,
        "providers = [\"primary\"]\nmodel_overrides = { backup = \"openai:small\" }",
    );
    assert!(
        err.contains("model_overrides names `backup`, which is not in the node's providers"),
        "{err}"
    );
    // Decision P4: an override on the node's first provider is refused too.
    let err = rejected(
        TWO,
        "providers = [\"primary\", \"backup\"]\nmodel_overrides = { primary = \"openai:small\" }",
    );
    assert!(err.contains("set `model` instead"), "{err}");
}

#[test]
fn valid_provider_tables_pass_validate() {
    let toml = format!(
        "{TWO}\n[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n\
         providers = [\"primary\", \"backup\"]\nmodel_overrides = {{ backup = \"openai:small\" }}\n"
    );
    let output = run_with(&toml, &["--validate"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

/// One node `a` with the settings `node`, after `extra`.
fn pipeline(extra: &str, node: &str) -> String {
    format!("{extra}\n[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n{node}\n")
}

/// A `[providers.<name>]` table for `url` with 1 ms backoff.
fn table(name: &str, url: &str, extra: &str) -> String {
    format!(
        "[providers.{name}]\nbase_url = \"{url}\"\nbackoff_base_ms = 1\nbackoff_max_ms = 1\n{extra}"
    )
}

/// Runs `toml` live in a fresh temp dir with `DAG_AGENT_API_KEY` set, the
/// variables `vars` and any `flags`; the cache goes to `run.jsonl` there.
/// Returns the output and the temp dir.
async fn run_live(
    toml: &str,
    flags: &[&str],
    vars: &[(&str, &str)],
) -> (Output, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("pipeline.toml");
    std::fs::write(&config, toml).unwrap();
    // Asynchronous, so the mock servers on this runtime keep answering.
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dag-agent"));
    command
        .arg("--config")
        .arg(&config)
        .args(["--cache", "run.jsonl"])
        .args(flags)
        .current_dir(dir.path())
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL")
        .env("DAG_AGENT_API_KEY", "test-key");
    for (name, value) in vars {
        command.env(name, value);
    }
    (command.output().await.unwrap(), dir)
}

// AC7 — the default provider

#[tokio::test]
async fn single_provider_is_default() {
    let only = MockServer::start(vec![Reply::ok("from only")]).await;
    let toml = pipeline(&table("only", &only.url, ""), "");
    let (output, _dir) = run_live(&toml, &[], &[]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(only.count(), 1);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "from only\n");

    let shorthand = MockServer::start(vec![Reply::ok("from shorthand")]).await;
    let toml = pipeline(
        &format!("[provider]\nbase_url = \"{}\"\n", shorthand.url),
        "",
    );
    let (output, _dir) = run_live(&toml, &[], &[]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(shorthand.count(), 1);
}

#[tokio::test]
async fn default_provider_selects() {
    let primary = MockServer::start(vec![Reply::ok("primary")]).await;
    let backup = MockServer::start(vec![Reply::ok("backup")]).await;
    let toml = pipeline(
        &format!(
            "default_provider = \"backup\"\n{}{}",
            table("primary", &primary.url, ""),
            table("backup", &backup.url, "")
        ),
        "",
    );
    let (output, _dir) = run_live(&toml, &[], &[]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!((primary.count(), backup.count()), (0, 1));
}

#[tokio::test]
async fn missing_fallback_key_is_reported_before_run() {
    let primary = MockServer::start(vec![Reply::ok("primary")]).await;
    let backup = MockServer::start(vec![Reply::ok("backup")]).await;
    let toml = pipeline(
        &format!(
            "default_provider = \"primary\"\n{}{}",
            table("primary", &primary.url, ""),
            table("backup", &backup.url, "api_key_env = \"MY_BACKUP_KEY\"\n")
        ),
        "providers = [\"primary\", \"backup\"]",
    );
    let (output, _dir) = run_live(&toml, &[], &[]).await;
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(
        err.contains("MY_BACKUP_KEY not set (provider `backup`). Export it to run live LLM calls."),
        "{err}"
    );
    assert_eq!((primary.count(), backup.count()), (0, 0));
}

const PIPELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/pipeline.toml");

/// The cache lines a run wrote to `run.jsonl` in `dir`, parsed as JSON.
fn cache_lines(dir: &Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(dir.join("run.jsonl")).unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

// AC8 — the shorthand keeps working

#[tokio::test]
async fn shorthand_still_works() {
    let mock = MockServer::start(vec![Reply::ok("answer")]).await;
    let toml = format!(
        "{}\n[provider]\nbase_url = \"{}\"\n",
        std::fs::read_to_string(PIPELINE).unwrap(),
        mock.url
    );
    let (output, dir) = run_live(&toml, &[], &[]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(mock.count(), 3);
    let lines = cache_lines(dir.path());
    assert_eq!(lines.len(), 3);
    for line in &lines {
        assert_eq!(
            line["served_by"],
            serde_json::json!({"provider": "default", "model": "openai:auto", "fallback": false})
        );
    }
}

// In-process helpers

/// A provider table for the in-process tests: name, base URL and extra
/// settings.
type Entry<'a> = (&'a str, &'a str, &'a str);

/// The providers `entries`, with `default` as `default_provider` and the key
/// given in code.
fn set_of(entries: &[Entry], default: &str) -> ProviderSet {
    let tables: String = entries
        .iter()
        .map(|(name, url, extra)| format!("[providers.{name}]\nbase_url = \"{url}\"\n{extra}\n"))
        .collect();
    let toml = format!(
        "default_provider = \"{default}\"\n{tables}\n[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n"
    );
    let dag: Dag = toml::from_str(&toml).unwrap();
    ProviderSet::from_config(&dag, &no_env)
        .unwrap()
        .with_api_key("test-key")
}

/// Node `a` routed over `route`, with `overrides` and `timeout_ms`.
fn routed(route: &[&str], overrides: &[(&str, &str)], timeout_ms: u64) -> NodeSpec {
    NodeSpec {
        id: "a".into(),
        agent: AgentSpec {
            model: "openai:auto".into(),
            preamble: "p".into(),
            tools: vec![],
            providers: route.iter().map(|name| (*name).to_owned()).collect(),
            model_overrides: overrides
                .iter()
                .map(|(name, model)| ((*name).to_owned(), (*model).to_owned()))
                .collect(),
        },
        inputs: vec![],
        budget: NodeBudget {
            timeout_ms,
            ..NodeBudget::default()
        },
    }
}

/// Records retries and failovers.
#[derive(Default)]
struct Recorder {
    retries: Mutex<Vec<RetryEvent>>,
    failovers: Mutex<Vec<FailoverEvent>>,
}

impl RetryObserver for Recorder {
    fn on_retry(&self, event: &RetryEvent) {
        self.retries.lock().unwrap().push(event.clone());
    }

    fn on_failover(&self, event: &FailoverEvent) {
        self.failovers.lock().unwrap().push(event.clone());
    }
}

/// Real mocks: 1 ms backoff on both providers.
const FAST: &str = "backoff_base_ms = 1\nbackoff_max_ms = 1";

/// An executor over real sockets for `primary` at `a` and `backup` at `b`,
/// both with `extra` settings, recording into `recorder`.
fn real(a: &MockServer, b: &MockServer, extra: &str, recorder: &Arc<Recorder>) -> RigNodeExecutor {
    let (ea, eb) = (format!("{FAST}\n{extra}"), format!("{FAST}\n{extra}"));
    let set = set_of(
        &[("primary", &a.url, &ea), ("backup", &b.url, &eb)],
        "primary",
    );
    RigNodeExecutor::with_providers(set)
        .with_jitter(Arc::new(Zero))
        .with_retry_observer(Arc::clone(recorder) as Arc<dyn RetryObserver>)
}

/// Runs `spec` on `executor` directly.
async fn exec(executor: &dyn NodeExecutor, spec: &NodeSpec) -> Result<NodeResponse, NodeError> {
    executor
        .execute(spec, &HashMap::new(), &RunContext::default())
        .await
}

const A: &str = "http://primary/v1";
const B: &str = "http://backup/v1";
const C: &str = "http://third/v1";

/// What an in-process run over the fake transport did.
struct FakeRun {
    result: Result<NodeResponse, NodeError>,
    /// When the call returned, from its start.
    ended: Duration,
    /// When each route's requests were sent, from the start.
    sent: HashMap<&'static str, Vec<Duration>>,
    recorder: Arc<Recorder>,
}

/// Runs `spec` over the fake transport with providers `entries` (named
/// `primary`, `backup`, `third` at [`A`], [`B`], [`C`]) answering from
/// `scripts`.
async fn run_fake(
    entries: &[(&'static str, &'static str, &str)],
    scripts: Vec<Vec<Fake>>,
    spec: &NodeSpec,
    jitter: Arc<dyn Jitter>,
) -> FakeRun {
    let routes: Vec<(&str, Vec<Fake>)> = entries
        .iter()
        .zip(scripts)
        .map(|((_, url, _), script)| (*url, script))
        .collect();
    let fake = FakeTransport::routed(routes);
    let set = set_of(
        &entries
            .iter()
            .map(|(n, u, e)| (*n, *u, *e))
            .collect::<Vec<_>>(),
        entries[0].0,
    );
    let recorder = Arc::new(Recorder::default());
    let executor = RigNodeExecutor::with_providers(set)
        .with_jitter(jitter)
        .with_retry_observer(Arc::clone(&recorder) as Arc<dyn RetryObserver>)
        .with_http_client(DynHttpClient::new(fake.clone()));
    let start = Instant::now();
    let result = exec(&executor, spec).await;
    let ended = start.elapsed();
    let sent = entries
        .iter()
        .map(|(_, url, _)| {
            let times = fake.sent_to(url).iter().map(|t| *t - start).collect();
            (*url, times)
        })
        .collect();
    FakeRun {
        result,
        ended,
        sent,
        recorder,
    }
}

fn two(extra_a: &str, extra_b: &str) -> Vec<(&'static str, &'static str, String)> {
    vec![
        ("primary", A, extra_a.to_owned()),
        ("backup", B, extra_b.to_owned()),
    ]
}

/// Borrows owned entries for [`run_fake`].
fn entries<'a>(
    owned: &'a [(&'static str, &'static str, String)],
) -> Vec<(&'static str, &'static str, &'a str)> {
    owned.iter().map(|(n, u, e)| (*n, *u, e.as_str())).collect()
}

fn served(provider: &str, model: &str, fallback: bool) -> Option<ServedBy> {
    Some(ServedBy::new(provider, model, fallback))
}

fn message(result: &Result<NodeResponse, NodeError>) -> String {
    match result {
        Err(error) => error.to_string(),
        Ok(response) => panic!("expected an error, got {response:?}"),
    }
}

// AC1 — failover on 503, 429, refused connections and hangs

#[tokio::test]
async fn falls_over_to_next_provider() {
    for status in [503, 429] {
        let a = MockServer::start(vec![Reply::status(status)]).await;
        let b = MockServer::start(vec![Reply::ok("from backup")]).await;
        let recorder = Arc::new(Recorder::default());
        let executor = real(&a, &b, "", &recorder);
        let result = exec(&executor, &routed(&["primary", "backup"], &[], 60_000)).await;
        let response = result.unwrap();
        assert_eq!(response.output, "from backup");
        assert_eq!(response.served_by, served("backup", "openai:auto", true));
        assert_eq!((a.count(), b.count()), (3, 1), "{status}");
    }

    // A refused connection, on the fake transport routed by URL.
    let owned = two("", "");
    let run = run_fake(
        &entries(&owned),
        vec![
            vec![Fake::Refused],
            vec![Fake::Ok(Duration::ZERO, "b".into())],
        ],
        &routed(&["primary", "backup"], &[], 60_000),
        Arc::new(Zero),
    )
    .await;
    assert_eq!(run.result.unwrap().output, "b");
    assert_eq!((run.sent[A].len(), run.sent[B].len()), (3, 1));
}

#[tokio::test(start_paused = true)]
async fn hang_goes_straight_to_next_provider() {
    let owned = two("", "");
    let run = run_fake(
        &entries(&owned),
        vec![vec![Fake::Hang], vec![Fake::Ok(Duration::ZERO, "b".into())]],
        &routed(&["primary", "backup"], &[], 60_000),
        Arc::new(Zero),
    )
    .await;
    assert_eq!(
        run.result.unwrap().served_by,
        served("backup", "openai:auto", true)
    );
    assert_eq!(run.sent[A].len(), 1);
    assert_near(run.sent[A][0], Duration::ZERO);
    assert_eq!(run.sent[B].len(), 1);
    assert_near(run.sent[B][0], secs(30));
}

#[tokio::test(start_paused = true)]
async fn attempt_timeout_ms_on_primary() {
    let owned = two("attempt_timeout_ms = 10000", "");
    let run = run_fake(
        &entries(&owned),
        vec![vec![Fake::Hang], vec![Fake::Ok(Duration::ZERO, "b".into())]],
        &routed(&["primary", "backup"], &[], 60_000),
        Arc::new(Zero),
    )
    .await;
    assert!(run.result.is_ok());
    assert_near(run.sent[B][0], secs(10));

    // B's own attempt is capped at the 50 s left.
    let run = run_fake(
        &entries(&owned),
        vec![vec![Fake::Hang], vec![Fake::Hang]],
        &routed(&["primary", "backup"], &[], 60_000),
        Arc::new(Zero),
    )
    .await;
    assert_near(run.ended, secs(60));
    let error = message(&run.result);
    assert!(matches!(run.result, Err(NodeError::Timeout(_))), "{error}");
    assert!(
        error.contains("no reply within 50000 ms on attempt 1 on provider `backup`"),
        "{error}"
    );
}

#[tokio::test(start_paused = true)]
async fn cap_splits_budget_across_three_providers() {
    let owned = vec![
        ("primary", A, String::new()),
        ("backup", B, String::new()),
        ("third", C, String::new()),
    ];
    let run = run_fake(
        &entries(&owned),
        vec![vec![Fake::Hang], vec![Fake::Hang], vec![Fake::Hang]],
        &routed(&["primary", "backup", "third"], &[], 60_000),
        Arc::new(Zero),
    )
    .await;
    assert_near(run.sent[A][0], secs(0));
    assert_near(run.sent[B][0], secs(20));
    assert_near(run.sent[C][0], secs(40));
    assert_near(run.ended, secs(60));
    assert!(matches!(run.result, Err(NodeError::Timeout(_))));
    assert_eq!(
        message(&run.result),
        "timed out: no reply within 20000 ms on attempt 1 on provider `third`; 3 attempts made: `primary` 1, `backup` 1, `third` 1"
    );
}

// AC5 — every provider fails

#[tokio::test]
async fn all_providers_failing_is_reported() {
    let a = MockServer::start(vec![Reply::status(503)]).await;
    let b = MockServer::start(vec![Reply::status(500)]).await;
    let recorder = Arc::new(Recorder::default());
    let result = exec(
        &real(&a, &b, "", &recorder),
        &routed(&["primary", "backup"], &[], 60_000),
    )
    .await;
    assert!(matches!(result, Err(NodeError::ProviderError(_))));
    assert_eq!(
        message(&result),
        "provider error: all providers failed: primary: 3 attempts failed, last: HTTP 503; backup: 3 attempts failed, last: HTTP 500"
    );
}

#[tokio::test(start_paused = true)]
async fn all_providers_hanging_is_timeout() {
    let owned = two("", "");
    let run = run_fake(
        &entries(&owned),
        vec![vec![Fake::Hang], vec![Fake::Hang]],
        &routed(&["primary", "backup"], &[], 60_000),
        Arc::new(Zero),
    )
    .await;
    assert_near(run.sent[B][0], secs(30));
    assert_near(run.ended, secs(60));
    assert!(matches!(run.result, Err(NodeError::Timeout(_))));
    let error = message(&run.result);
    assert!(error.contains("`primary` 1, `backup` 1"), "{error}");
}

// AC5a — an over-budget `Retry-After`

fn retry_after_3600() -> Fake {
    Fake::Status(Duration::ZERO, 429, vec![("retry-after", "3600")], "")
}

#[tokio::test(start_paused = true)]
async fn over_budget_retry_after_fails_over() {
    let owned = two("", "");
    let run = run_fake(
        &entries(&owned),
        vec![
            vec![retry_after_3600()],
            vec![Fake::Ok(Duration::ZERO, "b".into())],
        ],
        &routed(&["primary", "backup"], &[], 60_000),
        Arc::new(Zero),
    )
    .await;
    assert!(run.result.is_ok());
    assert_eq!(run.sent[A].len(), 1);
    assert_near(run.sent[B][0], Duration::ZERO);
    let failovers = run.recorder.failovers.lock().unwrap().clone();
    assert_eq!(failovers.len(), 1);
    assert_eq!(
        failovers[0].to_string(),
        "warning: node `a` was served by fallback provider `backup` after `primary` failed (429, Retry-After 3600 s exceeds remaining budget 60 s)"
    );
}

#[tokio::test(start_paused = true)]
async fn over_budget_retry_after_on_all_providers() {
    let owned = two("", "");
    let run = run_fake(
        &entries(&owned),
        vec![vec![retry_after_3600()], vec![retry_after_3600()]],
        &routed(&["primary", "backup"], &[], 60_000),
        Arc::new(Zero),
    )
    .await;
    assert!(matches!(run.result, Err(NodeError::ProviderError(_))));
    assert_eq!(
        message(&run.result),
        "provider error: all providers failed: primary: 429, Retry-After 3600 s exceeds remaining budget 60 s; backup: 429, Retry-After 3600 s exceeds remaining budget 60 s"
    );
}

// AC5b — an exhausted quota

const QUOTA: &str = r#"{"error":{"code":"insufficient_quota"}}"#;

#[tokio::test]
async fn quota_exhausted_fails_over() {
    let a = MockServer::start(vec![Reply::Status(429, vec![], QUOTA.into())]).await;
    let b = MockServer::start(vec![Reply::ok("b")]).await;
    let recorder = Arc::new(Recorder::default());
    let result = exec(
        &real(&a, &b, "", &recorder),
        &routed(&["primary", "backup"], &[], 60_000),
    )
    .await;
    assert_eq!(
        result.unwrap().served_by,
        served("backup", "openai:auto", true)
    );
    assert_eq!((a.count(), b.count()), (1, 1));
    assert!(recorder.retries.lock().unwrap().is_empty());
}

#[tokio::test]
async fn quota_exhausted_on_all_providers() {
    let a = MockServer::start(vec![Reply::Status(429, vec![], QUOTA.into())]).await;
    let b = MockServer::start(vec![Reply::Status(429, vec![], QUOTA.into())]).await;
    let recorder = Arc::new(Recorder::default());
    let result = exec(
        &real(&a, &b, "", &recorder),
        &routed(&["primary", "backup"], &[], 60_000),
    )
    .await;
    assert_eq!(
        result,
        Err(NodeError::ProviderError(
            "all providers failed: primary: 429 insufficient_quota (quota exhausted); backup: 429 insufficient_quota (quota exhausted)".into()
        ))
    );
    assert_eq!((a.count(), b.count()), (1, 1));
}

// AC6 — client errors do not fail over

#[tokio::test]
async fn client_errors_do_not_fail_over() {
    for status in [400, 401, 403, 404] {
        let a = MockServer::start(vec![Reply::status(status)]).await;
        let b = MockServer::start(vec![Reply::ok("b")]).await;
        let recorder = Arc::new(Recorder::default());
        let result = exec(
            &real(&a, &b, "", &recorder),
            &routed(&["primary", "backup"], &[], 60_000),
        )
        .await;
        assert!(
            matches!(&result, Err(NodeError::ProviderError(m)) if m.starts_with("primary: ")),
            "{status}: {result:?}"
        );
        assert_eq!((a.count(), b.count()), (1, 0), "{status}");
    }
}

#[tokio::test]
async fn fatal_after_failover_keeps_earlier_turns() {
    let a = MockServer::start(vec![Reply::status(503)]).await;
    let b = MockServer::start(vec![Reply::status(401)]).await;
    let recorder = Arc::new(Recorder::default());
    let result = exec(
        &real(&a, &b, "", &recorder),
        &routed(&["primary", "backup"], &[], 60_000),
    )
    .await;
    let error = message(&result);
    assert!(
        error.starts_with("provider error: primary: 3 attempts failed, last: HTTP 503; backup: "),
        "{error}"
    );
    assert_eq!((a.count(), b.count()), (3, 1));
}

// AC9 — retry settings per provider

#[tokio::test]
async fn retry_settings_are_per_provider() {
    let a = MockServer::start(vec![Reply::status(503)]).await;
    let b = MockServer::start(vec![Reply::status(503)]).await;
    let set = set_of(
        &[
            ("primary", &a.url, "max_attempts = 5\nbackoff_base_ms = 1"),
            ("backup", &b.url, ""),
        ],
        "primary",
    );
    // Real waits on B: at most 0.5 s and 1 s.
    let executor = RigNodeExecutor::with_providers(set);
    let result = exec(&executor, &routed(&["primary", "backup"], &[], 30_000)).await;
    assert!(result.is_err());
    assert_eq!((a.count(), b.count()), (5, 3));
}

#[tokio::test(start_paused = true)]
async fn retry_settings_are_per_provider_waits() {
    let owned = two("max_attempts = 5\nbackoff_base_ms = 1", "");
    let run = run_fake(
        &entries(&owned),
        vec![vec![fail(503)], vec![fail(503)]],
        &routed(&["primary", "backup"], &[], 60_000),
        Arc::new(Full),
    )
    .await;
    assert_eq!(run.sent[A].len(), 5);
    let b = &run.sent[B];
    assert_eq!(b.len(), 3);
    assert_near(b[1] - b[0], ms(500));
    assert_near(b[2] - b[1], secs(1));
}

// AC10 — the model sent to each provider

#[tokio::test]
async fn same_model_without_override() {
    let a = MockServer::start(vec![Reply::status(503)]).await;
    let b = MockServer::start(vec![Reply::ok("b")]).await;
    let recorder = Arc::new(Recorder::default());
    exec(
        &real(&a, &b, "", &recorder),
        &routed(&["primary", "backup"], &[], 60_000),
    )
    .await
    .unwrap();
    for request in a.requests().iter().chain(&b.requests()) {
        assert_eq!(request.model(), Some("auto"));
    }
}

#[tokio::test]
async fn override_serves_other_model() {
    let a = MockServer::start(vec![Reply::status(503)]).await;
    let b = MockServer::start(vec![Reply::ok("small answer")]).await;
    let recorder = Arc::new(Recorder::default());
    let spec = routed(
        &["primary", "backup"],
        &[("backup", "openai:small")],
        60_000,
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.jsonl");
    let executor = CachedExecutor::new(
        Box::new(real(&a, &b, "", &recorder)),
        ResponseCache::new(path.clone()),
    );
    let response = exec(&executor, &spec).await.unwrap();
    assert_eq!(response.output, "small answer");
    assert!(a.requests().iter().all(|r| r.model() == Some("auto")));
    assert!(b.requests().iter().all(|r| r.model() == Some("small")));

    let line: serde_json::Value =
        serde_json::from_str(std::fs::read_to_string(&path).unwrap().trim()).unwrap();
    let key = ResponseCache::key_for(&spec, &HashMap::new(), &RunContext::default()).unwrap();
    assert_eq!(line["key"], key.key.as_str());
    assert_eq!(line["components"]["model"], "openai:auto");
    assert_eq!(
        line["served_by"],
        serde_json::json!({"provider": "backup", "model": "openai:small", "fallback": true})
    );
}

// AC12a — `DAG_AGENT_BASE_URL` moves the default provider only

#[tokio::test]
async fn env_overrides_default_provider_only() {
    let primary = MockServer::start(vec![Reply::ok("never")]).await;
    let backup = MockServer::start(vec![Reply::ok("backup")]).await;
    let third = MockServer::start(vec![Reply::status(503)]).await;
    let toml = pipeline(
        &format!(
            "default_provider = \"primary\"\n{}{}",
            table("primary", &primary.url, ""),
            table("backup", &backup.url, "")
        ),
        "providers = [\"primary\", \"backup\"]",
    );
    let (output, _dir) = run_live(&toml, &[], &[("DAG_AGENT_BASE_URL", &third.url)]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!((third.count(), primary.count(), backup.count()), (3, 0, 1));
}

// AC13 — one budget for every provider

#[tokio::test(start_paused = true)]
async fn budget_covers_all_providers() {
    let owned = two("", "");
    // Full jitter: A's first backoff is its whole 500 ms bound, which ends at
    // the deadline.
    let run = run_fake(
        &entries(&owned),
        vec![vec![fail(503)], vec![fail(503)]],
        &routed(&["primary", "backup"], &[], 500),
        Arc::new(Full),
    )
    .await;
    assert_eq!((run.sent[A].len(), run.sent[B].len()), (1, 1));
    assert_near(run.sent[B][0], Duration::ZERO);
    assert!(run.ended <= ms(600));
    assert_eq!(
        message(&run.result),
        "provider error: all providers failed: primary: 1 attempt made, last: HTTP 503; backoff 0.5 s exceeds remaining budget 0.5 s; backup: 1 attempt made, last: HTTP 503; backoff 0.5 s exceeds remaining budget 0.5 s"
    );

    // Both hang: A is cut at half of what remains, B at the deadline.
    let run = run_fake(
        &entries(&owned),
        vec![vec![Fake::Hang], vec![Fake::Hang]],
        &routed(&["primary", "backup"], &[], 500),
        Arc::new(Full),
    )
    .await;
    assert_near(run.sent[B][0], ms(250));
    assert_near(run.ended, ms(500));
    assert!(matches!(run.result, Err(NodeError::Timeout(_))));
    assert_eq!(
        message(&run.result),
        "timed out: no reply within 250 ms on attempt 1 on provider `backup`; 2 attempts made: `primary` 1, `backup` 1"
    );
}

#[tokio::test(start_paused = true)]
async fn budget_used_by_earlier_provider_is_timeout() {
    let owned = two("attempt_timeout_ms = 60000", "");
    let run = run_fake(
        &entries(&owned),
        vec![vec![Fake::Hang], vec![Fake::Ok(Duration::ZERO, "b".into())]],
        &routed(&["primary", "backup"], &[], 60_000),
        Arc::new(Zero),
    )
    .await;
    assert_near(run.ended, secs(60));
    assert_eq!(run.sent[B].len(), 0);
    assert_eq!(
        message(&run.result),
        "timed out: time budget ran out before attempt 1 on provider `backup`; 1 attempt made: `primary` 1, `backup` 0"
    );
}

// AC2 — the warning and `--strict`

/// Node `a` routed over `primary` (at `a`) then `backup` (at `b`).
fn two_providers(a: &MockServer, b: &MockServer) -> String {
    pipeline(
        &format!(
            "default_provider = \"primary\"\n{}{}",
            table("primary", &a.url, ""),
            table("backup", &b.url, "")
        ),
        "providers = [\"primary\", \"backup\"]",
    )
}

fn warnings(output: &Output) -> Vec<String> {
    stderr(output)
        .lines()
        .filter(|line| line.starts_with("warning: node"))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn failover_warns_and_exits_zero() {
    let a = MockServer::start(vec![Reply::status(503)]).await;
    let b = MockServer::start(vec![Reply::ok("from backup")]).await;
    let (output, _dir) = run_live(&two_providers(&a, &b), &[], &[]).await;
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        warnings(&output),
        ["warning: node `a` was served by fallback provider `backup` after `primary` failed (3 attempts failed, last: HTTP 503)"]
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "from backup\n");
}

#[tokio::test]
async fn strict_fails_on_failover() {
    let a = MockServer::start(vec![Reply::status(503)]).await;
    let b = MockServer::start(vec![Reply::ok("from backup")]).await;
    let (output, _dir) = run_live(&two_providers(&a, &b), &["--strict"], &[]).await;
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
    assert_eq!(warnings(&output).len(), 1);
    assert!(stderr(&output).contains("error: --strict: 1 node was served by a fallback provider"));
    // The outputs are still printed.
    assert_eq!(String::from_utf8_lossy(&output.stdout), "from backup\n");
}

#[tokio::test]
async fn strict_is_silent_without_failover() {
    for flags in [&[][..], &["--strict"][..]] {
        let a = MockServer::start(vec![Reply::ok("from primary")]).await;
        let b = MockServer::start(vec![Reply::ok("never")]).await;
        let (output, _dir) = run_live(&two_providers(&a, &b), flags, &[]).await;
        assert_eq!(
            output.status.code(),
            Some(0),
            "{flags:?}: {}",
            stderr(&output)
        );
        assert!(!stderr(&output).contains("warning:"), "{}", stderr(&output));
        assert_eq!(b.count(), 0);
    }
}

#[tokio::test]
async fn quota_exhausted_warns() {
    let a = MockServer::start(vec![Reply::Status(429, vec![], QUOTA.into())]).await;
    let b = MockServer::start(vec![Reply::ok("from backup")]).await;
    let (output, _dir) = run_live(&two_providers(&a, &b), &[], &[]).await;
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        warnings(&output),
        ["warning: node `a` was served by fallback provider `backup` after `primary` failed (429 insufficient_quota (quota exhausted))"]
    );
}

// AC3, AC4 — what the cache records, and the offline replay

#[tokio::test]
async fn cache_records_requested_key_and_served_by() {
    let a = MockServer::start(vec![Reply::status(503)]).await;
    let b = MockServer::start(vec![Reply::ok("from backup")]).await;
    let (output, dir) = run_live(&two_providers(&a, &b), &[], &[]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    let lines = cache_lines(dir.path());
    assert_eq!(lines.len(), 1);
    let spec = routed(&["primary", "backup"], &[], 60_000);
    let key = ResponseCache::key_for(&spec, &HashMap::new(), &RunContext::default()).unwrap();
    assert_eq!(lines[0]["key"], key.key.as_str());
    assert_eq!(lines[0]["components"]["model"], "openai:auto");
    assert_eq!(
        lines[0]["served_by"],
        serde_json::json!({"provider": "backup", "model": "openai:auto", "fallback": true})
    );
}

#[tokio::test]
async fn failover_response_replays_offline() {
    let a = MockServer::start(vec![Reply::status(503)]).await;
    let b = MockServer::start(vec![Reply::ok("from backup")]).await;
    let (live, dir) = run_live(&two_providers(&a, &b), &[], &[]).await;
    assert!(live.status.success(), "{}", stderr(&live));

    // Fresh servers for the replay: neither may be contacted.
    let (a2, b2) = (
        MockServer::start(vec![Reply::ok("live a")]).await,
        MockServer::start(vec![Reply::ok("live b")]).await,
    );
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dag-agent"));
    let config = dir.path().join("pipeline.toml");
    std::fs::write(&config, two_providers(&a2, &b2)).unwrap();
    let replay = command
        .arg("--config")
        .arg(&config)
        .args(["--replay", "--cache", "run.jsonl"])
        .current_dir(dir.path())
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL")
        .output()
        .await
        .unwrap();
    assert!(replay.status.success(), "{}", stderr(&replay));
    assert_eq!(replay.stdout, live.stdout);
    assert_eq!((a2.count(), b2.count()), (0, 0));
}

// AC12 — `--diff` names the serving provider

#[test]
fn diff_names_serving_provider() {
    let dir = tempfile::tempdir().unwrap();
    let line = |response: &str, provider: &str, fallback: bool| {
        serde_json::json!({
            "version": 1, "key": "k", "node_id": "writer", "response": response, "ts": "t",
            "served_by": {"provider": provider, "model": "openai:auto", "fallback": fallback},
        })
        .to_string()
    };
    let (one, two) = (dir.path().join("one.jsonl"), dir.path().join("two.jsonl"));
    std::fs::write(&one, line("first\n", "primary", false)).unwrap();
    std::fs::write(&two, line("second\n", "backup", true)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dag-agent"))
        .arg("--diff")
        .arg(&one)
        .arg(&two)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("--- writer (run 1, served by `primary`)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("+++ writer (run 2, served by `backup`)"),
        "{stdout}"
    );
}

// Build notes — a fallback reply cut off at `max_tokens`

/// A 200 reply whose `choices[0].finish_reason` is `length`: the model hit
/// `max_tokens` and the text is cut off.
fn cut_off() -> Reply {
    let body = serde_json::json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "created": 0,
        "model": "auto",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": "partial ans" },
            "finish_reason": "length"
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    });
    Reply::Status(200, vec![], body.to_string())
}

/// What dag-agent does today with a fallback reply that is cut off: the node
/// fails with `BudgetExhausted` (the reply is not accepted, and no further
/// provider is tried), so no failover warning is reported.
#[tokio::test]
async fn cut_off_fallback_reply_fails_without_warning() {
    let a = MockServer::start(vec![Reply::status(503)]).await;
    let b = MockServer::start(vec![cut_off()]).await;
    let recorder = Arc::new(Recorder::default());
    let result = exec(
        &real(&a, &b, "", &recorder),
        &routed(&["primary", "backup"], &[], 60_000),
    )
    .await;
    assert_eq!(
        result,
        Err(NodeError::BudgetExhausted(
            "reply was cut off at 4096 tokens".into()
        ))
    );
    assert_eq!((a.count(), b.count()), (3, 1));
    assert!(recorder.failovers.lock().unwrap().is_empty());

    // The binary: the run fails and prints no failover warning.
    let a = MockServer::start(vec![Reply::status(503)]).await;
    let b = MockServer::start(vec![cut_off()]).await;
    let (output, _dir) = run_live(&two_providers(&a, &b), &[], &[]).await;
    assert_ne!(output.status.code(), Some(0));
    assert!(warnings(&output).is_empty(), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("reply was cut off at 4096 tokens"),
        "{}",
        stderr(&output)
    );
}
