//! Generates a pipeline from a goal written in natural language, or refines
//! an existing one, and repairs answers that fail validation.

mod error;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use toml_edit::{DocumentMut, Item, Key, RawString, Table};

use dag_agent::config::{AgentSpec, ConfigError, Dag, NodeBudget, NodeSpec};
#[cfg(test)]
use dag_agent::engine::NodeError;
use dag_agent::engine::NodeExecutor;
use dag_agent::state::RunContext;

pub use error::PlanError;

/// Name of the input that holds the goal, which heads it in the user message.
const GOAL_INPUT: &str = "goal";

/// Name of the input that holds the pipeline being refined.
const PIPELINE_INPUT: &str = "pipeline";

/// Name of the input that holds a refinement's instruction.
const INSTRUCTION_INPUT: &str = "instruction";

/// Name of the last input of a refinement or repair: what the model is asked
/// to do.
const TASK_INPUT: &str = "task";

/// Root items of a pipeline file that a refinement never shows the model.
const PROVIDER_KEYS: [&str; 3] = ["provider", "providers", "default_provider"];

/// Path used in the messages of errors in generated text.
const GENERATED_PATH: &str = "<generated>";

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
    /// A change to an existing pipeline.
    Refine {
        /// The pipeline file to change.
        input: &'a RefineInput,
        /// What to change, in natural language.
        instruction: &'a str,
    },
}

/// A pipeline file to refine, read once and validated.
///
/// The model is shown the file without its provider settings
/// ([`stripped`](Self::stripped)); they are put back, unchanged, into the
/// refined pipeline.
#[derive(Debug)]
pub struct RefineInput {
    text: String,
    dag: Dag,
    stripped: String,
    sections: ProviderSections,
}

/// The provider settings removed from a refined file, and where they were.
#[derive(Debug)]
struct ProviderSections {
    /// The removed root items, keys and comments included, in file order.
    items: Vec<(Key, Item)>,
    /// Position of the file's first `[[nodes]]` header, if it has one.
    /// Provider tables before it are put back before the answer's tables.
    first_nodes: Option<usize>,
    /// The file's line ending: `\r\n` if its first line ends in one,
    /// otherwise `\n`. The refined pipeline is written with it.
    line_ending: &'static str,
}

impl RefineInput {
    /// Reads and validates `path` with the same checks as
    /// [`Dag::from_toml`], and removes its provider settings from the text
    /// the model is shown.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Io`] if the file cannot be read, otherwise any error of
    /// [`Dag::from_toml`].
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_text(text, path)
    }

    /// As [`load`](Self::load), for text already read; `path` is only used
    /// in error messages.
    fn from_text(text: String, path: &Path) -> Result<Self, ConfigError> {
        let dag = Dag::parse(&text, path)?;
        let mut doc: DocumentMut = text.parse().map_err(|error| edit_error(path, error))?;
        let first_nodes = doc
            .get("nodes")
            .and_then(Item::as_array_of_tables)
            .and_then(|nodes| nodes.iter().filter_map(Table::position).min());
        let root = doc.as_table_mut();
        let names: Vec<String> = root
            .iter()
            .map(|(key, _)| key)
            .filter(|key| PROVIDER_KEYS.contains(key))
            .map(str::to_owned)
            .collect();
        // `remove_entry` keeps the key's own comments, which `remove` drops.
        let items = names
            .iter()
            .filter_map(|name| root.remove_entry(name))
            .collect();
        let stripped = doc.to_string();
        let line_ending = line_ending(&text);
        Ok(Self {
            text,
            dag,
            stripped,
            sections: ProviderSections {
                items,
                first_nodes,
                line_ending,
            },
        })
    }

    /// The file's text, hashed for the cache name; the model is sent
    /// [`stripped`](Self::stripped).
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The pipeline parsed from [`text`](Self::text).
    pub fn dag(&self) -> &Dag {
        &self.dag
    }

    /// [`text`](Self::text) without `[provider]`, `[providers.<name>]` and
    /// `default_provider`: what the model is shown.
    pub fn stripped(&self) -> &str {
        &self.stripped
    }

    /// Number of nodes in the input.
    pub fn node_count(&self) -> usize {
        self.dag.nodes.len()
    }
}

