//! Generates a pipeline from a goal written in natural language.

mod error;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use crate::config::{AgentSpec, ConfigError, Dag, NodeBudget, NodeSpec};
use crate::engine::{NodeError, NodeExecutor};
use crate::state::RunContext;

pub use error::PlanError;

/// Name of the input that holds the goal, which heads it in the user message.
const GOAL_INPUT: &str = "goal";

/// Name of the last input of a repair attempt: what the model is asked to do.
const TASK_INPUT: &str = "task";

/// Largest pipeline accepted. The prompt asks for fewer nodes than this.
pub const MAX_NODES: usize = 7;

/// Repairs after the first try when `--max-repairs` is not given.
pub const DEFAULT_MAX_REPAIRS: u8 = 3;

/// Largest `--max-repairs` the CLI accepts.
pub const MAX_REPAIRS: u8 = 10;

/// Most characters of a validation error sent back to the model.
const MAX_FEEDBACK_CHARS: usize = 1000;

/// What a repair attempt asks for, after the failed answers and their errors.
const REPAIR_TASK: &str = "Each answer above failed validation with the error that follows it. \
Reply with a corrected pipeline.toml that meets every rule, and nothing else.";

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

/// What the planner is asked for.
#[derive(Debug, Clone, Copy)]
pub enum PlanRequest<'a> {
    /// A new pipeline for a goal.
    Goal(&'a str),
}

/// A validated pipeline and how it was reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The pipeline's TOML: the text extracted from the reply. Ends in
    /// exactly one newline.
    pub toml: String,
    /// The pipeline parsed from `toml`.
    pub dag: Dag,
    /// Model calls made, cache hits included; 1 if no repair was needed.
    pub attempts: u32,
}

/// One attempt whose answer failed validation, passed to the caller's
/// observer before the next attempt starts.
#[derive(Debug)]
pub struct InvalidAttempt<'a> {
    /// 1-based number of the attempt.
    pub attempt: u32,
    /// Why its answer was rejected.
    pub error: &'a ConfigError,
}

impl InvalidAttempt<'_> {
    /// The text sent back to the model for this error: its message and the
    /// messages of its sources, cut to 1,000 characters.
    pub fn feedback(&self) -> String {
        feedback(self.error)
    }
}

