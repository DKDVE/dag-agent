//! TOML parsing and pipeline configuration types.

mod error;
mod tools;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub use error::ConfigError;
#[cfg(feature = "wasm-tools")]
pub(crate) use tools::{hash_folder, FolderError, LoadedFolder};
pub use tools::{ToolLimits, ToolSpec};

/// A complete pipeline: a directed acyclic graph of agent nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dag {
    /// Nodes in the order they are declared in the config file.
    pub nodes: Vec<NodeSpec>,
    /// The `[provider]` section: endpoint, API key variable and retry
    /// settings of the single provider, named `default`. Absent means every
    /// setting takes its default. Shorthand for `[providers.default]`; a file
    /// may not have both forms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderSpec>,
    /// The `[providers.<name>]` tables: named providers that nodes list in
    /// their `providers`. Kept in name order; the order of the tables in the
    /// file is never used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub providers: Option<BTreeMap<String, ProviderSpec>>,
    /// The provider used by nodes without a `providers` list. Required when
    /// two or more providers are defined; with one, that one is the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
}

/// Settings of an LLM provider, from the `[provider]` section of a pipeline or
/// one of its `[providers.<name>]` tables.
///
/// Every field is optional; [`Provider`](crate::nodes::Provider) applies the
/// defaults. None of these settings is part of a response's cache key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderSpec {
    /// Base URL of the OpenAI-compatible endpoint (default
    /// `http://localhost:3001/v1`). The `DAG_AGENT_BASE_URL` environment
    /// variable takes precedence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Name of the environment variable holding the API key (default
    /// `DAG_AGENT_API_KEY`). Its value is sent to `base_url` as a bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Attempts per node, the first included (default 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    /// Backoff bound before the first retry, in milliseconds (default 500);
    /// it doubles for each further retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff_base_ms: Option<u64>,
    /// Largest backoff bound, in milliseconds (default 8000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff_max_ms: Option<u64>,
    /// Longest time one attempt may take, in milliseconds. Without it, an
    /// attempt may use the node's whole remaining time budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_timeout_ms: Option<u64>,
}

impl ProviderSpec {
    /// Name of the provider that the `[provider]` section describes.
    pub const DEFAULT_NAME: &'static str = "default";
    /// Attempts per node when `max_attempts` is absent.
    pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;
    /// Backoff base when `backoff_base_ms` is absent.
    pub const DEFAULT_BACKOFF_BASE_MS: u64 = 500;
    /// Backoff cap when `backoff_max_ms` is absent.
    pub const DEFAULT_BACKOFF_MAX_MS: u64 = 8000;
    /// Largest value accepted for `backoff_max_ms` and `attempt_timeout_ms`:
    /// one hour.
    pub const MAX_DURATION_MS: u64 = 3_600_000;

    /// Checks that `url`, the value of `setting`, starts with `http://` or
    /// `https://`. Shared by the TOML's `base_url` and the
    /// `DAG_AGENT_BASE_URL` environment variable.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::InvalidProvider`] naming `provider`, `setting`
    /// and `url`.
    pub fn check_base_url(provider: &str, url: &str, setting: &str) -> Result<(), ConfigError> {
        if url.starts_with("http://") || url.starts_with("https://") {
            return Ok(());
        }
        Err(ConfigError::InvalidProvider {
            provider: provider.into(),
            reason: format!("{setting} must start with http:// or https://, got `{url}`"),
        })
    }

