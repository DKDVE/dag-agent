//! Data shown by the terminal UI.

use std::time::{Duration, Instant};

/// What the UI is currently doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Showing the pipeline; no run is in progress.
    Idle,
    /// The pipeline is executing and node statuses update live.
    Running,
    /// A run has finished, successfully or not, and its results are shown.
    Done,
    /// Comparing the last two successful runs.
    Diff,
    /// The pipeline file is open in `$EDITOR`.
    Editing,
}

impl Mode {
    /// Returns the name shown in the status bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Running => "RUNNING",
            Self::Done => "DONE",
            Self::Diff => "DIFF",
            Self::Editing => "EDITING",
        }
    }
}

/// How far a node has got in the current run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeStatus {
    /// The node has not started.
    Pending,
    /// The node is executing.
    Running,
    /// The node returned an output.
    Done,
    /// The node returned an error or ran out of time.
    Failed,
}

impl NodeStatus {
    /// Returns the name shown in the DAG panel.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

/// One node's part in a run.
#[derive(Debug, Clone)]
pub struct NodeRun {
    /// ID of the node.
    pub node_id: String,
    /// How far the node has got.
    pub status: NodeStatus,
    /// The prompt sent to the node, once it has started.
    pub input: Option<String>,
    /// The node's response, or the error message if it failed.
    pub output: Option<String>,
    /// When the node started, once it has.
    pub started: Option<Instant>,
    /// How long the node took, once it has finished.
    pub duration: Option<Duration>,
    /// How many times the node's LLM call was retried in this run.
    pub retries: u32,
    /// The fallback provider that served the node, if one did.
    pub served_by: Option<String>,
}

impl NodeRun {
    /// Creates the record of a node that has not started.
    pub fn pending(node_id: &str) -> Self {
        Self {
            node_id: node_id.to_owned(),
            status: NodeStatus::Pending,
            input: None,
            output: None,
            started: None,
            duration: None,
            retries: 0,
            served_by: None,
        }
    }

    /// Returns the final duration, or the time elapsed so far while running.
    pub fn elapsed(&self) -> Option<Duration> {
        self.duration
            .or_else(|| self.started.map(|started| started.elapsed()))
    }
}

/// A successful run, kept for comparison.
#[derive(Debug, Clone)]
pub struct RunResult {
    /// The nodes in the order they were declared.
    pub nodes: Vec<NodeRun>,
    /// Whether the responses came from the cache.
    pub replay: bool,
}

impl RunResult {
    /// Returns the output of the node called `node_id`, if it was in this run.
    pub fn output(&self, node_id: &str) -> Option<&str> {
        let node = self.nodes.iter().find(|node| node.node_id == node_id)?;
        node.output.as_deref()
    }
}

/// Text that temporarily replaces the selected node in the output panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// Panel title.
    pub title: String,
    /// Panel contents.
    pub text: String,
}
