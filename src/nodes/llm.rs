//! A node executor that calls an OpenAI-compatible LLM endpoint through rig.

use std::collections::HashMap;
use std::env::{self, VarError};
use std::time::Duration;

use async_trait::async_trait;
use rig::completion::FinishReason;
use rig::error::ProviderError;
use rig::providers::openai::{OpenAI, OpenAIConfig};
use rig::run::PromptError;
use rig::AgentBuilder;

use crate::config::NodeSpec;
use crate::engine::{NodeError, NodeExecutor};
use crate::state::RunContext;

const API_KEY_VAR: &str = "FREELLMAPI_API_KEY";
const BASE_URL: &str = "http://localhost:3001/v1";

/// User message for nodes without inputs, since providers require one.
const NO_INPUTS_PROMPT: &str = "Complete the task described in your instructions.";

/// Longest part of a source document that is sent to a model, in characters.
const MAX_DOCUMENT_CHARS: usize = 8000;

/// Runs nodes against the local OpenAI-compatible endpoint.
///
/// The API key is read from `FREELLMAPI_API_KEY` each time a node runs.
///
/// This executor calls the provider directly. It does not cache responses, so
/// callers that need reproducible runs must put a cache in front of it.
#[derive(Debug, Clone, Copy, Default)]
pub struct RigNodeExecutor;

impl RigNodeExecutor {
    /// Creates an executor.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl NodeExecutor for RigNodeExecutor {
    /// Sends the node's preamble and inputs to its model and returns the reply.
    ///
    /// A node without inputs is sent the run's source document instead, if there
    /// is one, cut off after 8000 characters.
    ///
    /// # Errors
    ///
    /// - [`NodeError::ProviderError`] if the provider is unsupported, the API
    ///   key is missing, or the request fails.
    /// - [`NodeError::ValidationError`] if the model name is empty, an input is
    ///   missing, or the node declares tools, which have no implementation yet.
    /// - [`NodeError::BudgetExhausted`] if the reply is cut off at
    ///   `budget.max_tokens` or the tool-call limit is reached.
    /// - [`NodeError::Timeout`] if the call takes longer than `budget.timeout_ms`.
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<String, NodeError> {
        let model = parse_model(&spec.agent.model)?;
        if let Some(tool) = spec.agent.tools.first() {
            return Err(NodeError::ValidationError(format!(
                "tool `{}` has no implementation",
                tool.name
            )));
        }
        let prompt = user_message(spec, inputs, ctx)?;
        let client = build_client()?;

        let budget = &spec.budget;
        // One model call per round of tool calls, plus one for the final answer.
        let max_turns = usize::try_from(budget.max_tool_calls)
            .unwrap_or(usize::MAX)
            .saturating_add(1);
        // Chat Completions rather than rig's default Responses API, which
        // OpenAI-compatible servers often lack.
        let agent = AgentBuilder::new(client.chat(model))
            .preamble(&spec.agent.preamble)
            .max_tokens(u64::from(budget.max_tokens))
            .default_max_turns(max_turns)
            .build();

        let call = agent.prompt(prompt).run();
        let response = tokio::time::timeout(Duration::from_millis(budget.timeout_ms), call)
            .await
            .map_err(|_| NodeError::Timeout(format!("no reply within {} ms", budget.timeout_ms)))?
            .map_err(prompt_error)?;

        let finish_reason = response
            .completion_calls()
            .last()
            .and_then(|call| call.finish_reason.as_ref());
        if finish_reason == Some(&FinishReason::Length) {
            return Err(NodeError::BudgetExhausted(format!(
                "reply was cut off at {} tokens",
                budget.max_tokens
            )));
        }
        Ok(response.output())
    }
}

/// Extracts the model name from a string of the form `openai:<model-name>`.
///
/// # Errors
///
/// Returns [`NodeError::ProviderError`] if the prefix is not `openai:`, or
/// [`NodeError::ValidationError`] if the model name is empty.
pub fn parse_model(model: &str) -> Result<&str, NodeError> {
    let name = model
        .strip_prefix("openai:")
        .ok_or_else(|| NodeError::ProviderError("unsupported provider".into()))?;
    if name.trim().is_empty() {
        return Err(NodeError::ValidationError("model name is empty".into()));
    }
    Ok(name)
}

/// Builds the client for [`BASE_URL`], with the API key from the environment.
fn build_client() -> Result<OpenAI, NodeError> {
    // `VarError`'s own message can contain the key, so it is not passed on.
    let problem = match env::var(API_KEY_VAR) {
        Ok(key) if !key.trim().is_empty() => {
            return Ok(OpenAIConfig::new(key).with_base_url(BASE_URL).client());
        }
        Ok(_) => "is empty",
        Err(VarError::NotPresent) => "is not set",
        Err(VarError::NotUnicode(_)) => "is not valid Unicode",
    };
    Err(NodeError::ProviderError(format!(
        "environment variable {API_KEY_VAR} {problem}"
    )))
}

