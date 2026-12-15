//! A node executor with canned outputs, for tests.

use std::collections::HashMap;

use async_trait::async_trait;

use crate::config::NodeSpec;
use crate::engine::{NodeError, NodeExecutor};

/// Returns a fixed string for each node ID without calling an LLM.
#[derive(Debug, Clone, Default)]
pub struct MockNodeExecutor {
    responses: HashMap<String, String>,
}

impl MockNodeExecutor {
    /// Creates an executor from `(node ID, output)` pairs.
    pub fn new<K, V>(responses: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: Into<String>,
        V: Into<String>,
    {
        Self {
            responses: responses
                .into_iter()
                .map(|(id, output)| (id.into(), output.into()))
                .collect(),
        }
    }
}

#[async_trait]
impl NodeExecutor for MockNodeExecutor {
    /// Returns the output configured for `spec.id`, or
    /// [`NodeError::ValidationError`] if there is none.
    async fn execute(
        &self,
        spec: &NodeSpec,
        _inputs: &HashMap<String, String>,
    ) -> Result<String, NodeError> {
        self.responses.get(&spec.id).cloned().ok_or_else(|| {
            NodeError::ValidationError(format!("no mock response for node `{}`", spec.id))
        })
    }
}
