//! A node executor that calls an OpenAI-compatible LLM endpoint through rig.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use rig::completion::FinishReason;
use rig::error::ProviderError;
use rig::http_client::DynHttpClient;
use rig::providers::openai::{OpenAI, OpenAIConfig};
use rig::run::{PromptError, PromptResponse};
use rig::AgentBuilder;

use crate::config::NodeSpec;
use crate::engine::{self, NodeError, NodeExecutor, NodeResponse, ToolCall};
use crate::state::RunContext;

use super::failover::{call_with_failover, Failover, Step};
use super::provider::{Provider, ProviderSet};
use super::retry::{FullJitter, Jitter, RetryObserver};
#[cfg(feature = "wasm-tools")]
use super::wasm::{Toolbox, WasmTools};

/// User message for nodes without inputs, since providers require one.
const NO_INPUTS_PROMPT: &str = "Complete the task described in your instructions.";

/// Longest part of a source document that is sent to a model, in characters.
const MAX_DOCUMENT_CHARS: usize = 8000;

/// What an attempt that is not retried gives: the reply and the tool calls
/// behind it, or the tool failure that fails the node.
pub(super) type Answer = Result<(PromptResponse, Vec<ToolCall>), NodeError>;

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
    /// Runs the tools of nodes that have any.
    #[cfg(feature = "wasm-tools")]
    wasm_tools: WasmTools,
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
            #[cfg(feature = "wasm-tools")]
            wasm_tools: WasmTools::new(),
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

    /// Runs tools with `tools`, whose compiled modules and count of calls
    /// are shared with its clones.
    #[cfg(feature = "wasm-tools")]
    pub fn with_wasm_tools(mut self, tools: WasmTools) -> Self {
        self.wasm_tools = tools;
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
    /// The node's providers are tried in order (its `providers` list, or the
    /// default provider), each with its own retries, until one answers; a
    /// fallback provider is sent its `model_overrides` entry if it has one.
    /// 401, 403 and other 4xx errors except 429 fail the node without trying
    /// another provider.
    ///
    /// The model may call the node's tools, at most `budget.max_tool_calls`
    /// times. Only the calls of the attempt that gave the reply are in
    /// [`NodeResponse::tool_calls`].
    ///
    /// # Errors
    ///
    /// - [`NodeError::ProviderError`] if the provider is unsupported, a base
    ///   URL is not `http://` or `https://`, an API key is missing, the
    ///   request fails for good, or every provider's turn ended without a
    ///   reply (retries used up, an exhausted quota, or a wait that would end
    ///   past the node's deadline). With several providers the message
    ///   starts `all providers failed: ` and names each. Every exact copy of
    ///   an API key in an error message is replaced with `<redacted>`.
    /// - [`NodeError::ValidationError`] if a model name is empty, a provider
    ///   in the route is not in this executor's set, an input is missing, a
    ///   tool is broken, was not loaded or needs the `wasm-tools` feature, or
    ///   a folder it may read changed since the pipeline was loaded.
    /// - [`NodeError::BudgetExhausted`] if the reply is cut off at
    ///   `budget.max_tokens`, the model asks for more tool calls than
    ///   allowed, or a call exceeds its fuel or memory limit.
    /// - [`NodeError::Timeout`] if the last provider's attempt gets no reply
    ///   before its cap or the node's deadline ([`engine::deadline_for`]), or
    ///   the budget runs out before its turn; it names the attempts per
    ///   provider. A timeout is never retried on the same provider. Also if
    ///   a tool call exceeds its time limit.
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        let default = self.providers.default_provider().name();
        let mut route = Vec::new();
        for (name, model) in spec.agent.route(default) {
            let provider = self.providers.get(name).ok_or_else(|| {
                NodeError::ValidationError(format!("provider `{name}` is not configured"))
            })?;
            // Every model is checked before any call is made.
            parse_model(model)?;
            route.push(Step { provider, model });
        }
        // Always an error in a build without the `wasm-tools` feature.
        for tool in &spec.agent.tools {
            tool.loaded().map_err(NodeError::ValidationError)?;
        }
        let prompt: Arc<str> = Arc::from(user_message(spec, inputs, ctx)?);

        let budget = &spec.budget;
        // A broken tool is found before any call is made.
        #[cfg(feature = "wasm-tools")]
        let toolbox =
            &Toolbox::new(&self.wasm_tools, &spec.agent.tools, budget.max_tool_calls).await?;
        // One model call per round of tool calls, plus one for the final
        // answer. A reply can hold several calls, so the toolbox counts them.
        let max_turns = usize::try_from(budget.max_tool_calls)
            .unwrap_or(usize::MAX)
            .saturating_add(1);
        let served = call_with_failover(
            Failover {
                route: &route,
                deadline: engine::deadline_for(spec),
                jitter: self.jitter.as_ref(),
                observer: self.observer.as_deref(),
                node_id: &spec.id,
            },
            |provider, model| {
                provider
                    .check()
                    .map_err(|error| NodeError::ProviderError(error.to_string()))?;
                // Read when this provider's turn starts, so an unused fallback
                // needs no key. A missing key is configuration, not an outage.
                let key = provider.api_key(&|name| std::env::var(name))?;
                let client = self.build_client(provider, &key);
                // Chat Completions rather than rig's default Responses API,
                // which OpenAI-compatible servers often lack.
                // Owned, since the attempts outlive this call.
                let model: Arc<str> = Arc::from(parse_model(model)?);
                let prompt = Arc::clone(&prompt);
                let attempt = move || {
                    let agent = AgentBuilder::new(client.chat(&*model))
                        .preamble(&spec.agent.preamble)
                        .max_tokens(u64::from(budget.max_tokens))
                        .default_max_turns(max_turns);
                    let prompt = Arc::clone(&prompt);
                    #[cfg(feature = "wasm-tools")]
                    let (agent, calls) = toolbox.attach(agent);
                    let agent = agent.build();
                    async move {
                        let result = agent.prompt(&*prompt).run().await;
                        #[cfg(feature = "wasm-tools")]
                        let answer = match (calls.failure(), result) {
                            (Some(error), _) => Ok(Err(error)),
                            (None, Ok(response)) => Ok(calls.finish(response).await),
                            (None, Err(error)) => Err(error),
                        };
                        #[cfg(not(feature = "wasm-tools"))]
                        let answer = result.map(|response| Answer::Ok((response, Vec::new())));
                        answer
                    }
                };
                Ok((key, attempt))
            },
        )
        .await?;

        let (response, tool_calls) = served.value?;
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
        if let (Some(event), Some(observer)) = (&served.failover, &self.observer) {
            observer.on_failover(event);
        }
        Ok(NodeResponse::served(response.output(), served.served_by).with_tool_calls(tool_calls))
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

/// Returns the user message sent to the model for a node, exactly as
/// [`RigNodeExecutor`] sends it.
///
/// A node without inputs is shown the run's source document, if
/// [`RunContext::document`] is set: the message is the document under a
/// heading (cut off after 8,000 characters, with a note), then the node's
/// preamble as the task. Otherwise the message is the node's inputs, each
/// under a heading with the input's node ID, in the order of
/// [`NodeSpec::inputs`].
///
/// # Errors
///
/// Returns [`NodeError::ValidationError`] if an input named in
/// [`NodeSpec::inputs`] is missing from `inputs`.
///
/// # Examples
///
/// ```
/// use std::collections::HashMap;
/// use std::path::Path;
/// use dag_agent::config::Dag;
/// use dag_agent::nodes::user_message;
/// use dag_agent::state::RunContext;
///
/// let text = r#"
/// [[nodes]]
/// id = "researcher"
/// model = "openai:auto"
/// preamble = "Summarize the document."
///
/// [[nodes]]
/// id = "writer"
/// model = "openai:auto"
/// preamble = "Draft an article."
/// inputs = ["researcher"]
/// "#;
/// let dag = Dag::parse(text, Path::new("pipeline.toml")).unwrap();
/// let ctx = RunContext { document: Some("Rust is fast.".into()) };
///
/// let first = user_message(&dag.nodes[0], &HashMap::new(), &ctx).unwrap();
/// assert!(first.contains("Rust is fast."));
/// assert!(first.ends_with("Task: Summarize the document."));
///
/// let inputs = HashMap::from([("researcher".to_string(), "A summary.".to_string())]);
/// let second = user_message(&dag.nodes[1], &inputs, &ctx).unwrap();
/// assert_eq!(second, "## researcher\n\nA summary.");
/// ```
pub fn user_message(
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