/// An answer that failed validation, and the text sent back for it.
struct Rejected {
    answer: String,
    error: String,
}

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
        if goal.trim().is_empty() {
            return Err(NodeError::ValidationError("the goal is empty".into()));
        }
        let (spec, inputs) = attempt(&PlanRequest::Goal(goal), &[]);
        let response = self
            .executor
            .execute(&spec, &inputs, &RunContext::default())
            .await?;
        Ok(extract_toml(&response.output))
    }

    /// Asks the LLM for a pipeline and repairs invalid answers.
    ///
    /// Each attempt is one call to the executor. An answer that fails
    /// validation is reported to `on_invalid` and sent back to the model,
    /// with its error, in the next attempt's input; every earlier answer and
    /// error is sent too. So at most `u32::from(max_repairs) + 1` calls are
    /// made. The input of each attempt depends only on the request and the
    /// earlier answers, so a cache that holds those answers replays the
    /// whole session.
    ///
    /// # Errors
    ///
    /// - [`PlanError::Empty`] if the goal is blank, before any call.
    /// - [`PlanError::Executor`] as soon as an attempt's call fails; no
    ///   further call is made.
    /// - [`PlanError::Invalid`] if the answer of the last allowed attempt is
    ///   still invalid.
    pub async fn plan(
        &self,
        request: &PlanRequest<'_>,
        max_repairs: u8,
        on_invalid: &mut (dyn FnMut(&InvalidAttempt<'_>) + Send),
    ) -> Result<Plan, PlanError> {
        request.check_not_blank()?;
        let last = u32::from(max_repairs) + 1;
        let mut rejected = Vec::new();
        let mut number = 1;
        loop {
            let (spec, inputs) = attempt(request, &rejected);
            let response = self
                .executor
                .execute(&spec, &inputs, &RunContext::default())
                .await
                .map_err(|source| PlanError::Executor {
                    attempt: number,
                    source,
                })?;
            let answer = extract_toml(&response.output);
            let error = match request.check(&answer) {
                Ok(dag) => {
                    return Ok(Plan {
                        toml: answer,
                        dag,
                        attempts: number,
                    })
                }
                Err(error) => error,
            };
            on_invalid(&InvalidAttempt {
                attempt: number,
                error: &error,
            });
            if number == last {
                return Err(PlanError::Invalid {
                    attempts: number,
                    source: error,
                });
            }
            rejected.push(Rejected {
                answer,
                error: feedback(&error),
            });
            number += 1;
        }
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

impl PlanRequest<'_> {
    /// Fails if the goal is blank.
    fn check_not_blank(&self) -> Result<(), PlanError> {
        match self {
            Self::Goal(goal) if goal.trim().is_empty() => Err(PlanError::Empty { what: "goal" }),
            Self::Goal(_) => Ok(()),
        }
    }

    /// Validates an answer to this request.
    fn check(&self, answer: &str) -> Result<Dag, ConfigError> {
        match self {
            Self::Goal(_) => Planner::validate(answer),
        }
    }
}

/// Builds the spec and inputs of the attempt that follows the `rejected`
/// answers.
///
/// The first attempt for a goal is the planner's original call, so its cache
/// key has not changed. A repair adds `answer_<k>` and `error_<k>` for each
/// earlier attempt, then the `task`.
fn attempt(
    request: &PlanRequest<'_>,
    rejected: &[Rejected],
) -> (NodeSpec, HashMap<String, String>) {
    let (preamble, mut inputs) = match request {
        PlanRequest::Goal(goal) => (
            SYSTEM_PROMPT.to_owned(),
            vec![(GOAL_INPUT.to_owned(), goal.trim().to_owned())],
        ),
    };
    for (k, Rejected { answer, error }) in (1..).zip(rejected) {
        inputs.push((format!("answer_{k}"), answer.to_owned()));
        inputs.push((format!("error_{k}"), error.to_owned()));
    }
    if !rejected.is_empty() {
        inputs.push((TASK_INPUT.to_owned(), REPAIR_TASK.to_owned()));
    }
    let spec = NodeSpec {
        id: Planner::NODE_ID.into(),
        agent: AgentSpec {
            model: "openai:auto".into(),
            preamble,
            tools: vec![],
            providers: vec![],
            model_overrides: BTreeMap::new(),
        },
        inputs: inputs.iter().map(|(name, _)| name.to_owned()).collect(),
        budget: NodeBudget::default(),
    };
    (spec, inputs.into_iter().collect())
}

/// The text sent back to the model for `error`: its message, then the
/// message of each of its sources after `": "`, cut to its first 1,000
/// characters.
///
/// For a parse error this includes the `toml` crate's line, column and
/// snippet. No path but the fixed `<generated>` appears, so the text is the
/// same on every machine.
pub(crate) fn feedback(error: &ConfigError) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    truncate_chars(&text, MAX_FEEDBACK_CHARS).to_owned()
}

/// The first `max` characters of `text`, cut on a character boundary.
fn truncate_chars(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((end, _)) => &text[..end],
        None => text,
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
    use proptest::prelude::*;
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::replay::ResponseCache;

    fn sha256_hex(text: &str) -> String {
        Sha256::digest(text)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Both literals were computed from `src/planner.rs` at `a024059`, before
    /// the repair loop existed, so old caches still answer attempt 1.
    #[test]
    fn first_attempt_key_is_unchanged() {
        assert_eq!(
            sha256_hex(SYSTEM_PROMPT),
            "586b627d9d6464dc17400567b6e1fcf400aa35c90e53c93c464ece8b2e8d3348"
        );
        let goal = "Summarize a research paper and write a blog post";
        let (spec, inputs) = attempt(&PlanRequest::Goal(goal), &[]);
        let key = ResponseCache::key_for(&spec, &inputs, &RunContext::default())
            .map(|key| key.key)
            .unwrap_or_default();
        assert_eq!(
            key,
            "e9d9d3fe7274493200c5363ae4ccf386dfc1dddc0169e8e71b4825701ce275ce"
        );
    }

    /// A parse error whose snippet holds `chars` copies of a 3-byte character.
    fn long_parse_error(chars: usize) -> ConfigError {
        let answer = format!(
            "[[nodes]]\nid = \"a\"\npreamble = \"{}\" x\n",
            "€".repeat(chars)
        );
        match Planner::validate(&answer) {
            Err(error) => error,
            Ok(dag) => panic!("{dag:?} parsed"),
        }
    }

    fn full_text(error: &ConfigError) -> String {
        let mut text = error.to_string();
        let mut source = std::error::Error::source(error);
        while let Some(cause) = source {
            text = format!("{text}: {cause}");
            source = cause.source();
        }
        text
    }

    #[test]
    fn feedback_cuts_on_a_char_boundary() {
        let error = long_parse_error(2000);
        let full = full_text(&error);
        assert!(full.chars().count() > MAX_FEEDBACK_CHARS, "{full}");
        let cut = feedback(&error);
        assert_eq!(cut.chars().count(), MAX_FEEDBACK_CHARS);
        assert!(full.starts_with(&cut));
        assert!(cut.ends_with('€'), "{cut}");
    }

    #[test]
    fn short_feedback_is_whole() {
        let error = long_parse_error(1);
        assert_eq!(feedback(&error), full_text(&error));
        assert!(
            feedback(&error).contains("line 3, column"),
            "{}",
            feedback(&error)
        );
    }

    proptest! {
        #[test]
        fn feedback_is_a_char_prefix(text in ".{0,1200}") {
            let cut = truncate_chars(&text, MAX_FEEDBACK_CHARS);
            prop_assert!(cut.chars().count() <= MAX_FEEDBACK_CHARS);
            prop_assert!(text.starts_with(cut));
            if text.chars().count() <= MAX_FEEDBACK_CHARS {
                prop_assert_eq!(cut, text.as_str());
            }
        }
    }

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