    /// Checks every field that is set, naming the provider `name` in errors.
    fn validate(&self, name: &str) -> Result<(), ConfigError> {
        let invalid = |reason: String| ConfigError::InvalidProvider {
            provider: name.into(),
            reason,
        };
        if let Some(url) = &self.base_url {
            Self::check_base_url(name, url, "base_url")?;
        }
        if self
            .api_key_env
            .as_ref()
            .is_some_and(|name| name.trim().is_empty())
        {
            return Err(invalid("api_key_env must not be blank".into()));
        }
        if self.max_attempts == Some(0) {
            return Err(invalid("max_attempts must be at least 1".into()));
        }
        let max = Self::MAX_DURATION_MS;
        let backoff_max = self.backoff_max_ms.unwrap_or(Self::DEFAULT_BACKOFF_MAX_MS);
        if backoff_max > max {
            return Err(invalid(format!(
                "backoff_max_ms must be at most {max}, got {backoff_max}"
            )));
        }
        let backoff_base = self
            .backoff_base_ms
            .unwrap_or(Self::DEFAULT_BACKOFF_BASE_MS);
        if backoff_base > backoff_max {
            return Err(invalid(format!(
                "backoff_base_ms ({backoff_base}) must not exceed backoff_max_ms ({backoff_max})"
            )));
        }
        if let Some(timeout) = self.attempt_timeout_ms {
            if !(1..=max).contains(&timeout) {
                return Err(invalid(format!(
                    "attempt_timeout_ms must be between 1 and {max}, got {timeout}"
                )));
            }
        }
        Ok(())
    }
}

/// A single node in the pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSpec {
    /// Unique identifier, referenced by other nodes' `inputs`.
    pub id: String,
    /// Agent run by this node. Its fields sit directly on the node in TOML.
    #[serde(flatten)]
    pub agent: AgentSpec,
    /// IDs of the nodes whose outputs this node consumes.
    #[serde(default)]
    pub inputs: Vec<String>,
    /// Resource limits for this node.
    #[serde(default)]
    pub budget: NodeBudget,
}

/// The LLM agent that a node runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSpec {
    /// Model identifier of the form `openai:<model-name>`, e.g. `openai:auto`.
    pub model: String,
    /// System prompt given to the model.
    pub preamble: String,
    /// Tools the agent may call.
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
    /// Providers to try, in order: the first, then each fallback. Empty
    /// means the pipeline's default provider alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<String>,
    /// Model sent to a fallback provider instead of `model`, by provider
    /// name; each value has the form `openai:<model-name>`. The cache key
    /// keeps `model` whichever model serves.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_overrides: BTreeMap<String, String>,
}

impl AgentSpec {
    /// Returns the providers to try, in order, each with the model it is sent:
    /// `providers`, or `default` alone when that list is empty, and for each
    /// its `model_overrides` entry, or else `model`.
    pub fn route<'a>(&'a self, default: &'a str) -> Vec<(&'a str, &'a str)> {
        let model_for = |name: &'a str| {
            let model = self.model_overrides.get(name).unwrap_or(&self.model);
            (name, model.as_str())
        };
        if self.providers.is_empty() {
            return vec![model_for(default)];
        }
        self.providers.iter().map(|name| model_for(name)).collect()
    }
}

/// Resource limits for a single node. Omitted fields take their default value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NodeBudget {
    /// Maximum number of tokens the node may use (default 4096).
    pub max_tokens: u32,
    /// Maximum number of tool calls the node may make (default 10).
    pub max_tool_calls: u32,
    /// Wall-clock limit in milliseconds (default 60 000).
    pub timeout_ms: u64,
}

impl Default for NodeBudget {
    fn default() -> Self {
        Self {
            max_tokens: 4096,
            max_tool_calls: 10,
            timeout_ms: 60_000,
        }
    }
}

/// Checks that `model` has the form `openai:<model-name>`; on failure returns
/// the text before the first colon, or the whole string if it has none.
fn check_model(model: &str) -> Result<(), &str> {
    let (prefix, name) = model.split_once(':').unwrap_or((model, ""));
    if prefix == "openai" && !name.trim().is_empty() {
        return Ok(());
    }
    Err(prefix)
}

