//! Errors that end the terminal UI.

use thiserror::Error;

use dag_agent::config::ConfigError;

/// Reasons the terminal UI can fail to start or keep running.
#[derive(Debug, Error)]
pub enum UiError {
    /// The terminal could not be set up, read from or drawn to.
    #[error("terminal I/O error")]
    Terminal(#[from] std::io::Error),

    /// The pipeline could not be loaded at startup.
    #[error("could not load the pipeline")]
    Config(#[from] ConfigError),
}
