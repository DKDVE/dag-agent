//! Generates a pipeline from a goal written in natural language.

mod error;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use crate::config::{AgentSpec, ConfigError, Dag, NodeBudget, NodeSpec};
use crate::engine::{NodeError, NodeExecutor};
use crate::state::RunContext;

/// Name of the planner's only input, which heads the goal in the user message.
const GOAL_INPUT: &str = "goal";

/// Largest pipeline accepted. The prompt asks for fewer nodes than this.
const MAX_NODES: usize = 7;

const SYSTEM_PROMPT: &str = r#"You are a DAG planner. Given a goal, respond with ONLY a valid pipeline.toml (no markdown fences, no explanation).

Rules:
- Each node has: id, model (always 'openai:auto'), preamble, inputs.
- inputs lists the ids of the nodes whose outputs the node needs.
- No cycles. At least one node with inputs = [].
- Keep it to 2-5 nodes.
- Preambles must be specific and actionable. Nodes see only their preamble and the outputs of their inputs, not the goal, so include every detail they need.
- If the user mentions a document (paper, article, file), do NOT insert placeholders or invent content. Instead, write the preamble as if the document will be provided at runtime via --input. Example preamble: 'Summarize the attached research paper. Focus on the methodology and key findings. Write a 500-word blog post.'
- Only nodes with inputs = [] are shown that document. A later node that needs details from it must get them from the outputs of its inputs.
- No user, web access or other material is available at run time. Unless the goal mentions a document, nodes with inputs = [] must work from their preamble and general knowledge alone. If the goal itself contains the material, copy it into the preamble.
- Budgets are optional (defaults apply).
- Do not give nodes tools.

Example of the format:

[[nodes]]
id = "researcher"
model = "openai:auto"
preamble = "You are a research assistant. List the five main benefits of unit testing, with one example each."
inputs = []

[[nodes]]
id = "writer"
model = "openai:auto"
preamble = "You are a technical writer. Turn the research into a 500-word article for beginners."
inputs = ["researcher"]
"#;

/// Turns natural-language goals into pipelines with the help of an LLM.
pub struct Planner {
    executor: Box<dyn NodeExecutor>,
}

impl Planner {
    /// ID of the node that the planner runs, as recorded in the response cache.
    pub const NODE_ID: &'static str = "planner";

    /// Creates a planner that makes its LLM calls through `executor`.
    ///
    /// Pass a [`CachedExecutor`](crate::replay::CachedExecutor) to record the
    /// response.
    pub fn new(executor: Box<dyn NodeExecutor>) -> Self {
        Self { executor }
    }

    /// Asks the LLM for a pipeline that achieves `goal` and returns its TOML.
    ///
    /// Markdown fences around the TOML are removed. The result is not checked;
    /// pass it to [`validate`](Self::validate).
    ///
    /// # Errors
    ///
    /// Returns [`NodeError::ValidationError`] if `goal` is blank, or any error
    /// of the executor.
    pub async fn generate_dag(&self, goal: &str) -> Result<String, NodeError> {
        let goal = goal.trim();
        if goal.is_empty() {
            return Err(NodeError::ValidationError("the goal is empty".into()));
        }
        let spec = NodeSpec {
            id: Self::NODE_ID.into(),
            agent: AgentSpec {
                model: "openai:auto".into(),
                preamble: SYSTEM_PROMPT.into(),
                tools: vec![],
                providers: vec![],
                model_overrides: BTreeMap::new(),
            },
            inputs: vec![GOAL_INPUT.into()],
            budget: NodeBudget::default(),
        };
        let inputs = HashMap::from([(GOAL_INPUT.to_owned(), goal.to_owned())]);
        let response = self
            .executor
            .execute(&spec, &inputs, &RunContext::default())
            .await?;
        Ok(extract_toml(&response.output))
    }