/// Whether `name` is non-empty and only has letters, digits, `_` and `-`.
fn is_valid_provider_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl NodeSpec {
    /// Checks that the model has the form `openai:<model-name>`.
    fn validate_model(&self) -> Result<(), ConfigError> {
        check_model(&self.agent.model).map_err(|prefix| ConfigError::ValidationError {
            node: self.id.clone(),
            prefix: prefix.to_owned(),
        })
    }

    /// Checks the node's `providers` list and `model_overrides` against the
    /// defined providers `defined`; `default` is the default provider.
    fn validate_route(&self, defined: &[&str], default: &str) -> Result<(), ConfigError> {
        let invalid = |reason: String| ConfigError::InvalidRoute {
            node: self.id.clone(),
            reason,
        };
        let mut seen = HashSet::new();
        for name in &self.agent.providers {
            if !defined.contains(&name.as_str()) {
                return Err(ConfigError::UnknownProvider {
                    setting: format!("node `{}`: providers", self.id),
                    name: name.clone(),
                });
            }
            if !seen.insert(name.as_str()) {
                return Err(invalid(format!("provider `{name}` is listed twice")));
            }
        }
        let route = self.agent.route(default);
        for (name, model) in &self.agent.model_overrides {
            if route.first().is_some_and(|(first, _)| first == name) {
                return Err(invalid(format!(
                    "model_overrides names `{name}`, the node's first provider; set `model` instead"
                )));
            }
            if !route.iter().any(|(listed, _)| listed == name) {
                return Err(invalid(format!(
                    "model_overrides names `{name}`, which is not in the node's providers"
                )));
            }
            if check_model(model).is_err() {
                return Err(invalid(format!(
                    "model_overrides value for `{name}` must have the form openai:<model-name>, got `{model}`"
                )));
            }
        }
        Ok(())
    }
}

impl Dag {
    /// Returns the names of the defined providers, in name order: `default`
    /// for the `[provider]` section or for a file without a provider section,
    /// otherwise the names of the `[providers.<name>]` tables.
    pub fn provider_names(&self) -> Vec<&str> {
        match &self.providers {
            Some(providers) => providers.keys().map(String::as_str).collect(),
            None => vec![ProviderSpec::DEFAULT_NAME],
        }
    }

