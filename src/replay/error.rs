//! Errors produced while reading and storing cached responses.

use std::path::PathBuf;

use thiserror::Error;

use crate::engine::NodeError;

/// Reasons the cache file cannot be read or a response cannot be stored in it.
#[derive(Debug, Error)]
pub enum ReplayError {
    /// The cache file or its directory could not be written.
    #[error("cache I/O error: {0}")]
    IoError(#[from] std::io::Error),

    /// The cache entry could not be serialized.
    #[error("cache JSON error: {0}")]
    JsonError(#[from] serde_json::Error),

    /// A line of the cache file was written by a newer dag-agent, in a format
    /// this one cannot read.
    #[error(
        "cache file `{}` line {line} has format version {found}, but this dag-agent \
         reads versions up to {supported}; upgrade dag-agent to read it",
        path.display()
    )]
    NewerVersion {
        /// The cache file.
        path: PathBuf,
        /// The line's number in the file, counted from 1.
        line: usize,
        /// The format version of the line.
        found: u32,
        /// The highest format version this dag-agent reads.
        supported: u32,
    },
}

/// Reasons one line of a cache file cannot be read.
#[derive(Debug, Error)]
pub enum LineError {
    /// The line has a format version newer than this dag-agent reads.
    #[error("cache line has format version {found}, which is newer than this dag-agent reads")]
    Newer {
        /// The format version of the line.
        found: u32,
    },

    /// The line is not a valid cache entry, such as one cut short by a crash.
    #[error("malformed cache line: {0}")]
    Malformed(#[source] serde_json::Error),
}

impl From<ReplayError> for NodeError {
    /// Reports a cache file written by a newer dag-agent as
    /// [`NodeError::ValidationError`], since the input file is at fault, with
    /// the whole message so the user sees how to fix it.
    ///
    /// Any other cache failure becomes [`NodeError::ProviderError`], the closest
    /// variant: the node's response could not be obtained and recorded.
    fn from(error: ReplayError) -> Self {
        match error {
            ReplayError::NewerVersion { .. } => Self::ValidationError(error.to_string()),
            ReplayError::IoError(_) | ReplayError::JsonError(_) => {
                Self::ProviderError(error.to_string())
            }
        }
    }
}
