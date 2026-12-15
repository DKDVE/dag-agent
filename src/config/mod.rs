//! TOML parsing and pipeline configuration types.

mod error;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub use error::ConfigError;

/// A complete pipeline: a directed acyclic graph of agent nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dag {
    /// Nodes in the order they are declared in the config file.
    pub nodes: Vec<NodeSpec>,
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
}

/// A tool made available to an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSpec {
    /// Name the model uses to call the tool.
    pub name: String,
    /// Description of the tool shown to the model.
    pub description: String,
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

impl NodeSpec {
    /// Checks that the model has the form `openai:<model-name>`.
    fn validate_model(&self) -> Result<(), ConfigError> {
        let model = self.agent.model.as_str();
        let (prefix, name) = model.split_once(':').unwrap_or((model, ""));
        if prefix == "openai" && !name.trim().is_empty() {
            return Ok(());
        }
        Err(ConfigError::ValidationError {
            node: self.id.clone(),
            prefix: prefix.to_owned(),
        })
    }
}

impl Dag {
    /// Loads a pipeline from the TOML file at `path` and validates it.
    ///
    /// # Errors
    ///
    /// Returns a [`ConfigError`] if the file cannot be read or parsed, if two
    /// nodes share an ID, if a model is not of the form `openai:<model-name>`,
    /// if an input names a node that does not exist, or if the inputs form a
    /// cycle.
    pub fn from_toml(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(&text, path)
    }

    /// Parses and validates TOML text; `path` is only used in error messages.
    pub(crate) fn parse(text: &str, path: &Path) -> Result<Self, ConfigError> {
        let dag: Self = toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source: Box::new(source),
        })?;
        dag.validate()?;
        Ok(dag)
    }

    fn validate(&self) -> Result<(), ConfigError> {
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
            tools = [{ name = "search", description = "Search the web" }]
            "#,
        )?;

        assert_eq!(
            dag.nodes,
            [NodeSpec {
                id: "a".into(),
                agent: AgentSpec {
                    model: "openai:auto".into(),
                    preamble: "p".into(),
                    tools: vec![ToolSpec {
                        name: "search".into(),
                        description: "Search the web".into(),
                    }],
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
