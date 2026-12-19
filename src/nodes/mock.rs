//! A node executor with canned outputs, for tests.

use std::collections::HashMap;

use async_trait::async_trait;

use crate::config::NodeSpec;
use crate::engine::{NodeError, NodeExecutor, NodeResponse};
use crate::state::RunContext;

use super::llm::document_section;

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
    ///
    /// If an LLM would be shown the run's source document for this node, the
    /// document is appended to the output.
    async fn execute(
        &self,
        spec: &NodeSpec,
        _inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        let response = self.responses.get(&spec.id).ok_or_else(|| {
            NodeError::ValidationError(format!("no mock response for node `{}`", spec.id))
        })?;
        Ok(NodeResponse::new(match document_section(spec, ctx) {
            Some(section) => format!("{response}\n\n{section}"),
            None => response.clone(),
        }))
    }
}