/// A validated pipeline and how it was reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The pipeline's TOML: for a goal, the text extracted from the reply;
    /// for a refinement, that text with the input's provider settings put
    /// back. Ends in exactly one newline.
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
    /// Pass a [`CachedExecutor`](dag_agent::replay::CachedExecutor) to record the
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
    ///
    /// Only tests call it; `dag-agent plan` uses [`plan`](Self::plan).
    #[cfg(test)]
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
    /// - [`PlanError::Empty`] if the goal or the instruction is blank, before
    ///   any call.
    /// - [`PlanError::Executor`] as soon as an attempt's call fails; no
    ///   further call is made.
    /// - [`PlanError::Invalid`] if the answer of the last allowed attempt is
    ///   still invalid.
    /// - [`PlanError::Restore`] if a refinement's provider settings cannot be
    ///   put back into its valid answer, which would be a bug.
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
                        toml: request.finish(answer, &dag)?,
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
    /// `[providers.<name>]`, [`ConfigError::GeneratedTool`] if it gives a
    /// node a tool, or any error
    /// of [`Dag::from_toml`] other than [`ConfigError::Io`].
    pub fn validate(toml_str: &str) -> Result<Dag, ConfigError> {
        let dag = Dag::parse(toml_str, Path::new(GENERATED_PATH))?;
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
        // Nor may it name a module to run or grant itself folders.
        check_tools(&dag, None)?;
        check_size(&dag)?;
        Ok(dag)
    }
}

/// Rejects a pipeline without nodes or with more than [`MAX_NODES`].
fn check_size(dag: &Dag) -> Result<(), ConfigError> {
    if dag.nodes.is_empty() {
        return Err(ConfigError::Empty);
    }
    if dag.nodes.len() > MAX_NODES {
        return Err(ConfigError::TooManyNodes {
            count: dag.nodes.len(),
            max: MAX_NODES,
        });
    }
    Ok(())
}

/// Rejects the first tool that is not identical to one the node of the same
/// ID has in `original`; every tool if there is no original.
fn check_tools(dag: &Dag, original: Option<&Dag>) -> Result<(), ConfigError> {
    for node in &dag.nodes {
        let known = original
            .and_then(|dag| dag.nodes.iter().find(|before| before.id == node.id))
            .map_or(&[][..], |before| &before.agent.tools);
        if let Some(tool) = node.agent.tools.iter().find(|&tool| !known.contains(tool)) {
            return Err(ConfigError::GeneratedTool {
                node: node.id.clone(),
                tool: tool.name.clone(),
            });
        }
    }
    Ok(())
}

/// Validates a refinement's answer against the file it refines.
///
/// The answer may not set provider settings. The input's are copied in
/// before the usual checks, so a node's `providers` or `model_overrides`
/// naming a provider the input does not define is rejected. Nor may it add
/// or change a tool ([`check_tools`]).
fn validate_refinement(answer: &str, input: &RefineInput) -> Result<Dag, ConfigError> {
    let mut dag: Dag = toml::from_str(answer).map_err(|source| ConfigError::Parse {
        path: GENERATED_PATH.into(),
        source: Box::new(source),
    })?;
    let section = if dag.provider.is_some() {
        Some("[provider]")
    } else if dag.providers.is_some() {
        Some("[providers.<name>]")
    } else if dag.default_provider.is_some() {
        Some("default_provider")
    } else {
        None
    };
    if let Some(section) = section {
        return Err(ConfigError::ProviderInRefinement { section });
    }
    // Owned copies: every attempt borrows the input, and each answer's
    // `Dag` must own its settings.
    let original = input.dag();
    dag.provider = original.provider.clone();
    dag.providers = original.providers.clone();
    dag.default_provider = original.default_provider.clone();
    dag.validate()?;
    check_tools(&dag, Some(original))?;
    check_size(&dag)?;
    Ok(dag)
}

