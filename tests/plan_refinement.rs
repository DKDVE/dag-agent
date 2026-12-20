//! Tests for item 04: the planner's repair loop, `plan --refine` and plan
//! sessions that replay from their cache file. None of them call an LLM.
//!
//! Library tests drive [`Planner::plan`] with [`ScriptedExecutor`]; binary
//! tests run `dag-agent plan` against [`common::MockServer`].

mod common;

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use async_trait::async_trait;
use dag_agent::config::{ConfigError, NodeSpec};
use dag_agent::engine::{NodeError, NodeExecutor, NodeResponse};
use dag_agent::planner::{InvalidAttempt, Plan, PlanError, PlanRequest, Planner, RefineInput};
use dag_agent::state::RunContext;

const GOAL: &str = "Summarize a research paper and write a blog post";

/// Builds TOML for nodes given as `(id, inputs)`.
fn pipeline(nodes: &[(&str, &[&str])]) -> String {
    nodes
        .iter()
        .map(|(id, inputs)| {
            format!(
                "[[nodes]]\nid = \"{id}\"\nmodel = \"openai:auto\"\n\
                 preamble = \"p\"\ninputs = {inputs:?}\n"
            )
        })
        .collect()
}

fn valid() -> String {
    pipeline(&[("a", &[]), ("b", &["a"])])
}

fn cyclic() -> String {
    pipeline(&[("a", &["b"]), ("b", &["a"])])
}

/// One call the scripted executor received: the spec and the inputs in
/// the order of `spec.inputs`.
#[derive(Debug, Clone)]
struct Call {
    spec: NodeSpec,
    inputs: Vec<(String, String)>,
}

impl Call {
    fn input(&self, name: &str) -> &str {
        self.inputs
            .iter()
            .find(|(id, _)| id == name)
            .map_or("", |(_, text)| text.as_str())
    }

    fn names(&self) -> Vec<&str> {
        self.inputs.iter().map(|(id, _)| id.as_str()).collect()
    }
}

/// Returns the next result of its script on each call, and records the call.
/// Once the script is used up, its last result is repeated.
struct ScriptedExecutor {
    script: Mutex<Vec<Result<String, NodeError>>>,
    calls: Mutex<Vec<Call>>,
}

impl ScriptedExecutor {
    fn new(script: Vec<Result<String, NodeError>>) -> Self {
        Self {
            script: Mutex::new(script.into_iter().rev().collect()),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn answers(answers: &[&str]) -> Self {
        Self::new(answers.iter().map(|a| Ok((*a).to_owned())).collect())
    }
}

#[async_trait]
impl NodeExecutor for ScriptedExecutor {
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        _ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        // Both locks are taken and released here, never across an await.
        self.calls.lock().unwrap().push(Call {
            spec: spec.clone(),
            inputs: spec
                .inputs
                .iter()
                .map(|id| (id.clone(), inputs.get(id).cloned().unwrap_or_default()))
                .collect(),
        });
        let mut script = self.script.lock().unwrap();
        let next = if script.len() > 1 {
            script.pop()
        } else {
            script.last().cloned()
        };
        next.unwrap_or_else(|| Err(NodeError::ProviderError("empty script".into())))
            .map(NodeResponse::new)
    }
}

/// Runs the planner over `executor` and returns its result, the calls made
/// and the feedback of each invalid attempt.
async fn run_plan(
    executor: ScriptedExecutor,
    request: PlanRequest<'_>,
    max_repairs: u8,
) -> (Result<Plan, PlanError>, Vec<Call>, Vec<(u32, String)>) {
    let executor = std::sync::Arc::new(executor);
    let planner = Planner::new(Box::new(Shared(std::sync::Arc::clone(&executor))));
    let mut invalid = Vec::new();
    let result = planner
        .plan(&request, max_repairs, &mut |a: &InvalidAttempt<'_>| {
            invalid.push((a.attempt, a.feedback()));
        })
        .await;
    let calls = executor.calls.lock().unwrap().clone();
    (result, calls, invalid)
}

