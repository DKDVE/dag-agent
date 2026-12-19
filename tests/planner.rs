//! Tests for the planner and the `plan` subcommand. None of them call an LLM.

use std::collections::HashMap;
use std::process::{Command, Output};

use async_trait::async_trait;
use dag_agent::config::{ConfigError, Dag, NodeSpec};
use dag_agent::engine::{NodeError, NodeExecutor, NodeResponse};
use dag_agent::nodes::MockNodeExecutor;
use dag_agent::planner::Planner;
use dag_agent::replay::{CachedExecutor, ResponseCache};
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

fn three_nodes() -> String {
    pipeline(&[
        ("reader", &[]),
        ("summarizer", &["reader"]),
        ("writer", &["summarizer"]),
    ])
}

/// Returns what the planner generates when the LLM replies with `response`.
async fn generate(response: &str) -> String {
    let mock = MockNodeExecutor::new([(Planner::NODE_ID, response)]);
    Planner::new(Box::new(mock))
        .generate_dag(GOAL)
        .await
        .unwrap()
}

async fn plan(response: &str) -> Result<Dag, ConfigError> {
    Planner::validate(&generate(response).await)
}

#[tokio::test]
async fn valid_toml_is_accepted() {
    let dag = plan(&three_nodes()).await.unwrap();
    let ids: Vec<&str> = dag.nodes.iter().map(|node| node.id.as_str()).collect();
    assert_eq!(ids, ["reader", "summarizer", "writer"]);
}

#[tokio::test]
async fn cycle_is_rejected() {
    let result = plan(&pipeline(&[("a", &["b"]), ("b", &["a"])])).await;
    assert!(
        matches!(result, Err(ConfigError::CycleDetected { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn markdown_fences_are_stripped() {
    let toml = generate(&format!("```toml\n{}```\n", three_nodes())).await;
    assert_eq!(toml, three_nodes());
    assert_eq!(Planner::validate(&toml).unwrap().nodes.len(), 3);
}

#[tokio::test]
async fn garbage_is_a_parse_error() {
    let error = plan("Sorry, I can't help with that.").await.unwrap_err();
    assert!(matches!(error, ConfigError::Parse { .. }), "{error:?}");
    assert_eq!(
        error.to_string(),
        "failed to parse config file `<generated>`"
    );
}

#[tokio::test]
async fn pipeline_without_nodes_is_rejected() {
    let result = plan("nodes = []").await;
    assert!(matches!(result, Err(ConfigError::Empty)), "{result:?}");
}

#[tokio::test]
async fn more_than_seven_nodes_are_rejected() {
    let nodes = [("a", &[][..]), ("b", &[]), ("c", &[]), ("d", &[])];
    let more = [("e", &[][..]), ("f", &[]), ("g", &[]), ("h", &[])];
    let nodes = [nodes, more].concat();

    assert_eq!(plan(&pipeline(&nodes[..7])).await.unwrap().nodes.len(), 7);
    let error = plan(&pipeline(&nodes)).await.unwrap_err();
    assert_eq!(error.to_string(), "planner returned 8 nodes; maximum is 7");
}

#[tokio::test]
async fn blank_goal_is_rejected() {
    let planner = Planner::new(Box::new(MockNodeExecutor::default()));
    let result = planner.generate_dag(" \n").await;
    assert!(
        matches!(result, Err(NodeError::ValidationError(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn cached_response_is_reused_for_the_same_goal_only() {
    let dir = tempfile::tempdir().unwrap();
    let planner = |mock| {
        let cache = ResponseCache::new(dir.path().join("plan.jsonl"));
        Planner::new(Box::new(CachedExecutor::new(Box::new(mock), cache)))
    };
    let live = planner(MockNodeExecutor::new([(Planner::NODE_ID, three_nodes())]));
    live.generate_dag(GOAL).await.unwrap();

    // This mock has no response, so only the cache can supply one.
    let offline = planner(MockNodeExecutor::default());
    assert_eq!(offline.generate_dag(GOAL).await, Ok(three_nodes()));
    assert!(offline.generate_dag("Another goal").await.is_err());
}

/// Stands in for an LLM that invents a placeholder for a missing document unless
/// its system prompt says that the document will be provided.
struct PlaceholderProneLlm;

#[async_trait]
impl NodeExecutor for PlaceholderProneLlm {
    async fn execute(
        &self,
        spec: &NodeSpec,
        _inputs: &HashMap<String, String>,
        _ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        let prompt = &spec.agent.preamble;
        let instructed = prompt.contains("do NOT insert placeholders or invent content")
            && prompt.contains("as if the document will be provided at runtime via --input")
            // An earlier version of the prompt said this, which contradicts it.
            && !prompt.contains("never refer to material that will be provided");
        let preamble = if instructed {
            "Summarize the attached research paper."
        } else {
            "Summarize this paper: [INSERT PAPER TEXT HERE]"
        };
        Ok(format!(
            "[[nodes]]\nid = \"reader\"\nmodel = \"openai:auto\"\n\
             preamble = \"{preamble}\"\ninputs = []\n"
        )
        .into())
    }
}

/// This checks what the planner asks for. Whether a real LLM complies can only
/// be seen in a live run.
#[tokio::test]
async fn document_goal_yields_no_placeholders() {
    let planner = Planner::new(Box::new(PlaceholderProneLlm));
    let toml = planner.generate_dag(GOAL).await.unwrap();
    let dag = Planner::validate(&toml).unwrap();
    let preamble = &dag.nodes[0].agent.preamble;
    assert!(preamble.contains("attached research paper"), "{preamble}");
    assert!(!preamble.contains("INSERT"), "{preamble}");
}

/// Runs the binary in an empty directory without an API key.
fn run(args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_dag-agent"))
        .args(args)
        .current_dir(dir.path())
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL")
        .output()
        .unwrap()
}

#[test]
fn plan_needs_an_api_key_but_no_config() {
    let output = run(&["plan", GOAL, "--dry-run"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("DAG_AGENT_API_KEY not set"), "{stderr}");
}

#[test]
fn plan_usage_errors_are_rejected() {
    for args in [&["plan"][..], &["--config", "a.toml", "plan", GOAL], &[]] {
        assert_eq!(run(args).status.code(), Some(2), "{args:?}");
    }
}