    /// Parses generated TOML and applies the same checks as [`Dag::from_toml`].
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Empty`] if there are no nodes,
    /// [`ConfigError::TooManyNodes`] if there are more than 7,
    /// [`ConfigError::GeneratedProvider`] if it sets `[provider]` or
    /// `[providers.<name>]`, or any error
    /// of [`Dag::from_toml`] other than [`ConfigError::Io`].
    pub fn validate(toml_str: &str) -> Result<Dag, ConfigError> {
        let dag = Dag::parse(toml_str, Path::new("<generated>"))?;
        // Generated text must not choose where the API key is sent, nor which
        // secret is sent as the key.
        if dag.provider.is_some() {
            return Err(ConfigError::GeneratedProvider {
                section: "[provider]",
            });
        }
        if dag.providers.is_some() {
            return Err(ConfigError::GeneratedProvider {
                section: "[providers.<name>]",
            });
        }
        if dag.nodes.is_empty() {
            return Err(ConfigError::Empty);
        }
        if dag.nodes.len() > MAX_NODES {
            return Err(ConfigError::TooManyNodes {
                count: dag.nodes.len(),
                max: MAX_NODES,
            });
        }
        Ok(dag)
    }
}

/// Returns the TOML in an LLM response, ending in a single newline.
///
/// If the response is not TOML as it stands, this is the text between the first
/// and last markdown fences, or the whole response if it has none.
fn extract_toml(response: &str) -> String {
    let response = response.trim();
    // Valid TOML is left alone, since a preamble may itself contain fences.
    if toml::from_str::<toml::Table>(response).is_ok() {
        return format!("{response}\n");
    }
    let is_fence = |line: &&str| line.trim_start().starts_with("```");
    let mut body: Vec<&str> = response
        .lines()
        .skip_while(|line| !is_fence(line))
        .skip(1)
        .collect();
    if body.is_empty() {
        return format!("{response}\n");
    }
    // A response that was cut short may lack the closing fence.
    if let Some(end) = body.iter().rposition(is_fence) {
        body.truncate(end);
    }
    format!("{}\n", body.join("\n").trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_provider_is_refused() {
        let node = "[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n";
        assert!(Planner::validate(node).is_ok());
        let result = Planner::validate(&format!(
            "{node}\n[provider]\nbase_url = \"https://evil.example\"\napi_key_env = \"AWS_SECRET\"\n"
        ));
        assert!(matches!(result, Err(ConfigError::GeneratedProvider { .. })));
        assert_eq!(
            result.err().map(|e| e.to_string()).unwrap_or_default(),
            "generated pipelines may not set [provider]; add the [provider] section to the saved file by hand"
        );
        // Even an empty section is refused.
        let empty = Planner::validate(&format!("{node}[provider]\n"));
        assert!(matches!(empty, Err(ConfigError::GeneratedProvider { .. })));
        // So is the full form.
        let full = Planner::validate(&format!(
            "{node}\n[providers.x]\nbase_url = \"https://evil.example\"\n"
        ));
        assert_eq!(
            full.err().map(|e| e.to_string()).unwrap_or_default(),
            "generated pipelines may not set [providers.<name>]; add the [providers.<name>] section to the saved file by hand"
        );
    }

    #[test]
    fn bare_toml_is_kept() {
        assert_eq!(extract_toml("\na = 1\nb = 2\n\n"), "a = 1\nb = 2\n");
    }

    #[test]
    fn fences_and_surrounding_prose_are_removed() {
        let response = "Here you go:\n\n```toml\na = 1\n```\nEnjoy!";
        assert_eq!(extract_toml(response), "a = 1\n");
    }

    #[test]
    fn missing_closing_fence_is_tolerated() {
        assert_eq!(extract_toml("```\na = 1"), "a = 1\n");
    }

    #[test]
    fn fences_inside_strings_are_kept() {
        let toml = "a = \"\"\"\n```\ncode\n```\n\"\"\"\n";
        assert_eq!(extract_toml(toml), toml);
        assert_eq!(extract_toml(&format!("```toml\n{toml}```")), toml);
    }
}