/// Lets a test keep a handle on the executor it gives the planner.
struct Shared(std::sync::Arc<ScriptedExecutor>);

#[async_trait]
impl NodeExecutor for Shared {
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        self.0.execute(spec, inputs, ctx).await
    }
}

#[tokio::test]
async fn repair_inputs_are_in_order() {
    let executor = ScriptedExecutor::answers(&[&cyclic(), "not = [toml", &valid()]);
    let (result, calls, invalid) = run_plan(executor, PlanRequest::Goal(GOAL), 3).await;
    let plan = result.unwrap();
    assert_eq!(plan.attempts, 3);
    assert_eq!(plan.toml, valid());
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].names(), ["goal"]);
    assert_eq!(calls[1].names(), ["goal", "answer_1", "error_1", "task"]);
    assert_eq!(
        calls[2].names(),
        ["goal", "answer_1", "error_1", "answer_2", "error_2", "task"]
    );
    let third = &calls[2];
    assert_eq!(third.input("goal"), GOAL);
    assert_eq!(third.input("answer_1"), cyclic());
    assert_eq!(third.input("error_1"), "cycle detected: a -> b -> a");
    assert_eq!(third.input("answer_2"), "not = [toml\n");
    assert!(third
        .input("error_2")
        .starts_with("failed to parse config file `<generated>`: TOML parse error at line 1"));
    assert!(third.input("task").contains("failed validation"));
    // Every attempt is the same node with the same agent settings.
    assert!(calls
        .iter()
        .all(|call| call.spec.id == Planner::NODE_ID && call.spec.agent == calls[0].spec.agent));
    assert_eq!(invalid.len(), 2);
    assert_eq!(invalid[0], (1, third.input("error_1").to_owned()));
}

