//! End-to-end test: a linear pipeline runs once, then replays from its cache.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use dag_agent::config::{AgentSpec, NodeBudget, NodeSpec};
use dag_agent::engine::{
    execute, topological_sort, NodeError, NodeExecutor, NodeOutput, NodeResponse,
};
use dag_agent::nodes::MockNodeExecutor;
use dag_agent::replay::{CachedExecutor, ResponseCache};
use dag_agent::state::RunContext;
use tokio::sync::Mutex;

/// Node ID and inputs of each call that reached the mock.
type Calls = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

/// Records the calls made to a [`MockNodeExecutor`], which ignores its inputs.
struct RecordingExecutor {
    inner: MockNodeExecutor,
    calls: Calls,
}

#[async_trait]
impl NodeExecutor for RecordingExecutor {
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        let call = (spec.id.clone(), inputs.clone());
        self.calls.lock().await.push(call);
        self.inner.execute(spec, inputs, ctx).await
    }
}

fn node(id: &str, inputs: &[&str]) -> NodeSpec {
    NodeSpec {
        id: id.into(),
        agent: AgentSpec {
            model: "openai:auto".into(),
            preamble: "p".into(),
            tools: vec![],
            providers: vec![],
            model_overrides: Default::default(),
        },
        inputs: inputs.iter().map(|&input| input.into()).collect(),
        budget: NodeBudget::default(),
    }
}

/// Runs `nodes` with a new executor caching in `cache`. Returns the outputs and
/// the calls that were not served from the cache.
async fn run(nodes: &[NodeSpec], cache: &Path) -> (Vec<NodeOutput>, Calls) {
    let calls = Calls::default();
    let mock = RecordingExecutor {
        inner: MockNodeExecutor::new([
            ("researcher", "notes"),
            ("writer", "draft"),
            ("critic", "critique"),
        ]),
        calls: Arc::clone(&calls),
    };
    let cache = ResponseCache::new(cache.to_path_buf());
    let executor = CachedExecutor::new(Box::new(mock), cache);
    let layers = topological_sort(nodes).unwrap();
    let outputs = execute(&layers, &executor, &RunContext::default())
        .await
        .unwrap();
    (outputs, calls)
}

#[tokio::test]
async fn linear_pipeline_runs_then_replays_from_cache() {
    // Declared out of order, so the order below comes from the sort.
    let nodes = [
        node("critic", &["writer"]),
        node("researcher", &[]),
        node("writer", &["researcher"]),
    ];
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("run.jsonl");

    let (first, calls) = run(&nodes, &cache).await;
    let pairs: Vec<(&str, &str)> = first
        .iter()
        .map(|o| (o.node_id.as_str(), o.output.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("researcher", "notes"),
            ("writer", "draft"),
            ("critic", "critique"),
        ]
    );

    let input = |id: &str, text: &str| HashMap::from([(id.to_owned(), text.to_owned())]);
    assert_eq!(
        *calls.lock().await,
        [
            ("researcher".to_owned(), HashMap::new()),
            ("writer".to_owned(), input("researcher", "notes")),
            ("critic".to_owned(), input("writer", "draft")),
        ]
    );

    let (second, calls) = run(&nodes, &cache).await;
    assert_eq!(second, first);
    assert!(calls.lock().await.is_empty(), "replay called the mock");
}
