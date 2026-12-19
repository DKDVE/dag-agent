//! A node executor that calls an OpenAI-compatible LLM endpoint through rig.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use rig::completion::FinishReason;
use rig::error::ProviderError;
use rig::http_client::DynHttpClient;
use rig::providers::openai::{OpenAI, OpenAIConfig};
use rig::run::PromptError;
use rig::AgentBuilder;

use crate::config::NodeSpec;
use crate::engine::{self, NodeError, NodeExecutor, NodeResponse, ServedBy};
use crate::state::RunContext;

use super::provider::{Provider, ProviderSet};
use super::retry::{call_with_retries, redact_error, FullJitter, Jitter, Retries, RetryObserver};

/// User message for nodes without inputs, since providers require one.
const NO_INPUTS_PROMPT: &str = "Complete the task described in your instructions.";

/// Longest part of a source document that is sent to a model, in characters.
const MAX_DOCUMENT_CHARS: usize = 8000;

/// Runs nodes against an OpenAI-compatible endpoint.
///
/// The endpoints, API key variables and retry settings come from a
/// [`ProviderSet`]. The API key is read each time a node runs. Connection errors,
/// 429 and 5xx replies are retried with backoff within the node's time
/// budget.
///
/// This executor calls the provider directly. It does not cache responses, so
/// callers that need reproducible runs must put a cache in front of it.
#[derive(Clone)]
pub struct RigNodeExecutor {
    providers: ProviderSet,
    /// Picks the wait before each retry.
    jitter: Arc<dyn Jitter>,
    /// Told about each retry, if set.
    observer: Option<Arc<dyn RetryObserver>>,
    /// Transport used instead of rig's shared reqwest client, if set.
    http: Option<DynHttpClient>,
}

impl RigNodeExecutor {
    /// Creates an executor for [`Provider::default`]: a pipeline without a
    /// `[provider]` section, honouring `DAG_AGENT_BASE_URL`.
    pub fn new() -> Self {
        Self::with_provider(Provider::default())
    }

    /// Creates an executor that sends its requests to `provider`, the only
    /// provider of its set.
    pub fn with_provider(provider: Provider) -> Self {
        Self::with_providers(ProviderSet::from(provider))
    }

    /// Creates an executor for the providers of `providers`. A node without a
    /// `providers` list uses the set's default.
    pub fn with_providers(providers: ProviderSet) -> Self {
        Self {
            providers,
            jitter: Arc::new(FullJitter),
            observer: None,
            http: None,
        }
    }

    /// Uses `jitter` instead of [`FullJitter`] to pick backoff waits.
    pub fn with_jitter(mut self, jitter: Arc<dyn Jitter>) -> Self {
        self.jitter = jitter;
        self
    }

    /// Tells `observer` about each retry as it happens.
    pub fn with_retry_observer(mut self, observer: Arc<dyn RetryObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    /// Sends requests through `http` instead of rig's reqwest client, for
    /// example through a proxy or, in tests, a fake transport.
    ///
    /// This ties dag-agent's public API to rig's transport type.
    pub fn with_http_client(mut self, http: DynHttpClient) -> Self {
        self.http = Some(http);
        self
    }

    /// Returns the default provider: the one a node without a `providers`
    /// list sends its requests to.
    pub fn provider(&self) -> &Provider {
        self.providers.default_provider()
    }

    /// Returns every provider this executor may send requests to.
    pub fn providers(&self) -> &ProviderSet {
        &self.providers
    }

    /// Builds the client for `provider`'s endpoint, with the API key `key`.
    fn build_client(&self, provider: &Provider, key: &str) -> OpenAI {
        let config = OpenAIConfig::new(key).with_base_url(provider.base_url());
        match &self.http {
            Some(http) => config.connect(http.clone()),
            None => config.client(),
        }
    }
}

impl Default for RigNodeExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for RigNodeExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RigNodeExecutor")
            .field("providers", &self.providers)
            .field("retry_observer", &self.observer.is_some())
            .field("custom_transport", &self.http.is_some())
            .finish()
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
    /// - [`NodeError::ProviderError`] if the provider is unsupported, the base
    ///   URL is not `http://` or `https://`, the API key is missing, the
    ///   request fails for good, retries run out, or a wait before a retry
    ///   would end past the node's deadline. Every exact copy of the API key
    ///   in an error message is replaced with `<redacted>`.
    /// - [`NodeError::ValidationError`] if the model name is empty, an input is
    ///   missing, or the node declares tools, which have no implementation yet.
    /// - [`NodeError::BudgetExhausted`] if the reply is cut off at
    ///   `budget.max_tokens` or the tool-call limit is reached.
    /// - [`NodeError::Timeout`] if an attempt gets no reply before its cap or
    ///   the node's deadline ([`engine::deadline_for`]); it is not retried.
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        let model = parse_model(&spec.agent.model)?;
        if let Some(tool) = spec.agent.tools.first() {
            return Err(NodeError::ValidationError(format!(
                "tool `{}` has no implementation",
                tool.name
            )));
        }
        let prompt = user_message(spec, inputs, ctx)?;
        let provider = self.providers.default_provider();
        provider
            .check()
            .map_err(|error| NodeError::ProviderError(error.to_string()))?;
        let key = provider.api_key(&|name| std::env::var(name))?;
        // Provider replies are relayed in error messages, and some echo the key.
        let output = self
            .call(spec, provider, model, prompt, &key)
            .await
            .map_err(|error| redact_error(error, &key))?;
        let served_by = ServedBy::new(provider.name(), spec.agent.model.as_str(), false);
        Ok(NodeResponse::served(output, served_by))
    }
}

impl RigNodeExecutor {
    /// Makes the node's LLM call with `key`, retrying as configured.
    async fn call(
        &self,
        spec: &NodeSpec,
        provider: &Provider,
        model: &str,
        prompt: String,
        key: &str,
    ) -> Result<String, NodeError> {
        let client = self.build_client(provider, key);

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

        let response = call_with_retries(
            Retries {
                provider,
                deadline: engine::deadline_for(spec),
                providers_left: 1,
                jitter: self.jitter.as_ref(),
                observer: self.observer.as_deref(),
                node_id: &spec.id,
                secret: key,
            },
            || agent.prompt(prompt.as_str()).run(),
        )
        .await?;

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

/// Maps a failed rig run that is not retried to a [`NodeError`].
pub(super) fn prompt_error(error: &PromptError) -> NodeError {
    match error {
        PromptError::MaxTurns { .. } => NodeError::BudgetExhausted(error.to_string()),
        // rig reports a reply that hit the token limit before producing any text
        // only through this message.
        PromptError::Provider(ProviderError::Response(message))
            if *message == FinishReason::Length.no_answer_message() =>
        {
            NodeError::BudgetExhausted(message.clone())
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
                providers: vec![],
                model_overrides: Default::default(),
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
        assert_eq!(prompt_error(&error), NodeError::BudgetExhausted(message));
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
