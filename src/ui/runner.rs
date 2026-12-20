//! Runs the pipeline in the background and reports its progress.

use std::collections::HashMap;
use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use dag_agent::config::NodeSpec;
use dag_agent::engine::{self, EngineError, NodeError, NodeExecutor, NodeResponse};
use dag_agent::nodes::user_message;
use dag_agent::replay::{CachedExecutor, ResponseCache};
use dag_agent::state::RunContext;

/// A change in the state of a run.
#[derive(Debug)]
pub(super) enum Progress {
    /// A node was sent its prompt.
    Started { node_id: String, prompt: String },
    /// A node returned. Nodes cancelled by their time limit never report this.
    Finished {
        node_id: String,
        result: Result<NodeResponse, NodeError>,
        duration: Duration,
    },
    /// The run ended, with a message if it failed. Always the last report.
    RunFinished(Result<(), String>),
}

/// Starts a run in a tokio task. Must be called from within a tokio runtime.
///
/// If `check` is given, the run only starts once every line of that cache file
/// is known to be readable, so a live run never appends to a file written by a
/// newer dag-agent.
pub(super) fn spawn(
    nodes: Vec<NodeSpec>,
    executor: Box<dyn NodeExecutor>,
    ctx: Arc<RunContext>,
    check: Option<ResponseCache>,
) -> UnboundedReceiver<Progress> {
    let (sender, receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        if let Some(cache) = check {
            if let Err(error) = cache.check_version().await {
                // Sending only fails once the UI has closed.
                let _ = sender.send(Progress::RunFinished(Err(describe(&error))));
                return;
            }
        }
        let executor = ProgressExecutor {
            inner: executor,
            sender,
        };
        let result = run(&nodes, &executor, &ctx).await.map_err(|e| describe(&e));
        executor.report(Progress::RunFinished(result));
    });
    receiver
}

async fn run(
    nodes: &[NodeSpec],
    executor: &dyn NodeExecutor,
    ctx: &RunContext,
) -> Result<(), EngineError> {
    let layers = engine::topological_sort(nodes)?;
    engine::execute(&layers, executor, ctx).await?;
    Ok(())
}

/// Returns an error's message followed by those of its causes.
pub(super) fn describe(error: &dyn Error) -> String {
    let mut message = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        message.push_str(&format!(": {error}"));
        cause = error.source();
    }
    message
}

/// Returns an executor that calls `live` for every node and records the
/// responses in `cache`.
pub(super) fn live_executor(
    live: Arc<dyn NodeExecutor>,
    cache: ResponseCache,
) -> Box<dyn NodeExecutor> {
    Box::new(RecordingExecutor { inner: live, cache })
}

/// Returns an executor that only returns responses found in `cache`.
pub(super) fn replay_executor(cache: ResponseCache) -> Box<dyn NodeExecutor> {
    Box::new(CachedExecutor::new(Box::new(OfflineExecutor), cache))
}

/// Reports when each node starts and finishes.
struct ProgressExecutor {
    inner: Box<dyn NodeExecutor>,
    sender: UnboundedSender<Progress>,
}

impl ProgressExecutor {
    fn report(&self, progress: Progress) {
        // Sending only fails once the UI has closed and no one is listening.
        let _ = self.sender.send(progress);
    }
}

#[async_trait]
impl NodeExecutor for ProgressExecutor {
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        self.report(Progress::Started {
            node_id: spec.id.clone(),
            prompt: user_message(spec, inputs, ctx)?,
        });
        let started = Instant::now();
        let result = self.inner.execute(spec, inputs, ctx).await;
        self.report(Progress::Finished {
            node_id: spec.id.clone(),
            result: result.clone(),
            duration: started.elapsed(),
        });
        result
    }
}

/// Records every response without reading earlier ones.
///
/// [`CachedExecutor`] would answer a second live run from the first one's
/// responses. Since the latest entry for a key wins, a replay returns the
/// responses of the most recent run.
struct RecordingExecutor {
    inner: Arc<dyn NodeExecutor>,
    cache: ResponseCache,
}

#[async_trait]
impl NodeExecutor for RecordingExecutor {
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        let key = ResponseCache::key_for(spec, inputs, ctx)?;
        let response = self.inner.execute(spec, inputs, ctx).await?;
        self.cache.put(key, &response).await?;
        Ok(response)
    }
}

/// Stands in for the provider during a replay, so a cache miss is an error
/// rather than a live call.
struct OfflineExecutor;

#[async_trait]
impl NodeExecutor for OfflineExecutor {
    async fn execute(
        &self,
        _spec: &NodeSpec,
        _inputs: &HashMap<String, String>,
        _ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        Err(NodeError::ProviderError(
            "no cached response for this input. Press r to run it live.".into(),
        ))
    }
}