/// Puts the input's provider settings back into a valid refinement `answer`,
/// whose pipeline with those settings is `dag`, and returns the text.
///
/// Provider tables keep their side of the nodes: those before the input's
/// first `[[nodes]]` are printed before the answer's tables, the others
/// after them, each group in its original order. Root values such as
/// `default_provider` are printed with the root, before every table.
fn restore(answer: &str, input: &RefineInput, dag: &Dag) -> Result<String, PlanError> {
    let mut doc: DocumentMut = answer.parse().map_err(|error| PlanError::Restore {
        reason: feedback(&edit_error(Path::new(GENERATED_PATH), error)),
    })?;
    let sections = &input.sections;
    let mut restored = Vec::new();
    for (_, item) in &sections.items {
        header_positions(item, &mut restored);
    }
    restored.sort_unstable();
    let (before, after): (Vec<usize>, Vec<usize>) = restored
        .iter()
        .partition(|&&position| sections.first_nodes.is_some_and(|first| position < first));
    let mut largest = 0;
    let shift = before.len();
    // Root values and the tables before the nodes print before the answer's
    // first table.
    let restored_first = shift > 0
        || sections.items.iter().any(|(_, item)| match item {
            Item::Value(_) => true,
            Item::Table(table) => table.is_dotted(),
            Item::None | Item::ArrayOfTables(_) => false,
        });
    // The answer's first table, whatever number `toml_edit` gave it.
    let mut first_answer_table = None;
    each_table_mut(doc.as_table_mut(), &mut |table| {
        if let Some(position) = table.position().filter(|_| has_header(table)) {
            first_answer_table =
                Some(first_answer_table.map_or(position, |first: usize| first.min(position)));
        }
    });
    each_table_mut(doc.as_table_mut(), &mut |table| {
        if let Some(position) = table.position() {
            table.set_position(position + shift);
            largest = largest.max(position + shift);
            if restored_first && Some(position) == first_answer_table && has_header(table) {
                add_blank_line(table, sections.line_ending);
            }
        }
    });
    // The tables before the nodes take 1..=before.len(), so the tables after
    // start past both them and the answer's tables.
    let start = largest.max(before.len());
    let new_positions: HashMap<usize, usize> = before
        .iter()
        .zip(1..)
        .chain(after.iter().zip(start + 1..))
        .map(|(&old, new)| (old, new))
        .collect();
    let first_header = new_positions
        .values()
        .copied()
        .chain(first_answer_table.map(|position| position + shift))
        .min();
    let root = doc.as_table_mut();
    for (key, item) in &sections.items {
        // Owned copies: the input is borrowed by every attempt.
        let mut item = item.clone();
        place_tables(
            &mut item,
            &new_positions,
            first_header,
            sections.line_ending,
        );
        root.insert_formatted(key, item);
    }
    let text = with_line_ending(doc.to_string().trim_end(), sections.line_ending);
    let parsed =
        Dag::parse(&text, Path::new(GENERATED_PATH)).map_err(|error| PlanError::Restore {
            reason: feedback(&error),
        })?;
    if parsed != *dag {
        return Err(PlanError::Restore {
            reason: "the restored file differs from the validated pipeline".into(),
        });
    }
    Ok(text)
}

/// Whether `table` is printed with a `[header]` of its own.
fn has_header(table: &Table) -> bool {
    !table.is_dotted() && !table.is_implicit()
}

/// Adds the position of every table with a header in `item`, at any depth.
fn header_positions(item: &Item, out: &mut Vec<usize>) {
    let mut visit = |table: &Table| {
        if has_header(table) {
            out.extend(table.position());
        }
        for (_, child) in table.iter() {
            header_positions(child, out);
        }
    };
    match item {
        Item::Table(table) => visit(table),
        Item::ArrayOfTables(tables) => tables.iter().for_each(visit),
        Item::None | Item::Value(_) => {}
    }
}

/// Calls `f` on every table below `table`, at any depth, parents first.
fn each_table_mut(table: &mut Table, f: &mut dyn FnMut(&mut Table)) {
    for (_, item) in table.iter_mut() {
        match item {
            Item::Table(child) => {
                f(child);
                each_table_mut(child, f);
            }
            Item::ArrayOfTables(tables) => {
                for child in tables.iter_mut() {
                    f(child);
                    each_table_mut(child, f);
                }
            }
            Item::None | Item::Value(_) => {}
        }
    }
}