/// Returns the user message for a node: the source document and the task if the
/// node is [shown the document](document_section), and its inputs otherwise.
pub(crate) fn user_message(
    spec: &NodeSpec,
    inputs: &HashMap<String, String>,
    ctx: &RunContext,
) -> Result<String, NodeError> {
    match document_section(spec, ctx) {
        Some(section) => Ok(format!("{section}\n\nTask: {}", spec.agent.preamble)),
        None => format_inputs(spec, inputs),
    }
}

/// Returns the run's source document under a heading, or `None` if there is no
/// document or the node has inputs.
///
/// A document longer than [`MAX_DOCUMENT_CHARS`] is cut off, with a note.
pub(super) fn document_section(spec: &NodeSpec, ctx: &RunContext) -> Option<String> {
    if !spec.inputs.is_empty() {
        return None;
    }
    let document = ctx.document.as_deref()?;
    // The limit counts characters, so a cut never splits a multi-byte one.
    Some(match document.char_indices().nth(MAX_DOCUMENT_CHARS) {
        Some((end, _)) => format!(
            "Source document:\n{}\n[Document truncated at {MAX_DOCUMENT_CHARS} chars]",
            &document[..end]
        ),
        None => format!("Source document:\n{document}"),
    })
}

/// Formats the node's inputs as one user message, with a heading for each.
///
/// Inputs appear in the order of `spec.inputs`. The iteration order of `inputs`
/// varies between runs and would make the prompt nondeterministic.
pub(crate) fn format_inputs(
    spec: &NodeSpec,
    inputs: &HashMap<String, String>,
) -> Result<String, NodeError> {
    if spec.inputs.is_empty() {
        return Ok(NO_INPUTS_PROMPT.into());
    }
    let sections = spec
        .inputs
        .iter()
        .map(|id| match inputs.get(id) {
            Some(text) => Ok(format!("## {id}\n\n{text}")),
            None => Err(NodeError::ValidationError(format!(
                "input `{id}` is missing"
            ))),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(sections.join("\n\n"))
}

/// Maps a failed rig run to a [`NodeError`].
fn prompt_error(error: PromptError) -> NodeError {
    match error {
        PromptError::MaxTurns { .. } => NodeError::BudgetExhausted(error.to_string()),
        // rig reports a reply that hit the token limit before producing any text
        // only through this message.
        PromptError::Provider(ProviderError::Response(message))
            if message == FinishReason::Length.no_answer_message() =>
        {
            NodeError::BudgetExhausted(message)
        }
        _ => NodeError::ProviderError(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AgentSpec, NodeBudget};

    fn node(inputs: &[&str]) -> NodeSpec {
        NodeSpec {
            id: "node".into(),
            agent: AgentSpec {
                model: "openai:auto".into(),
                preamble: "p".into(),
                tools: vec![],
            },
            inputs: inputs.iter().map(|&input| input.into()).collect(),
            budget: NodeBudget::default(),
        }
    }

    #[test]
    fn inputs_keep_declaration_order() {
        let inputs = HashMap::from([
            ("a".to_owned(), "first".to_owned()),
            ("b".to_owned(), "second".to_owned()),
        ]);
        assert_eq!(
            format_inputs(&node(&["b", "a"]), &inputs),
            Ok("## b\n\nsecond\n\n## a\n\nfirst".into())
        );
    }

    #[test]
    fn node_without_inputs_gets_default_prompt() {
        assert_eq!(
            format_inputs(&node(&[]), &HashMap::new()),
            Ok(NO_INPUTS_PROMPT.into())
        );
    }

    fn with_document(document: &str) -> RunContext {
        RunContext {
            document: Some(document.into()),
        }
    }

    #[test]
    fn only_root_nodes_are_shown_the_document() {
        let ctx = with_document("text");
        assert_eq!(
            user_message(&node(&[]), &HashMap::new(), &ctx),
            Ok("Source document:\ntext\n\nTask: p".into())
        );
        let inputs = HashMap::from([("a".to_owned(), "first".to_owned())]);
        assert_eq!(
            user_message(&node(&["a"]), &inputs, &ctx),
            Ok("## a\n\nfirst".into())
        );
    }

    #[test]
    fn long_document_is_truncated_by_characters() {
        // Two bytes per character, so counting bytes would cut it in half.
        let limit = "ü".repeat(MAX_DOCUMENT_CHARS);
        assert_eq!(
            document_section(&node(&[]), &with_document(&limit)),
            Some(format!("Source document:\n{limit}"))
        );
        assert_eq!(
            document_section(&node(&[]), &with_document(&format!("{limit}x"))),
            Some(format!(
                "Source document:\n{limit}\n[Document truncated at 8000 chars]"
            ))
        );
    }

    #[test]
    fn empty_truncated_reply_exhausts_budget() {
        let message = FinishReason::Length.no_answer_message();
        let error = PromptError::Provider(ProviderError::Response(message.clone()));
        assert_eq!(prompt_error(error), NodeError::BudgetExhausted(message));
    }

    #[test]
    fn missing_input_is_rejected() {
        assert_eq!(
            format_inputs(&node(&["ghost"]), &HashMap::new()),
            Err(NodeError::ValidationError(
                "input `ghost` is missing".into()
            ))
        );
    }
}
