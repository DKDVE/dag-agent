//! Errors produced while scheduling and running a pipeline.

use thiserror::Error;

/// Reasons a pipeline run can fail.
#[derive(Debug, Error)]
pub enum EngineError {
    /// The node inputs form a cycle, so no execution order exists.
    #[error("cycle detected: {}", path.join(" -> "))]
    CycleDetected {
        /// Node IDs along the cycle in data-flow order; first and last are equal.
        path: Vec<String>,
    },

    /// A node returned an error or could not be started.
    #[error("node `{node}` failed")]
    NodeFailed {
        /// ID of the failing node.
        node: String,
        /// Why the node failed.
        source: NodeError,
    },

    /// A node exceeded the wall-clock limit in its budget.
    #[error("node `{node}` timed out after {timeout_ms} ms")]
    Timeout {
        /// ID of the node that timed out.
        node: String,
        /// The limit that was exceeded, in milliseconds.
        timeout_ms: u64,
    },
}

/// Reasons a single node can fail.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum NodeError {
    /// The node used up its token or tool-call budget.
    #[error("budget exhausted: {0}")]
    BudgetExhausted(String),

    /// An operation inside the node timed out.
    #[error("timed out: {0}")]
    Timeout(String),

    /// The LLM provider returned an error.
    #[error("provider error: {0}")]
    ProviderError(String),

    /// The node's inputs or output are invalid.
    #[error("validation error: {0}")]
    ValidationError(String),

    /// The node takes part in a dependency cycle.
    #[error("cycle detected: {0}")]
    CycleDetected(String),
}
