//! Tests for the node executors. None of them call an LLM.

use std::collections::HashMap;

use dag_agent::config::{AgentSpec, Dag, NodeBudget, NodeSpec, ToolSpec};
use dag_agent::engine::{execute, topological_sort, NodeError, NodeExecutor};
use dag_agent::nodes::{parse_model, MockNodeExecutor, RigNodeExecutor};
use dag_agent::state::RunContext;

fn node(model: &str) -> NodeSpec {
    NodeSpec {
        id: "node".into(),
        agent: AgentSpec {
            model: model.into(),
            preamble: "p".into(),
            tools: vec![],
            providers: vec![],
            model_overrides: Default::default(),
        },
        inputs: vec![],
        budget: NodeBudget::default(),
    }
}

#[tokio::test]
async fn mock_returns_expected_string_for_each_node() {
    let dag = Dag::from_toml(concat!(env!("CARGO_MANIFEST_DIR"), "/pipeline.toml")).unwrap();
    let expected = [
        ("researcher", "notes"),
        ("writer", "draft"),
        ("critic", "critique"),
    ];
    let executor = MockNodeExecutor::new(expected);

    let layers = topological_sort(&dag.nodes).unwrap();
    let outputs = execute(&layers, &executor, &RunContext::default())
        .await
        .unwrap();

    let outputs: Vec<(&str, &str)> = outputs
        .iter()
        .map(|o| (o.node_id.as_str(), o.output.as_str()))
        .collect();
    assert_eq!(outputs, expected);
}

#[tokio::test]
async fn mock_output_includes_document_for_root_nodes_only() {
    let mut child = node("openai:auto");
    child.id = "child".into();
    child.inputs = vec!["node".into()];
    let nodes = [node("openai:auto"), child];
    let executor = MockNodeExecutor::new([("node", "summary"), ("child", "post")]);
    let ctx = RunContext {
        document: Some("Attention is all you need.".into()),
    };

    let layers = topological_sort(&nodes).unwrap();
    let outputs = execute(&layers, &executor, &ctx).await.unwrap();
    assert_eq!(
        outputs[0].output,
        "summary\n\nSource document:\nAttention is all you need."
    );
    assert_eq!(outputs[1].output, "post");
}

#[tokio::test]
async fn mock_rejects_unknown_node() {
    let executor = MockNodeExecutor::new([("other", "output")]);
    let result = executor
        .execute(
            &node("openai:auto"),
            &HashMap::new(),
            &RunContext::default(),
        )
        .await;
    assert_eq!(
        result,
        Err(NodeError::ValidationError(
            "no mock response for node `node`".into()
        ))
    );
}

#[test]
fn parses_openai_models() {
    assert_eq!(parse_model("openai:auto"), Ok("auto"));
    assert_eq!(
        parse_model("openai:mistral-small-3.2-24b"),
        Ok("mistral-small-3.2-24b")
    );
    // Only the first colon separates the provider from the model.
    assert_eq!(parse_model("openai:llama3:8b"), Ok("llama3:8b"));
}

#[test]
fn rejects_other_providers() {
    for model in ["ollama:llama3", "gemini:flash", "OpenAI:auto", "auto", ""] {
        assert_eq!(
            parse_model(model),
            Err(NodeError::ProviderError("unsupported provider".into())),
            "{model:?}"
        );
    }
}

#[test]
fn rejects_empty_model_name() {
    assert!(matches!(
        parse_model("openai:"),
        Err(NodeError::ValidationError(_))
    ));
}

#[tokio::test]
async fn rig_rejects_unsupported_provider() {
    let result = RigNodeExecutor::new()
        .execute(
            &node("ollama:llama3"),
            &HashMap::new(),
            &RunContext::default(),
        )
        .await;
    assert_eq!(
        result,
        Err(NodeError::ProviderError("unsupported provider".into()))
    );
}

#[tokio::test]
async fn rig_rejects_tools_that_were_not_loaded() {
    let mut spec = node("openai:auto");
    spec.agent
        .tools
        .push(ToolSpec::new("search", "Search a list", "search.wasm"));
    let expected = if cfg!(feature = "wasm-tools") {
        "the files of tool `search` were not read; call `Dag::load_tools` first"
    } else {
        "tool `search` needs the `wasm-tools` feature; rebuild with `--features wasm-tools`"
    };
    let result = RigNodeExecutor::new()
        .execute(&spec, &HashMap::new(), &RunContext::default())
        .await;
    assert_eq!(result, Err(NodeError::ValidationError(expected.into())));
}

#[tokio::test]
async fn rig_reports_missing_api_key() {
    // No other test reads these variables.
    std::env::remove_var("FREELLMAPI_API_KEY");
    std::env::remove_var("DAG_AGENT_API_KEY");
    let result = RigNodeExecutor::new()
        .execute(
            &node("openai:auto"),
            &HashMap::new(),
            &RunContext::default(),
        )
        .await;
    assert_eq!(
        result,
        Err(NodeError::ProviderError(
            "environment variable DAG_AGENT_API_KEY is not set".into()
        ))
    );
}