/// Moves each restored table with a header in `item` to its new position,
/// and gives it a blank line before its header if another table is printed
/// before it and its comments have none.
fn place_tables(
    item: &mut Item,
    new_positions: &HashMap<usize, usize>,
    first: Option<usize>,
    line_ending: &str,
) {
    let Item::Table(table) = item else {
        return;
    };
    if has_header(table) {
        if let Some(&position) = table.position().and_then(|old| new_positions.get(&old)) {
            table.set_position(position);
            if first.is_some_and(|first| position > first) {
                add_blank_line(table, line_ending);
            }
        }
    }
    for (_, child) in table.iter_mut() {
        place_tables(child, new_positions, first, line_ending);
    }
}

/// Puts a blank line before `table`'s header unless its prefix starts with
/// one, using `line_ending`. A table without a prefix of its own already
/// gets one when printed.
fn add_blank_line(table: &mut Table, line_ending: &str) {
    let Some(prefix) = table.decor().prefix().and_then(RawString::as_str) else {
        return;
    };
    if !prefix
        .trim_start_matches([' ', '\t'])
        .starts_with(['\n', '\r'])
    {
        let prefix = format!("{line_ending}{prefix}");
        table.decor_mut().set_prefix(prefix);
    }
}

/// The line ending of `text`: `\r\n` if its first line ends in one,
/// otherwise `\n`.
fn line_ending(text: &str) -> &'static str {
    match text.split_once('\n') {
        Some((first, _)) if first.ends_with('\r') => "\r\n",
        _ => "\n",
    }
}

/// `text` with every line ending made `line_ending`, and one at the end.
///
/// The model's answer has `\n` endings whatever the input's are. A newline
/// inside a multi-line string reads as `\n` either way, so this changes no
/// value; `restore` checks that the result parses to the validated pipeline.
fn with_line_ending(text: &str, line_ending: &str) -> String {
    let mut out = String::with_capacity(text.len() + line_ending.len());
    for line in text.lines() {
        out.push_str(line);
        out.push_str(line_ending);
    }
    out
}

/// A `toml_edit` error as the `toml` crate's, for [`ConfigError::Parse`].
///
/// Text that `toml` has parsed is also valid for `toml_edit`, so this does
/// not happen in practice.
fn edit_error(path: &Path, error: toml_edit::TomlError) -> ConfigError {
    ConfigError::Parse {
        path: path.to_path_buf(),
        source: Box::new(<toml::de::Error as serde::de::Error>::custom(error)),
    }
}

impl PlanRequest<'_> {
    /// Fails if the goal or the instruction is blank.
    fn check_not_blank(&self) -> Result<(), PlanError> {
        match self {
            Self::Goal(goal) if goal.trim().is_empty() => Err(PlanError::Empty { what: "goal" }),
            Self::Refine { instruction, .. } if instruction.trim().is_empty() => {
                Err(PlanError::Empty {
                    what: "instruction",
                })
            }
            Self::Goal(_) | Self::Refine { .. } => Ok(()),
        }
    }

    /// Validates an answer to this request.
    fn check(&self, answer: &str) -> Result<Dag, ConfigError> {
        match self {
            Self::Goal(_) => Planner::validate(answer),
            Self::Refine { input, .. } => validate_refinement(answer, input),
        }
    }

    /// The text of a valid `answer`, whose pipeline is `dag`.
    fn finish(&self, answer: String, dag: &Dag) -> Result<String, PlanError> {
        match self {
            Self::Goal(_) => Ok(answer),
            Self::Refine { input, .. } => restore(&answer, input, dag),
        }
    }
}

