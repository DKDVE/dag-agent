//! Topological sort and concurrent, layer-by-layer execution.

mod error;

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use futures::future::join_all;

use crate::config::NodeSpec;
use crate::state::RunContext;

pub use error::{EngineError, NodeError};

/// Runs a single node. Implementations must be safe to call concurrently.
#[async_trait]
pub trait NodeExecutor: Send + Sync {
    /// Runs `spec` and returns its output.
    ///
    /// `inputs` maps each ID in `spec.inputs` to the output of that node. `ctx`
    /// is the same for every node of a run.
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<String, NodeError>;
}

/// The output of one completed node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeOutput {
    /// ID of the node that produced the output.
    pub node_id: String,
    /// Text returned by the node.
    pub output: String,
}

/// Groups `nodes` into layers whose members can run concurrently.
///
/// Each node is placed in the earliest layer after all of its inputs. Nodes
/// within a layer keep their declaration order, so the result is deterministic.
///
/// Node IDs are expected to be unique, as [`Dag::from_toml`] guarantees. Inputs
/// that name no node do not affect ordering; [`execute`] reports them.
///
/// [`Dag::from_toml`]: crate::config::Dag::from_toml
///
/// # Errors
///
/// Returns [`EngineError::CycleDetected`] if the inputs form a cycle.
pub fn topological_sort(nodes: &[NodeSpec]) -> Result<Vec<Vec<&NodeSpec>>, EngineError> {
    let index: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.id.as_str(), i))
        .collect();

    // Edges by position: producers of each node, and the reverse.
    let producers: Vec<Vec<usize>> = nodes
        .iter()
        .map(|node| {
            let known = node.inputs.iter().filter_map(|id| index.get(id.as_str()));
            known.copied().collect()
        })
        .collect();
    let mut consumers = vec![Vec::new(); nodes.len()];
    for (consumer, inputs) in producers.iter().enumerate() {
        for &producer in inputs {
            consumers[producer].push(consumer);
        }
    }

    // Number of inputs of each node not yet placed in a layer.
    let mut pending: Vec<usize> = producers.iter().map(Vec::len).collect();
    let mut ready: Vec<usize> = (0..nodes.len()).filter(|&i| pending[i] == 0).collect();
    let mut layers = Vec::new();

    while !ready.is_empty() {
        let mut next = Vec::new();
        for &producer in &ready {
            for &consumer in &consumers[producer] {
                pending[consumer] -= 1;
                if pending[consumer] == 0 {
                    next.push(consumer);
                }
            }
        }
        next.sort_unstable();
        layers.push(ready.iter().map(|&i| &nodes[i]).collect());
        ready = next;
    }

    match pending.iter().position(|&count| count > 0) {
        Some(start) => Err(EngineError::CycleDetected {
            path: find_cycle(nodes, &producers, &pending, start),
        }),
        None => Ok(layers),
    }
}

/// Returns a cycle reachable from `start`, a node that could not be scheduled.
///
/// Every unscheduled node has an unscheduled input, so following those inputs
/// must eventually revisit a node.
fn find_cycle(
    nodes: &[NodeSpec],
    producers: &[Vec<usize>],
    pending: &[usize],
    start: usize,
) -> Vec<String> {
    let mut walk = vec![start];
    let mut current = start;
    while let Some(&producer) = producers[current].iter().find(|&&i| pending[i] > 0) {
        let seen = walk.iter().position(|&i| i == producer);
        walk.push(producer);
        if let Some(first) = seen {
            walk.drain(..first);
            break;
        }
        current = producer;
    }
    // The walk runs from consumer to producer; reverse it into data-flow order.
    walk.iter().rev().map(|&i| nodes[i].id.clone()).collect()
}

/// Runs `layers` in order, with all nodes of a layer running concurrently.
///
/// Each node receives the outputs of the nodes listed in its `inputs`, which
/// may come from any earlier layer, as well as `ctx`. It is limited to its
/// `budget.timeout_ms`. Outputs are returned in layer order, regardless of which
/// node finishes first.
///
/// # Errors
///
/// Returns [`EngineError::Timeout`] if a node exceeds its time limit, or
/// [`EngineError::NodeFailed`] if it returns an error or an input has not been
/// produced by an earlier layer. A failing layer still runs to completion, and
/// the error of its first failing node in layer order is returned. Later layers
/// are not started.
pub async fn execute(
    layers: &[Vec<&NodeSpec>],
    executor: &dyn NodeExecutor,
    ctx: &RunContext,
) -> Result<Vec<NodeOutput>, EngineError> {
    let mut outputs: Vec<NodeOutput> = Vec::new();
    for layer in layers {
        let results = join_all(
            layer
                .iter()
                .map(|spec| run_node(spec, &outputs, executor, ctx)),
        )
        .await;
        let completed = results.into_iter().collect::<Result<Vec<_>, _>>()?;
        outputs.extend(completed);
    }
    Ok(outputs)
}