    /// Returns the name of the default provider: `default_provider` if set,
    /// else the only defined provider, else `None` (several providers and no
    /// `default_provider`, which validation rejects).
    pub fn default_provider_name(&self) -> Option<&str> {
        if let Some(name) = &self.default_provider {
            return Some(name.as_str());
        }
        match self.provider_names().as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    /// Loads a pipeline from the TOML file at `path`, validates it, and
    /// reads the files of its tools ([`Dag::load_tools`]).
    ///
    /// # Errors
    ///
    /// Returns a [`ConfigError`] if the file cannot be read or parsed, if two
    /// nodes share an ID, if a model is not of the form `openai:<model-name>`,
    /// if an input names a node that does not exist, if the inputs form a
    /// cycle, if a provider setting is out of range, or if the provider
    /// sections, `default_provider` or a node's `providers` or
    /// `model_overrides` do not fit together. A pipeline with tools also
    /// fails if a tool is invalid, and for any reason of
    /// [`Dag::load_tools`].
    pub fn from_toml(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let mut dag = Self::parse(&text, path)?;
        dag.load_tools(path.parent().unwrap_or(Path::new("")))?;
        Ok(dag)
    }

    /// Parses pipeline TOML from a string and validates it, as
    /// [`Dag::from_toml`] does for a file. `path` is only used in error
    /// messages; nothing is read from it, and the files of tools are not
    /// read either: see [`Dag::load_tools`].
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Parse`] if the text is not a valid pipeline
    /// file, and any error of [`Dag::validate`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::path::Path;
    /// use dag_agent::config::Dag;
    ///
    /// let text = r#"
    /// [[nodes]]
    /// id = "researcher"
    /// model = "openai:auto"
    /// preamble = "Summarize the topic."
    ///
    /// [[nodes]]
    /// id = "writer"
    /// model = "openai:auto"
    /// preamble = "Draft an article from the research."
    /// inputs = ["researcher"]
    /// "#;
    /// let dag = Dag::parse(text, Path::new("pipeline.toml")).unwrap();
    /// assert_eq!(dag.nodes.len(), 2);
    /// assert_eq!(dag.nodes[1].inputs, ["researcher"]);
    /// ```
    pub fn parse(text: &str, path: &Path) -> Result<Self, ConfigError> {
        let dag: Self = toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source: Box::new(source),
        })?;
        dag.validate()?;
        Ok(dag)
    }

    /// Checks the provider settings, node IDs, models, routes, tools and inputs,
    /// and rejects cycles. [`Dag::parse`] and [`Dag::from_toml`] call it; call
    /// it yourself after building or editing a `Dag` in code.
    ///
    /// # Errors
    ///
    /// Returns the first problem found: for example
    /// [`ConfigError::DuplicateNodeId`] if two nodes share an ID,
    /// [`ConfigError::UnknownInput`] if an input names no node, or
    /// [`ConfigError::CycleDetected`] if the inputs form a cycle.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::path::Path;
    /// use dag_agent::config::{ConfigError, Dag};
    ///
    /// let text = r#"
    /// [[nodes]]
    /// id = "a"
    /// model = "openai:auto"
    /// preamble = "First step."
    ///
    /// [[nodes]]
    /// id = "b"
    /// model = "openai:auto"
    /// preamble = "Second step."
    /// inputs = ["a"]
    /// "#;
    /// let mut dag = Dag::parse(text, Path::new("pipeline.toml")).unwrap();
    /// assert!(dag.validate().is_ok());
    ///
    /// // Make `a` depend on `b` too: now the inputs form a cycle.
    /// dag.nodes[0].inputs.push("b".into());
    /// assert!(matches!(dag.validate(), Err(ConfigError::CycleDetected { .. })));
    /// ```
    pub fn validate(&self) -> Result<(), ConfigError> {
        let default = self.validate_providers()?;
        let defined = self.provider_names();
        let mut by_id = HashMap::with_capacity(self.nodes.len());
        for node in &self.nodes {
            if by_id.insert(node.id.as_str(), node).is_some() {
                return Err(ConfigError::DuplicateNodeId {
                    id: node.id.clone(),
                });
            }
        }
        for node in &self.nodes {
            node.validate_model()?;
            node.validate_route(&defined, default)?;
            node.validate_tools()?;
            for input in &node.inputs {
                if !by_id.contains_key(input.as_str()) {
                    return Err(ConfigError::UnknownInput {
                        node: node.id.clone(),
                        input: input.clone(),
                    });
                }
            }
        }
        self.check_acyclic(&by_id)
    }

    /// Checks the provider sections and `default_provider`, and returns the
    /// name of the default provider.
    fn validate_providers(&self) -> Result<&str, ConfigError> {
        match (&self.provider, &self.providers) {
            (Some(_), Some(_)) => return Err(ConfigError::ConflictingProviderSections),
            (Some(spec), None) => spec.validate(ProviderSpec::DEFAULT_NAME)?,
            (None, Some(providers)) => {
                if providers.is_empty() {
                    return Err(ConfigError::InvalidProvider {
                        provider: "providers".into(),
                        reason: "defines no provider".into(),
                    });
                }
                for (name, spec) in providers {
                    if !is_valid_provider_name(name) {
                        return Err(ConfigError::InvalidProvider {
                            provider: name.clone(),
                            reason: "name may only contain letters, digits, `_` and `-`".into(),
                        });
                    }
                    spec.validate(name)?;
                }
            }
            (None, None) => {}
        }
        let defined = self.provider_names();
        match &self.default_provider {
            Some(name) if !defined.contains(&name.as_str()) => Err(ConfigError::UnknownProvider {
                setting: "default_provider".into(),
                name: name.clone(),
            }),
            Some(name) => Ok(name),
            None => match defined.as_slice() {
                [only] => Ok(only),
                _ => Err(ConfigError::MissingDefaultProvider {
                    defined: defined.iter().map(|&name| name.to_owned()).collect(),
                }),
            },
        }
    }

    /// Rejects cyclic graphs. Nodes are visited in declaration order, so the
    /// same config always reports the same cycle.
    fn check_acyclic(&self, by_id: &HashMap<&str, &NodeSpec>) -> Result<(), ConfigError> {
        // Iterative depth-first search, so long chains cannot overflow the stack.
        let mut done: HashSet<&str> = HashSet::new();
        for root in &self.nodes {
            if done.contains(root.id.as_str()) {
                continue;
            }
            // Current path from `root`, each node with its unvisited inputs.
            let mut stack = vec![(root.id.as_str(), root.inputs.iter())];
            let mut on_path = HashSet::from([root.id.as_str()]);

            while let Some((id, inputs)) = stack.last_mut() {
                let Some(input) = inputs.next() else {
                    on_path.remove(id);
                    done.insert(id);
                    stack.pop();
                    continue;
                };
                let input = input.as_str();
                if on_path.contains(input) {
                    // The path runs from consumer to producer; walking it
                    // backwards from the top gives data-flow order.
                    let mut path = vec![input.to_owned()];
                    for (id, _) in stack.iter().rev() {
                        path.push((*id).to_owned());
                        if *id == input {
                            break;
                        }
                    }
                    return Err(ConfigError::CycleDetected { path });
                }
                if done.contains(input) {
                    continue;
                }
                if let Some(node) = by_id.get(input) {
                    on_path.insert(input);
                    stack.push((input, node.inputs.iter()));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIPELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/pipeline.toml");

    /// Builds TOML for nodes given as `(id, inputs)` and loads it.
    fn load(nodes: &[(&str, &[&str])]) -> Result<Dag, ConfigError> {
        let text: String = nodes
            .iter()
            .map(|(id, inputs)| {
                format!(
                    "[[nodes]]\nid = {id:?}\nmodel = \"openai:auto\"\npreamble = \"p\"\ninputs = {inputs:?}\n"
                )
            })
            .collect();
        parse(&text)
    }

    fn parse(text: &str) -> Result<Dag, ConfigError> {
        Dag::parse(text, Path::new("test.toml"))
    }

    /// Returns the error message, or an empty string if loading succeeded.
    fn message(result: Result<Dag, ConfigError>) -> String {
        result.err().map(|e| e.to_string()).unwrap_or_default()
    }

    #[test]
    fn loads_pipeline_toml() -> Result<(), ConfigError> {
        let dag = Dag::from_toml(PIPELINE)?;
        let chain: Vec<(&str, Vec<&str>)> = dag
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.inputs.iter().map(String::as_str).collect()))
            .collect();

        assert_eq!(
            chain,
            [
                ("researcher", vec![]),
                ("writer", vec!["researcher"]),
                ("critic", vec!["writer"]),
            ]
        );
        for node in &dag.nodes {
            assert_eq!(node.agent.model, "openai:auto");
            assert!(node.agent.tools.is_empty());
            assert_eq!(node.budget, NodeBudget::default());
        }
        Ok(())
    }

    #[test]
    fn parses_budget_and_tools() -> Result<(), ConfigError> {
        let dag = parse(
            r#"
            [[nodes]]
            id = "a"
            model = "openai:auto"
            preamble = "p"
            budget = { max_tokens = 100, timeout_ms = 5 }
            tools = [{ name = "search", description = "Search a list", module = "search.wasm" }]
            "#,
        )?;

        assert_eq!(
            dag.nodes,
            [NodeSpec {
                id: "a".into(),
                agent: AgentSpec {
                    model: "openai:auto".into(),
                    preamble: "p".into(),
                    tools: vec![ToolSpec::new("search", "Search a list", "search.wasm")],
                    providers: vec![],
                    model_overrides: BTreeMap::new(),
                },
                inputs: vec![],
                budget: NodeBudget {
                    max_tokens: 100,
                    timeout_ms: 5,
                    ..NodeBudget::default()
                },
            }]
        );
        Ok(())
    }

    /// Asserts that `model` is rejected and that the error reports `prefix`.
    fn assert_model_rejected(model: &str, prefix: &str) {
        let result = parse(&format!(
            "[[nodes]]\nid = \"a\"\nmodel = {model:?}\npreamble = \"p\"\n"
        ));
        assert!(matches!(result, Err(ConfigError::ValidationError { .. })));
        assert_eq!(
            message(result),
            format!("node `a`: unsupported model prefix `{prefix}` (expected 'openai:')")
        );
    }

    #[test]
    fn rejects_ollama_model() {
        assert_model_rejected("ollama:llama3", "ollama");
    }

    #[test]
    fn rejects_empty_model_name() {
        assert_model_rejected("openai:", "openai");
    }

    #[test]
    fn rejects_gemini_model() {
        assert_model_rejected("gemini:flash", "gemini");
    }

    #[test]
    fn rejects_model_without_prefix() {
        assert_model_rejected("llama3", "llama3");
    }

    #[test]
    fn rejects_cycle() {
        // `entry` leads into the cycle but is not part of it.
        let result = load(&[
            ("entry", &["a"]),
            ("a", &["c"]),
            ("b", &["a"]),
            ("c", &["b"]),
        ]);
        assert_eq!(message(result), "cycle detected: a -> b -> c -> a");
    }

    #[test]
    fn rejects_self_reference() {
        let result = load(&[("a", &["a"])]);
        assert_eq!(message(result), "cycle detected: a -> a");
    }

    #[test]
    fn accepts_diamond() {
        let result = load(&[("d", &["b", "c"]), ("b", &["a"]), ("c", &["a"]), ("a", &[])]);
        assert!(result.is_ok());
    }

    #[test]
    fn rejects_missing_input() {
        let result = load(&[("a", &[]), ("b", &["a", "ghost"])]);
        assert_eq!(message(result), "node `b` references unknown input `ghost`");
    }

    #[test]
    fn rejects_duplicate_id() {
        let result = load(&[("a", &[]), ("a", &[])]);
        assert_eq!(message(result), "duplicate node ID `a`");
    }

    /// Parses one node followed by `section`.
    fn with_section(section: &str) -> Result<Dag, ConfigError> {
        parse(&format!(
            "[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n\n{section}"
        ))
    }

    #[test]
    fn provider_section() -> Result<(), ConfigError> {
        assert_eq!(with_section("")?.provider, None);
        assert_eq!(Dag::from_toml(PIPELINE)?.provider, None);
        assert_eq!(
            with_section("[provider]\n")?.provider,
            Some(ProviderSpec::default())
        );

        let full = with_section(
            "[provider]\nbase_url = \"https://example.com/v1\"\napi_key_env = \"MY_KEY\"\n\
             max_attempts = 5\nbackoff_base_ms = 100\nbackoff_max_ms = 3600000\n\
             attempt_timeout_ms = 20000\n",
        )?;
        assert_eq!(
            full.provider,
            Some(ProviderSpec {
                base_url: Some("https://example.com/v1".into()),
                api_key_env: Some("MY_KEY".into()),
                max_attempts: Some(5),
                backoff_base_ms: Some(100),
                backoff_max_ms: Some(3_600_000),
                attempt_timeout_ms: Some(20_000),
            })
        );

        assert!(matches!(
            with_section("[provider]\napi_key = \"secret\"\n"),
            Err(ConfigError::Parse { .. })
        ));

        for (setting, reason) in [
            (
                "base_url = \"ftp://x\"",
                "base_url must start with http:// or https://, got `ftp://x`",
            ),
            ("api_key_env = \" \"", "api_key_env must not be blank"),
            ("max_attempts = 0", "max_attempts must be at least 1"),
            (
                "backoff_max_ms = 3600001",
                "backoff_max_ms must be at most 3600000, got 3600001",
            ),
            (
                "backoff_base_ms = 9000",
                "backoff_base_ms (9000) must not exceed backoff_max_ms (8000)",
            ),
            (
                "attempt_timeout_ms = 0",
                "attempt_timeout_ms must be between 1 and 3600000, got 0",
            ),
            (
                "attempt_timeout_ms = 3600001",
                "attempt_timeout_ms must be between 1 and 3600000, got 3600001",
            ),
        ] {
            let result = with_section(&format!("[provider]\n{setting}\n"));
            assert!(
                matches!(result, Err(ConfigError::InvalidProvider { .. })),
                "{setting}"
            );
            assert_eq!(message(result), format!("provider `default`: {reason}"));
        }
        // The bounds themselves are accepted.
        with_section("[provider]\nattempt_timeout_ms = 1\nbackoff_base_ms = 0\n")?;
        Ok(())
    }

    /// Parses `extra` (top-level settings and provider tables) followed by
    /// one node `a` with the node settings `node`.
    fn with_providers(extra: &str, node: &str) -> Result<Dag, ConfigError> {
        parse(&format!(
            "{extra}\n[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n{node}\n"
        ))
    }

    const TWO: &str = "default_provider = \"primary\"\n[providers.primary]\n[providers.backup]\n";

    #[test]
    fn provider_table_validation() -> Result<(), ConfigError> {
        // Accepted forms.
        let dag = with_providers(TWO, "providers = [\"primary\", \"backup\"]\nmodel_overrides = { backup = \"openai:small\" }")?;
        assert_eq!(dag.provider_names(), ["backup", "primary"]);
        assert_eq!(dag.default_provider_name(), Some("primary"));
        assert_eq!(
            dag.nodes[0].agent.route("primary"),
            [("primary", "openai:auto"), ("backup", "openai:small")]
        );
        let one = with_providers("[providers.only]\n", "")?;
        assert_eq!(one.default_provider_name(), Some("only"));
        assert_eq!(one.nodes[0].agent.route("only"), [("only", "openai:auto")]);
        let none = with_providers("", "providers = [\"default\"]")?;
        assert_eq!(none.provider_names(), ["default"]);
        assert_eq!(none.default_provider_name(), Some("default"));
        with_providers("default_provider = \"default\"\n[provider]\n", "")?;
        with_providers(
            "default_provider = \"backup\"\n[providers.primary]\n[providers.backup]\n",
            "",
        )?;

        let cases: &[(&str, &str, &str)] = &[
            (
                "[provider]\n[providers.primary]\n",
                "",
                "use either [provider] or [providers.<name>], not both",
            ),
            ("[providers]\n", "", "provider `providers`: defines no provider"),
            (
                "[providers.\"a b\"]\n",
                "",
                "provider `a b`: name may only contain letters, digits, `_` and `-`",
            ),
            (
                "default_provider = \"primary\"\n[providers.primary]\n[providers.backup]\nmax_attempts = 0\n",
                "",
                "provider `backup`: max_attempts must be at least 1",
            ),
            (
                "[providers.primary]\nbase_url = \"ftp://x\"\n",
                "",
                "provider `primary`: base_url must start with http:// or https://, got `ftp://x`",
            ),
            (
                "[providers.primary]\n[providers.backup]\n",
                "",
                "default_provider is required when several providers are defined (backup, primary)",
            ),
            (
                "default_provider = \"ghost\"\n[providers.primary]\n",
                "",
                "default_provider names undefined provider `ghost`",
            ),
            (
                "default_provider = \"ghost\"\n",
                "",
                "default_provider names undefined provider `ghost`",
            ),
            (
                TWO,
                "providers = [\"primary\", \"ghost\"]",
                "node `a`: providers names undefined provider `ghost`",
            ),
            (
                "",
                "providers = [\"primary\"]",
                "node `a`: providers names undefined provider `primary`",
            ),
            (
                TWO,
                "providers = [\"primary\", \"primary\"]",
                "node `a`: provider `primary` is listed twice",
            ),
            (
                TWO,
                "providers = [\"primary\", \"backup\"]\nmodel_overrides = { primary = \"openai:x\" }",
                "node `a`: model_overrides names `primary`, the node's first provider; set `model` instead",
            ),
            (
                TWO,
                "model_overrides = { primary = \"openai:x\" }",
                "node `a`: model_overrides names `primary`, the node's first provider; set `model` instead",
            ),
            (
                TWO,
                "providers = [\"primary\"]\nmodel_overrides = { backup = \"openai:x\" }",
                "node `a`: model_overrides names `backup`, which is not in the node's providers",
            ),
            (
                TWO,
                "providers = [\"primary\", \"backup\"]\nmodel_overrides = { backup = \"x\" }",
                "node `a`: model_overrides value for `backup` must have the form openai:<model-name>, got `x`",
            ),
        ];
        for (extra, node, expected) in cases {
            assert_eq!(
                &message(with_providers(extra, node)),
                expected,
                "{extra} / {node}"
            );
        }
        Ok(())
    }

    #[test]
    fn reports_malformed_toml() {
        assert!(matches!(parse("nodes = ["), Err(ConfigError::Parse { .. })));
    }

    #[test]
    fn reports_unreadable_file() {
        assert!(matches!(
            Dag::from_toml("does/not/exist.toml"),
            Err(ConfigError::Io { .. })
        ));
    }
}
