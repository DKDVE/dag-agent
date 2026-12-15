//! Errors produced while storing cached responses.

use thiserror::Error;

use crate::engine::NodeError;

/// Reasons a response cannot be stored in the cache.
#[derive(Debug, Error)]
pub enum ReplayError {
    /// The cache file or its directory could not be written.
    #[error("cache I/O error: {0}")]
    IoError(#[from] std::io::Error),

    /// The cache entry could not be serialized.
    #[error("cache JSON error: {0}")]
    JsonError(#[from] serde_json::Error),
}

impl From<ReplayError> for NodeError {
    /// Reports a cache failure as [`NodeError::ProviderError`], the closest
    /// variant: the node's response could not be obtained and recorded.
    fn from(error: ReplayError) -> Self {
        Self::ProviderError(error.to_string())
    }
}
