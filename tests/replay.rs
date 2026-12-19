//! Tests that cached responses replace calls to the wrapped executor.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use dag_agent::config::{AgentSpec, NodeBudget, NodeSpec};
use dag_agent::engine::{NodeError, NodeExecutor, NodeResponse};
use dag_agent::nodes::MockNodeExecutor;
use dag_agent::replay::{CachedExecutor, ResponseCache};
use dag_agent::state::RunContext;

/// Counts the calls made to a [`MockNodeExecutor`].
struct CountingExecutor {
    inner: MockNodeExecutor,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl NodeExecutor for CountingExecutor {
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.execute(spec, inputs, ctx).await
    }
}

fn writer() -> NodeSpec {
    NodeSpec {
        id: "writer".into(),
        agent: AgentSpec {
            model: "openai:auto".into(),
            preamble: "p".into(),
            tools: vec![],
            providers: vec![],
            model_overrides: Default::default(),
        },
        inputs: vec!["researcher".into()],
        budget: NodeBudget::default(),
    }
}

fn inputs(text: &str) -> HashMap<String, String> {
    HashMap::from([("researcher".into(), text.into())])
}

/// Returns an executor that caches in `path`, and its count of uncached calls.
fn cached_mock(path: &std::path::Path) -> (CachedExecutor, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let inner = CountingExecutor {
        inner: MockNodeExecutor::new([("writer", "draft")]),
        calls: Arc::clone(&calls),
    };
    let cache = ResponseCache::new(path.to_path_buf());
    (CachedExecutor::new(Box::new(inner), cache), calls)
}

#[tokio::test]
async fn repeated_call_is_served_from_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs/run.jsonl");
    let (executor, calls) = cached_mock(&path);
    let (spec, notes) = (writer(), inputs("notes"));

    assert_eq!(
        executor
            .execute(&spec, &notes, &RunContext::default())
            .await,
        Ok("draft".into())
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        executor
            .execute(&spec, &notes, &RunContext::default())
            .await,
        Ok("draft".into())
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let contents = std::fs::read_to_string(&path).unwrap();
    assert_eq!(contents.lines().count(), 1);
    let entry: serde_json::Value = serde_json::from_str(&contents).unwrap();
    assert_eq!(
        entry["key"],
        ResponseCache::key(
            "writer",
            "## researcher\n\nnotes",
            &spec.agent.model,
            &spec.agent.preamble,
            spec.budget.max_tokens,
            None,
        )
    );
    assert_eq!(entry["node_id"], "writer");
    assert_eq!(entry["response"], "draft");
    let ts = entry["ts"].as_str().unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(ts).is_ok(), "{ts}");

    // A new executor on the same file, as in a later run, also hits the cache.
    let (rerun, rerun_calls) = cached_mock(&path);
    assert_eq!(
        rerun.execute(&spec, &notes, &RunContext::default()).await,
        Ok("draft".into())
    );
    assert_eq!(rerun_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn changed_input_misses_cache() {
    let dir = tempfile::tempdir().unwrap();
    let (executor, calls) = cached_mock(&dir.path().join("run.jsonl"));
    let spec = writer();

    executor
        .execute(&spec, &inputs("notes"), &RunContext::default())
        .await
        .unwrap();
    executor
        .execute(&spec, &inputs("new notes"), &RunContext::default())
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn changed_document_misses_cache() {
    let dir = tempfile::tempdir().unwrap();
    let (executor, calls) = cached_mock(&dir.path().join("run.jsonl"));
    let (spec, notes) = (writer(), inputs("notes"));

    for (document, expected_calls) in [("paper", 1), ("other paper", 2), ("paper", 2)] {
        let ctx = RunContext {
            document: Some(document.into()),
        };
        executor.execute(&spec, &notes, &ctx).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), expected_calls, "{document}");
    }
}

#[tokio::test]
async fn errors_are_not_cached() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.jsonl");
    let (executor, calls) = cached_mock(&path);
    let mut spec = writer();
    spec.id = "unknown".into();

    for _ in 0..2 {
        let result = executor
            .execute(&spec, &inputs("notes"), &RunContext::default())
            .await;
        assert!(matches!(result, Err(NodeError::ValidationError(_))));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(!path.exists());
}
