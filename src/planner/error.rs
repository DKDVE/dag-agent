//! Errors produced while generating or refining a pipeline.

use thiserror::Error;

use dag_agent::config::ConfigError;
use dag_agent::engine::NodeError;

/// Reasons [`Planner::plan`](super::Planner::plan) gives no pipeline.
#[derive(Debug, Error)]
pub enum PlanError {
    /// The goal or the instruction is blank; no model call was made.
    #[error("the {what} is empty")]
    Empty {
        /// What is blank: `goal` or `instruction`.
        what: &'static str,
    },

    /// An attempt ended in an executor error, which stops the loop at once.
    #[error("attempt {attempt} failed")]
    Executor {
        /// 1-based number of the attempt.
        attempt: u32,
        /// The executor's error.
        #[source]
        source: NodeError,
    },

    /// Every attempt's answer failed validation.
    #[error("the generated pipeline is still invalid after {attempts} attempts")]
    Invalid {
        /// Number of attempts made, each one a model call.
        attempts: u32,
        /// Why the last answer was rejected.
        #[source]
        source: ConfigError,
    },

    /// The provider sections of a refined file could not be put back into
    /// a valid answer. This is a bug, never the model's doing, so it is not
    /// sent to the model.
    #[error("could not restore the input's provider sections: {reason}")]
    Restore {
        /// What went wrong.
        reason: String,
    },
}