/// The passages of [`SYSTEM_PROMPT`] that a refinement's prompt replaces,
/// each with its replacement.
fn refine_passages() -> [(&'static str, String); 4] {
    [
        (
            "Given a goal, respond",
            "Given a pipeline and an instruction, respond".into(),
        ),
        (
            "- Keep it to 2-5 nodes.",
            format!("- Keep the number of nodes unless the instruction changes it, and never use more than {MAX_NODES}."),
        ),
        (
            "- Each node has: id, model (always 'openai:auto'), preamble, inputs.",
            "- Each node has: id, model, preamble, inputs. Keep each existing node's model; new nodes use 'openai:auto'.".into(),
        ),
        (
            "- Do not give nodes tools.",
            "- Keep existing nodes' tools; do not give new nodes tools.".into(),
        ),
    ]
}

/// The system prompt of a refinement: [`SYSTEM_PROMPT`] with the passages
/// of [`refine_passages`] replaced.
fn refine_prompt() -> String {
    refine_passages()
        .iter()
        .fold(SYSTEM_PROMPT.to_owned(), |prompt, (old, new)| {
            prompt.replacen(old, new, 1)
        })
}

/// What every refinement attempt asks for.
fn refine_task() -> String {
    format!(
        "Change the pipeline above as the instruction says. Keep the settings of existing nodes, \
         including `model`, `providers` and `model_overrides`, unless the instruction changes them. \
         Keep the number of nodes unless the instruction changes it, and never use more than {MAX_NODES}. \
         Do not add `[provider]`, `[providers.<name>]` or `default_provider`; they are kept from the \
         original file. Reply with the complete pipeline.toml only."
    )
}

/// Builds the spec and inputs of the attempt that follows the `rejected`
/// answers.
///
/// The first attempt for a goal is the planner's original call, so its cache
/// key has not changed. A refinement sends the stripped pipeline, the
/// instruction and its `task`. A repair adds `answer_<k>` and `error_<k>` for
/// each earlier attempt, before the `task`.
fn attempt(
    request: &PlanRequest<'_>,
    rejected: &[Rejected],
) -> (NodeSpec, HashMap<String, String>) {
    let (preamble, mut inputs, task) = match request {
        PlanRequest::Goal(goal) => (
            SYSTEM_PROMPT.to_owned(),
            vec![(GOAL_INPUT.to_owned(), goal.trim().to_owned())],
            None,
        ),
        PlanRequest::Refine { input, instruction } => (
            refine_prompt(),
            vec![
                (PIPELINE_INPUT.to_owned(), input.stripped().to_owned()),
                (INSTRUCTION_INPUT.to_owned(), instruction.trim().to_owned()),
            ],
            Some(refine_task()),
        ),
    };
    for (k, Rejected { answer, error }) in (1..).zip(rejected) {
        inputs.push((format!("answer_{k}"), answer.to_owned()));
        inputs.push((format!("error_{k}"), error.to_owned()));
    }
    let task = match (task, rejected.is_empty()) {
        (task, true) => task,
        (Some(task), false) => Some(format!("{task}\n\n{REPAIR_TASK}")),
        (None, false) => Some(REPAIR_TASK.to_owned()),
    };
    inputs.extend(task.map(|task| (TASK_INPUT.to_owned(), task)));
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
    use dag_agent::replay::ResponseCache;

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

    #[test]
    fn refine_prompt_states_the_limit() {
        let prompt = refine_prompt();
        assert!(
            prompt.contains(&format!("never use more than {MAX_NODES}")),
            "{prompt}"
        );
        assert!(!prompt.contains("2-5"), "{prompt}");
        assert!(refine_task().contains(&format!("never use more than {MAX_NODES}")));
    }

    #[test]
    fn refine_prompt_replaces_exactly_four_passages() {
        let prompt = refine_prompt();
        for (old, new) in refine_passages() {
            assert_eq!(SYSTEM_PROMPT.matches(old).count(), 1, "{old}");
            assert!(!prompt.contains(old), "{old}");
            assert_eq!(prompt.matches(new.as_str()).count(), 1, "{new}");
        }
        // Putting the four passages back gives the goal prompt unchanged.
        let back = refine_passages().iter().fold(prompt, |prompt, (old, new)| {
            prompt.replacen(new.as_str(), old, 1)
        });
        assert_eq!(back, SYSTEM_PROMPT);
    }

    const NODES: &str = "[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n\n\
        [[nodes]]\nid = \"b\"\nmodel = \"openai:auto\"\npreamble = \"q\"\ninputs = [\"a\"]\n";

    fn input(text: &str) -> RefineInput {
        match RefineInput::from_text(text.to_owned(), Path::new("p.toml")) {
            Ok(input) => input,
            Err(error) => panic!("{error}: {text}"),
        }
    }

    /// The model answers with the stripped text, as `extract_toml` gives it.
    fn round_trip(text: &str) -> String {
        let input = input(text);
        let answer = extract_toml(input.stripped());
        let dag = match validate_refinement(&answer, &input) {
            Ok(dag) => dag,
            Err(error) => panic!("{error}: {answer}"),
        };
        let restored = match restore(&answer, &input, &dag) {
            Ok(text) => text,
            Err(error) => panic!("{error}: {answer}"),
        };
        assert_eq!(Planner::validate_any(&restored), *input.dag(), "{restored}");
        restored
    }

    impl Planner {
        /// Parses text that may have provider settings.
        fn validate_any(text: &str) -> Dag {
            match Dag::parse(text, Path::new(GENERATED_PATH)) {
                Ok(dag) => dag,
                Err(error) => panic!("{error}: {text}"),
            }
        }
    }

    #[test]
    fn strip_and_restore_round_trip() {
        let named = format!(
            "# The pipeline.\n\n# Which provider serves nodes by default.\n\
             default_provider = \"primary\"\n\n\
             # Primary endpoint.\n[providers.primary]\nbase_url = \"http://primary.example/v1\"\n\
             api_key_env = \"PRIMARY_KEY\" # set in CI\n\n\
             [providers.backup]\nbase_url = \"http://backup.example/v1\"\napi_key_env = \"BACKUP_KEY\"\n\n\
             {NODES}"
        );
        let shorthand_after = format!(
            "{NODES}\n# Local server.\n[provider]\nbase_url = \"http://local.example/v1\"\n\
             api_key_env = \"LOCAL_KEY\"\n"
        );
        let shorthand_first = format!(
            "# Top comment.\n[provider]\nbase_url = \"http://local.example/v1\"\n\
             api_key_env = \"LOCAL_KEY\"\n\n{NODES}"
        );
        let explicit_parent = format!(
            "default_provider = \"a\"\n\n[providers]\n\n[providers.a]\nbase_url = \"http://a.example/v1\"\n\
             api_key_env = \"A_KEY\"\n\n{NODES}"
        );
        let inline = format!(
            "provider = {{ base_url = \"http://inline.example/v1\", api_key_env = \"INLINE_KEY\" }}\n\n{NODES}"
        );
        let dotted = format!(
            "provider.base_url = \"http://dotted.example/v1\"\nprovider.api_key_env = \"DOTTED_KEY\"\n\n{NODES}"
        );
        let none = format!("# Only nodes.\n{NODES}");
        // Layouts that print back exactly as they were written.
        for text in [
            &named,
            &shorthand_after,
            &shorthand_first,
            &explicit_parent,
            &inline,
            &dotted,
            &none,
        ] {
            let stripped = input(text).stripped().to_owned();
            for secret in [".example", "_KEY", "default_provider"] {
                assert!(!stripped.contains(secret), "{secret} in {stripped}");
            }
            assert!(stripped.contains("id = \"b\""), "{stripped}");
            assert_eq!(round_trip(text), *text);
        }

        // An answer whose tables differ from the input's still gets every
        // section back, on its own side of the nodes.
        let one_node = "[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n\
            [nodes.budget]\nmax_tokens = 100\n";
        for (text, kept) in [
            (&named, "# Primary endpoint.\n[providers.primary]\nbase_url = \"http://primary.example/v1\"\napi_key_env = \"PRIMARY_KEY\" # set in CI\n"),
            (&shorthand_after, "\n# Local server.\n[provider]\nbase_url = \"http://local.example/v1\"\napi_key_env = \"LOCAL_KEY\"\n"),
        ] {
            let input = input(text);
            let dag = validate_refinement(one_node, &input).unwrap_or_else(|e| panic!("{e}"));
            let restored = restore(one_node, &input, &dag).unwrap_or_else(|e| panic!("{e}"));
            assert!(restored.contains(kept), "{restored}");
            assert!(restored.contains("[nodes.budget]\nmax_tokens = 100\n"), "{restored}");
        }
        let input = input(&named);
        let dag = validate_refinement(one_node, &input).unwrap_or_else(|e| panic!("{e}"));
        let restored = restore(one_node, &input, &dag).unwrap_or_else(|e| panic!("{e}"));
        assert!(restored.starts_with("# The pipeline.\n\n# Which provider serves nodes by default.\ndefault_provider = \"primary\"\n"), "{restored}");
        assert!(
            restored.find("[providers.backup]") < restored.find("[[nodes]]"),
            "{restored}"
        );
    }

    /// Whether `text` has a `\n` that is not part of a `\r\n`.
    fn has_bare_lf(text: &str) -> bool {
        text.replace("\r\n", "").contains('\n')
    }

    #[test]
    fn crlf_input_is_restored_with_crlf() {
        let lf = format!(
            "# Which provider serves nodes by default.\ndefault_provider = \"primary\"\n\n\
             {NODES}\n# Primary endpoint.\n[providers.primary]\nbase_url = \"http://primary.example/v1\"\n\n\
             [providers.backup]\nbase_url = \"http://backup.example/v1\"\n"
        );
        let crlf = lf.replace('\n', "\r\n");
        let input = input(&crlf);
        // The model answers with `\n` endings, a multi-line preamble and no
        // blank lines of its own.
        let answer = "[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"\"\"\nLine one.\nLine two.\"\"\"\n\
            [[nodes]]\nid = \"b\"\nmodel = \"openai:auto\"\npreamble = \"q\"\ninputs = [\"a\"]\n";
        let dag = validate_refinement(answer, &input).unwrap_or_else(|e| panic!("{e}"));
        let restored = restore(answer, &input, &dag).unwrap_or_else(|e| panic!("{e}"));
        assert!(!has_bare_lf(&restored), "{restored:?}");
        assert!(
            restored.ends_with("\r\n") && !restored.ends_with("\r\n\r\n"),
            "{restored:?}"
        );
        assert!(
            restored.contains("default_provider = \"primary\"\r\n\r\n[[nodes]]"),
            "{restored:?}"
        );
        assert!(
            restored.contains("\r\n\r\n# Primary endpoint.\r\n[providers.primary]\r\n"),
            "{restored:?}"
        );
        // The preamble reads the same as in the answer.
        assert_eq!(Planner::validate_any(&restored), dag);
        assert_eq!(dag.nodes[0].agent.preamble, "Line one.\nLine two.");

        // An input with `\n` endings keeps them, and the same answer comes
        // back without a `\r`.
        let input = super::tests::input(&lf);
        let dag = validate_refinement(answer, &input).unwrap_or_else(|e| panic!("{e}"));
        let restored = restore(answer, &input, &dag).unwrap_or_else(|e| panic!("{e}"));
        assert!(!restored.contains('\r'), "{restored:?}");
        assert_eq!(line_ending("a = 1\r\nb = 2\n"), "\r\n");
        assert_eq!(line_ending("a = 1\nb = 2\r\n"), "\n");
        assert_eq!(line_ending("a = 1"), "\n");
    }

    #[test]
    fn unknown_provider_in_answer_is_rejected() {
        let input = input(&format!(
            "[providers.primary]\nbase_url = \"http://p/v1\"\n\n{NODES}"
        ));
        let answer = |name: &str| {
            format!("[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\nproviders = [\"{name}\"]\n")
        };
        let result = validate_refinement(&answer("nope"), &input);
        assert!(
            matches!(result, Err(ConfigError::UnknownProvider { .. })),
            "{result:?}"
        );
        assert!(validate_refinement(&answer("primary"), &input).is_ok());
    }

    #[test]
    fn answer_with_provider_section_is_rejected() {
        let input = input(NODES);
        for (extra, section, as_goal) in [
            (
                "[provider]\nbase_url = \"http://x/v1\"\n",
                "[provider]",
                false,
            ),
            (
                "[providers.x]\nbase_url = \"http://x/v1\"\n",
                "[providers.<name>]",
                false,
            ),
            ("default_provider = \"default\"\n", "default_provider", true),
        ] {
            let answer = if extra.starts_with('[') {
                format!("{NODES}\n{extra}")
            } else {
                format!("{extra}\n{NODES}")
            };
            match validate_refinement(&answer, &input) {
                Err(ConfigError::ProviderInRefinement { section: got }) => assert_eq!(got, section),
                other => panic!("{other:?}"),
            }
            // A goal's answer is checked as before.
            let goal = Planner::validate(&answer);
            if as_goal {
                assert!(goal.is_ok(), "{goal:?}");
            } else {
                assert!(
                    matches!(goal, Err(ConfigError::GeneratedProvider { .. })),
                    "{goal:?}"
                );
            }
        }
        assert_eq!(
            ConfigError::ProviderInRefinement { section: "[provider]" }.to_string(),
            "a refined pipeline may not set [provider]; the original file's provider settings are kept"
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

#[cfg(test)]
mod planner_tests;
#[cfg(test)]
mod refinement_tests;