/// Runs one node with the outputs it depends on, enforcing its time limit.
async fn run_node(
    spec: &NodeSpec,
    completed: &[NodeOutput],
    executor: &dyn NodeExecutor,
    ctx: &RunContext,
) -> Result<NodeOutput, EngineError> {
    let failed = |source| EngineError::NodeFailed {
        node: spec.id.clone(),
        source,
    };

    let mut inputs = HashMap::with_capacity(spec.inputs.len());
    for id in &spec.inputs {
        let Some(input) = completed.iter().find(|output| output.node_id == *id) else {
            return Err(failed(NodeError::ValidationError(format!(
                "input `{id}` has not been produced by an earlier layer"
            ))));
        };
        inputs.insert(id.clone(), input.output.clone());
    }

    let timeout_ms = spec.budget.timeout_ms;
    let run = executor.execute(spec, &inputs, ctx);
    match tokio::time::timeout(Duration::from_millis(timeout_ms), run).await {
        Ok(Ok(output)) => Ok(NodeOutput {
            node_id: spec.id.clone(),
            output,
        }),
        Ok(Err(source)) => Err(failed(source)),
        Err(_) => Err(EngineError::Timeout {
            node: spec.id.clone(),
            timeout_ms,
        }),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tokio::sync::{Barrier, Mutex};

    use super::*;
    use crate::config::{AgentSpec, NodeBudget};

    fn node(id: &str, inputs: &[&str]) -> NodeSpec {
        NodeSpec {
            id: id.into(),
            agent: AgentSpec {
                model: "openai:auto".into(),
                preamble: "p".into(),
                tools: vec![],
            },
            inputs: inputs.iter().map(|&input| input.into()).collect(),
            budget: NodeBudget::default(),
        }
    }

    fn fan_out() -> Vec<NodeSpec> {
        vec![
            node("merge", &["left", "right"]),
            node("left", &["root"]),
            node("right", &["root"]),
            node("root", &[]),
        ]
    }

    fn ids<'a>(layers: &[Vec<&'a NodeSpec>]) -> Vec<Vec<&'a str>> {
        layers
            .iter()
            .map(|layer| layer.iter().map(|n| n.id.as_str()).collect())
            .collect()
    }

    /// Returns `id(input outputs)`, with special behavior for some node IDs.
    #[derive(Default)]
    struct MockExecutor {
        /// If set, `left` and `right` wait here until both are running.
        barrier: Option<Barrier>,
        /// Node IDs in the order they finished.
        finished: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl NodeExecutor for MockExecutor {
        async fn execute(
            &self,
            spec: &NodeSpec,
            inputs: &HashMap<String, String>,
            _ctx: &RunContext,
        ) -> Result<String, NodeError> {
            match (spec.id.as_str(), &self.barrier) {
                ("fail", _) => return Err(NodeError::ProviderError("boom".into())),
                ("hang", _) => std::future::pending().await,
                ("left", Some(barrier)) => {
                    barrier.wait().await;
                    // Make `left` finish after `right`.
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                ("right", Some(barrier)) => {
                    barrier.wait().await;
                }
                _ => {}
            }
            self.finished.lock().await.push(spec.id.clone());
            let args: Vec<&str> = spec.inputs.iter().map(|id| inputs[id].as_str()).collect();
            Ok(format!("{}({})", spec.id, args.join(",")))
        }
    }

    #[test]
    fn linear_dag_has_one_node_per_layer() -> Result<(), EngineError> {
        let nodes = [node("a", &[]), node("b", &["a"]), node("c", &["b"])];
        assert_eq!(ids(&topological_sort(&nodes)?), [["a"], ["b"], ["c"]]);
        Ok(())
    }

    #[test]
    fn fan_out_groups_parallel_nodes() -> Result<(), EngineError> {
        let nodes = fan_out();
        assert_eq!(
            ids(&topological_sort(&nodes)?),
            [vec!["root"], vec!["left", "right"], vec!["merge"]]
        );
        Ok(())
    }

    #[test]
    fn cyclic_dag_is_rejected() {
        // `tail` is blocked by the cycle but is not part of it.
        let nodes = [
            node("tail", &["a"]),
            node("a", &["c"]),
            node("b", &["a"]),
            node("c", &["b"]),
        ];
        let result = topological_sort(&nodes);
        assert!(
            matches!(&result, Err(EngineError::CycleDetected { path }) if path == &["a", "b", "c", "a"]),
            "{result:?}"
        );
    }

    #[test]
    fn self_reference_is_rejected() {
        let nodes = [node("a", &["a"])];
        let result = topological_sort(&nodes);
        assert!(
            matches!(&result, Err(EngineError::CycleDetected { path }) if path == &["a", "a"]),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn execute_runs_layer_concurrently_and_keeps_order() -> Result<(), EngineError> {
        let nodes = fan_out();
        let executor = MockExecutor {
            barrier: Some(Barrier::new(2)),
            ..MockExecutor::default()
        };
        // Without concurrency, `left` would wait at the barrier until it times out.
        let outputs = execute(
            &topological_sort(&nodes)?,
            &executor,
            &RunContext::default(),
        )
        .await?;

        let outputs: Vec<(&str, &str)> = outputs
            .iter()
            .map(|o| (o.node_id.as_str(), o.output.as_str()))
            .collect();
        assert_eq!(
            outputs,
            [
                ("root", "root()"),
                ("left", "left(root())"),
                ("right", "right(root())"),
                ("merge", "merge(left(root()),right(root()))"),
            ]
        );
        assert_eq!(
            *executor.finished.lock().await,
            ["root", "right", "left", "merge"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn execute_passes_outputs_across_layers() -> Result<(), EngineError> {
        let nodes = [node("a", &[]), node("b", &["a"]), node("c", &["a", "b"])];
        let outputs = execute(
            &topological_sort(&nodes)?,
            &MockExecutor::default(),
            &RunContext::default(),
        )
        .await?;
        assert_eq!(
            outputs.last().map(|o| o.output.as_str()),
            Some("c(a(),b(a()))")
        );
        Ok(())
    }

    #[tokio::test]
    async fn execute_stops_after_failed_layer() -> Result<(), EngineError> {
        let nodes = [node("fail", &[]), node("ok", &[]), node("next", &["ok"])];
        let executor = MockExecutor::default();
        let result = execute(
            &topological_sort(&nodes)?,
            &executor,
            &RunContext::default(),
        )
        .await;
        assert!(
            matches!(
                &result,
                Err(EngineError::NodeFailed { node, source: NodeError::ProviderError(_) })
                    if node == "fail"
            ),
            "{result:?}"
        );
        assert_eq!(*executor.finished.lock().await, ["ok"]);
        Ok(())
    }

    #[tokio::test]
    async fn execute_enforces_time_limit() -> Result<(), EngineError> {
        let mut nodes = [node("hang", &[])];
        nodes[0].budget.timeout_ms = 5;
        let result = execute(
            &topological_sort(&nodes)?,
            &MockExecutor::default(),
            &RunContext::default(),
        )
        .await;
        assert!(
            matches!(&result, Err(EngineError::Timeout { node, timeout_ms: 5 }) if node == "hang"),
            "{result:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn execute_rejects_missing_input() -> Result<(), EngineError> {
        let nodes = [node("a", &["ghost"])];
        let result = execute(
            &topological_sort(&nodes)?,
            &MockExecutor::default(),
            &RunContext::default(),
        )
        .await;
        assert!(
            matches!(
                &result,
                Err(EngineError::NodeFailed { node, source: NodeError::ValidationError(_) })
                    if node == "a"
            ),
            "{result:?}"
        );
        Ok(())
    }

    /// Builds nodes `0..n` with an edge `i -> j` wherever `edge(i, j)` is true.
    fn graph(n: usize, edge: impl Fn(usize, usize) -> bool) -> Vec<NodeSpec> {
        (0..n)
            .map(|j| {
                let inputs: Vec<String> = (0..n)
                    .filter(|&i| edge(i, j))
                    .map(|i| i.to_string())
                    .collect();
                let inputs: Vec<&str> = inputs.iter().map(String::as_str).collect();
                node(&j.to_string(), &inputs)
            })
            .collect()
    }

    proptest! {
        /// In a random DAG, every node appears once, in the layer right after
        /// its latest input.
        #[test]
        fn layers_respect_dependencies(
            rank in Just((0..10usize).collect::<Vec<_>>()).prop_shuffle(),
            edges in prop::collection::vec(any::<bool>(), 100),
        ) {
            let nodes = graph(10, |i, j| rank[i] < rank[j] && edges[i * 10 + j]);
            let layers = topological_sort(&nodes)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;

            let layer_of: HashMap<&str, usize> = layers
                .iter()
                .enumerate()
                .flat_map(|(i, layer)| layer.iter().map(move |n| (n.id.as_str(), i)))
                .collect();
            prop_assert_eq!(layers.iter().map(Vec::len).sum::<usize>(), nodes.len());
            prop_assert_eq!(layer_of.len(), nodes.len());
            for n in &nodes {
                let expected = n.inputs.iter().map(|i| layer_of[i.as_str()] + 1).max();
                prop_assert_eq!(layer_of[n.id.as_str()], expected.unwrap_or(0));
            }
        }

        /// Any graph containing a ring is rejected, and the reported path is a
        /// real cycle.
        #[test]
        fn cycles_are_always_rejected(
            ring in 1..10usize,
            edges in prop::collection::vec(any::<bool>(), 100),
        ) {
            let nodes = graph(10, |i, j| {
                edges[i * 10 + j] || (i < ring && j == (i + 1) % ring)
            });
            let Err(EngineError::CycleDetected { path }) = topological_sort(&nodes) else {
                return Err(TestCaseError::fail("cycle was not detected"));
            };
            prop_assert!(path.len() >= 2);
            prop_assert_eq!(path.first(), path.last());
            for pair in path.windows(2) {
                let consumer = nodes.iter().find(|n| n.id == pair[1]);
                prop_assert!(consumer.is_some_and(|n| n.inputs.contains(&pair[0])));
            }
        }
    }
}