#[tokio::test]
async fn invalid_answers_give_up_after_the_last_repair() {
    for (max_repairs, calls_made) in [(0_u8, 1_usize), (3, 4), (10, 11)] {
        let executor = ScriptedExecutor::answers(&[&cyclic()]);
        let (result, calls, invalid) =
            run_plan(executor, PlanRequest::Goal(GOAL), max_repairs).await;
        assert_eq!(calls.len(), calls_made);
        assert_eq!(invalid.len(), calls_made);
        match result {
            Err(PlanError::Invalid { attempts, source }) => {
                assert_eq!(attempts as usize, calls_made);
                assert!(matches!(source, ConfigError::CycleDetected { .. }));
            }
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn each_executor_error_stops_the_loop() {
    for error in [
        NodeError::ProviderError("HTTP 401".into()),
        NodeError::Timeout("60 s".into()),
        NodeError::BudgetExhausted("max_tokens".into()),
    ] {
        let executor = ScriptedExecutor::new(vec![Ok(cyclic()), Err(error.clone()), Ok(valid())]);
        let (result, calls, _) = run_plan(executor, PlanRequest::Goal(GOAL), 3).await;
        assert_eq!(calls.len(), 2, "{error:?}");
        match result {
            Err(PlanError::Executor { attempt, source }) => {
                assert_eq!(attempt, 2);
                assert_eq!(source, error);
            }
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn blank_goal_is_rejected_before_any_call() {
    let (result, calls, _) = run_plan(
        ScriptedExecutor::answers(&[&valid()]),
        PlanRequest::Goal(" \n"),
        3,
    )
    .await;
    assert!(
        matches!(result, Err(PlanError::Empty { what: "goal" })),
        "{result:?}"
    );
    assert!(calls.is_empty());
}

/// The detail the `toml` crate gives, with all sources, as
/// `Planner::validate` reports it.
fn full_error(answer: &str) -> String {
    let error = Planner::validate(answer).unwrap_err();
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    text
}

#[tokio::test]
async fn parse_error_detail_is_fed_back() {
    // Run 1: a syntax error at line 3, column 9.
    let bad = "[[nodes]]\nid = \"a\"\nmodel = openai:auto\npreamble = \"p\"\n";
    let executor = ScriptedExecutor::answers(&[bad, &valid()]);
    let (result, calls, invalid) = run_plan(executor, PlanRequest::Goal(GOAL), 3).await;
    assert!(result.is_ok(), "{result:?}");
    let error_1 = calls[1].input("error_1");
    assert!(error_1.contains("line 3, column 9"), "{error_1}");
    assert_eq!(invalid[0].1, error_1);

    // Run 2: a 2,000-character line of multi-byte characters inside the
    // error's snippet.
    let long = format!(
        "[[nodes]]\nid = \"a\"\npreamble = \"{}\" x\n",
        "é".repeat(2000)
    );
    let full = full_error(&long);
    assert!(
        full.chars().count() > 1000,
        "the toml crate no longer quotes long lines: {full}"
    );
    let executor = ScriptedExecutor::answers(&[&long, &valid()]);
    let (result, calls, invalid) = run_plan(executor, PlanRequest::Goal(GOAL), 3).await;
    assert!(result.is_ok(), "{result:?}");
    let error_1 = calls[1].input("error_1");
    assert_eq!(error_1.chars().count(), 1000);
    assert!(full.starts_with(error_1));
    assert_eq!(invalid[0].1, error_1);
}

#[tokio::test]
async fn blank_instruction_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.toml");
    std::fs::write(&path, valid()).unwrap();
    let input = RefineInput::load(&path).unwrap();
    let request = PlanRequest::Refine {
        input: &input,
        instruction: "  ",
    };
    let (result, calls, _) = run_plan(ScriptedExecutor::answers(&[&valid()]), request, 3).await;
    assert!(
        matches!(
            result,
            Err(PlanError::Empty {
                what: "instruction"
            })
        ),
        "{result:?}"
    );
    assert!(calls.is_empty());
}

// ---------------------------------------------------------------------------
// Binary tests: `dag-agent plan` against a mock server.
// ---------------------------------------------------------------------------

use std::path::{Path, PathBuf};

use common::{MockServer, Reply};
use sha2::{Digest, Sha256};

/// What one run of the binary gave.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs `dag-agent` in `dir` with no API key, no base URL and `env` set.
async fn dag_agent(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dag-agent"));
    command
        .args(args)
        .current_dir(dir)
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL");
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().await.unwrap();
    Run {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// Runs `dag-agent` in `dir` against `mock` with a test key.
async fn live(dir: &Path, mock: &MockServer, args: &[&str]) -> Run {
    dag_agent(
        dir,
        args,
        &[
            ("DAG_AGENT_BASE_URL", &mock.url),
            ("DAG_AGENT_API_KEY", "test"),
        ],
    )
    .await
}

/// The text of the user messages of a recorded request.
fn user_message(request: &common::Request) -> String {
    let messages = request.body["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut text = String::new();
    for message in messages.iter().filter(|m| m["role"] == "user") {
        match &message["content"] {
            serde_json::Value::String(content) => text.push_str(content),
            serde_json::Value::Array(parts) => {
                for part in parts {
                    text.push_str(part["text"].as_str().unwrap_or_default());
                }
            }
            _ => {}
        }
    }
    text
}

/// `runs/plan_<first 12 hex chars of the SHA-256 of parts>.jsonl`.
fn session_path(parts: &[&[u8]]) -> PathBuf {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    let hex: String = hasher.finalize()[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    PathBuf::from(format!("runs/plan_{hex}.jsonl"))
}

/// The lines of a cache file, parsed as JSON; none if it does not exist.
fn cache_lines(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn invalid_plan_is_repaired() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start(vec![Reply::ok(&cyclic()), Reply::ok(&valid())]).await;
    let run = live(dir.path(), &mock, &["plan", GOAL]).await;
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("generated.toml")).unwrap(),
        valid()
    );
    assert_eq!(mock.count(), 2);
    let second = user_message(&mock.requests()[1]);
    assert!(second.contains("cycle detected: a -> b -> a"), "{second}");
    assert!(second.contains(&cyclic()), "{second}");
    assert!(
        run.stderr
            .contains("attempt 1 failed validation: cycle detected"),
        "{}",
        run.stderr
    );
}

#[tokio::test]
async fn repair_gives_up_after_max_attempts() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start(vec![Reply::ok(&cyclic())]).await;
    let run = live(dir.path(), &mock, &["plan", GOAL]).await;
    assert_eq!(mock.count(), 4);
    assert_eq!(run.code, Some(1));
    assert!(!dir.path().join("generated.toml").exists());
    assert!(run.stderr.contains("after 4 attempts"), "{}", run.stderr);
    assert!(run.stderr.contains("cycle detected"), "{}", run.stderr);
}

#[tokio::test]
async fn max_repairs_flag_sets_the_limit() {
    for (flag, calls) in [("0", 1), ("10", 11)] {
        let dir = tempfile::tempdir().unwrap();
        let mock = MockServer::start(vec![Reply::ok(&cyclic())]).await;
        let run = live(dir.path(), &mock, &["plan", GOAL, "--max-repairs", flag]).await;
        assert_eq!(run.code, Some(1), "{}", run.stderr);
        assert_eq!(mock.count(), calls, "--max-repairs {flag}");
        assert!(
            run.stderr.contains(&format!("after {calls} attempts")),
            "{}",
            run.stderr
        );
    }
}

#[tokio::test]
async fn max_repairs_out_of_range_is_rejected() {
    for flag in ["--max-repairs=11", "--max-repairs=-1"] {
        let dir = tempfile::tempdir().unwrap();
        let mock = MockServer::start(vec![Reply::ok(&valid())]).await;
        let run = live(dir.path(), &mock, &["plan", GOAL, flag]).await;
        assert_eq!(run.code, Some(2), "{flag}: {}", run.stderr);
        assert_eq!(mock.count(), 0);
    }
}

#[tokio::test]
async fn executor_error_stops_the_loop() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start(vec![Reply::ok(&cyclic()), Reply::status(401)]).await;
    let run = live(dir.path(), &mock, &["plan", GOAL]).await;
    assert_eq!(mock.count(), 2);
    assert_eq!(run.code, Some(1));
    assert!(!dir.path().join("generated.toml").exists());
    assert!(run.stderr.contains("attempt 2 failed"), "{}", run.stderr);
    assert!(run.stderr.contains("401"), "{}", run.stderr);
}

#[tokio::test]
async fn every_attempt_is_cached() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start(vec![
        Reply::ok(&cyclic()),
        Reply::ok("not = [toml"),
        Reply::ok(&pipeline(&[("a", &["a"])])),
        Reply::ok(&valid()),
    ])
    .await;
    let run = live(dir.path(), &mock, &["plan", GOAL]).await;
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let lines = cache_lines(&dir.path().join(session_path(&[GOAL.as_bytes()])));
    assert_eq!(lines.len(), 4);
    assert!(lines.iter().all(|line| line["node_id"] == "planner"));
    let keys: HashSet<&str> = lines
        .iter()
        .map(|line| line["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys.len(), 4);

    // An attempt that ends in an error writes no line.
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start(vec![Reply::ok(&cyclic()), Reply::status(401)]).await;
    live(dir.path(), &mock, &["plan", GOAL]).await;
    assert_eq!(
        cache_lines(&dir.path().join(session_path(&[GOAL.as_bytes()]))).len(),
        1
    );
}

#[tokio::test]
async fn dry_run_is_cached() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start(vec![Reply::ok(&valid())]).await;
    let run = live(dir.path(), &mock, &["plan", GOAL, "--dry-run"]).await;
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(run.stdout, valid());
    assert_eq!(
        cache_lines(&dir.path().join(session_path(&[GOAL.as_bytes()]))).len(),
        1
    );
    assert!(!dir.path().join("generated.toml").exists());
}

#[tokio::test]
async fn cache_path_is_derived_from_goal() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start(vec![Reply::ok(&valid())]).await;
    // Hashed as given, untrimmed.
    let goal = format!(" {GOAL} ");
    let run = live(dir.path(), &mock, &["plan", &goal]).await;
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let expected = session_path(&[goal.as_bytes()]);
    assert_ne!(expected, session_path(&[GOAL.as_bytes()]));
    let files: Vec<PathBuf> = std::fs::read_dir(dir.path().join("runs"))
        .unwrap()
        .map(|entry| PathBuf::from("runs").join(entry.unwrap().file_name()))
        .collect();
    assert_eq!(files, [expected]);
}

#[tokio::test]
async fn cache_flag_overrides_path() {
    for flag in [&["--cache", "my.jsonl"][..], &["--cache=my.jsonl"]] {
        let dir = tempfile::tempdir().unwrap();
        let mock = MockServer::start(vec![Reply::ok(&valid())]).await;
        let args = [&["plan", GOAL][..], flag].concat();
        let run = live(dir.path(), &mock, &args).await;
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        assert_eq!(cache_lines(&dir.path().join("my.jsonl")).len(), 1);
        assert!(!dir.path().join("runs").exists());
    }
}

/// The P1 warning for a missed attempt in `cache`.
fn miss_warning(cache: &Path) -> String {
    format!(
        "warning: cache file `{}` has no response for this attempt, so it makes a live LLM call",
        cache.display()
    )
}

#[tokio::test]
async fn plan_session_replays_offline() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start(vec![Reply::ok(&cyclic()), Reply::ok(&valid())]).await;
    let first = live(dir.path(), &mock, &["plan", GOAL]).await;
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let cache = dir.path().join(session_path(&[GOAL.as_bytes()]));
    let recorded = std::fs::read(&cache).unwrap();
    let toml = std::fs::read(dir.path().join("generated.toml")).unwrap();
    std::fs::remove_file(dir.path().join("generated.toml")).unwrap();

    // No key and no base URL: a live call could not succeed.
    let second = dag_agent(dir.path(), &["plan", GOAL], &[]).await;
    assert_eq!(second.code, Some(0), "{}", second.stderr);
    assert_eq!(
        std::fs::read(dir.path().join("generated.toml")).unwrap(),
        toml
    );
    assert_eq!(std::fs::read(&cache).unwrap(), recorded);
    assert!(
        !second.stderr.contains("warning: cache file"),
        "{}",
        second.stderr
    );
    assert_eq!(mock.count(), 2);
}

#[tokio::test]
async fn partial_session_resumes_live_with_warning() {
    let relative = session_path(&[GOAL.as_bytes()]);
    // Run 1 stops on a provider error after one recorded answer.
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start(vec![Reply::ok(&cyclic()), Reply::status(401)]).await;
    let first = live(dir.path(), &mock, &["plan", GOAL]).await;
    assert_eq!(first.code, Some(1));
    assert!(
        !first.stderr.contains("warning: cache file"),
        "{}",
        first.stderr
    );
    let cache = dir.path().join(&relative);
    assert_eq!(cache_lines(&cache).len(), 1);

    // Run 2 replays attempt 1 and makes attempt 2 live.
    let mock = MockServer::start(vec![Reply::ok(&valid())]).await;
    let second = live(dir.path(), &mock, &["plan", GOAL]).await;
    assert_eq!(second.code, Some(0), "{}", second.stderr);
    assert_eq!(mock.count(), 1);
    assert!(
        second.stderr.contains(&miss_warning(&relative)),
        "{}",
        second.stderr
    );
    assert_eq!(cache_lines(&cache).len(), 2);

    // One warning line per missed attempt.
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start(vec![Reply::ok(&cyclic()), Reply::status(401)]).await;
    live(dir.path(), &mock, &["plan", GOAL]).await;
    let mock = MockServer::start(vec![Reply::ok(&cyclic()), Reply::ok(&valid())]).await;
    let second = live(dir.path(), &mock, &["plan", GOAL]).await;
    assert_eq!(second.code, Some(0), "{}", second.stderr);
    assert_eq!(mock.count(), 2);
    let warnings = second
        .stderr
        .lines()
        .filter(|line| *line == miss_warning(&relative))
        .count();
    assert_eq!(warnings, 2, "{}", second.stderr);
}
