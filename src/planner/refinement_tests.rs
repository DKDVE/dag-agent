//! In-process tests of item 04's repair loop and `plan --refine`, moved from
//! `tests/plan_refinement.rs` (spec 06, AC7a). They drive [`Planner::plan`]
//! with [`ScriptedExecutor`] and never call an LLM. The binary tests stay in
//! `tests/plan_refinement.rs`.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use dag_agent::config::{ConfigError, NodeSpec};
use dag_agent::engine::{NodeError, NodeExecutor, NodeResponse};
use dag_agent::state::RunContext;

use super::{InvalidAttempt, Plan, PlanError, PlanRequest, Planner, RefineInput};

const GOAL: &str = "Summarize a research paper and write a blog post";

/// Builds TOML for nodes given as `(id, inputs)`.
fn pipeline(nodes: &[(&str, &[&str])]) -> String {
    nodes
        .iter()
        .map(|(id, inputs)| {
            format!(
                "[[nodes]]\nid = \"{id}\"\nmodel = \"openai:auto\"\n\
                 preamble = \"p\"\ninputs = {inputs:?}\n"
            )
        })
        .collect()
}

fn valid() -> String {
    pipeline(&[("a", &[]), ("b", &["a"])])
}

fn cyclic() -> String {
    pipeline(&[("a", &["b"]), ("b", &["a"])])
}

/// One call the scripted executor received: the spec and the inputs in
/// the order of `spec.inputs`.
#[derive(Debug, Clone)]
struct Call {
    spec: NodeSpec,
    inputs: Vec<(String, String)>,
}

impl Call {
    fn input(&self, name: &str) -> &str {
        self.inputs
            .iter()
            .find(|(id, _)| id == name)
            .map_or("", |(_, text)| text.as_str())
    }

    fn names(&self) -> Vec<&str> {
        self.inputs.iter().map(|(id, _)| id.as_str()).collect()
    }
}

/// Returns the next result of its script on each call, and records the call.
/// Once the script is used up, its last result is repeated.
struct ScriptedExecutor {
    script: Mutex<Vec<Result<String, NodeError>>>,
    calls: Mutex<Vec<Call>>,
}

impl ScriptedExecutor {
    fn new(script: Vec<Result<String, NodeError>>) -> Self {
        Self {
            script: Mutex::new(script.into_iter().rev().collect()),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn answers(answers: &[&str]) -> Self {
        Self::new(answers.iter().map(|a| Ok((*a).to_owned())).collect())
    }
}

#[async_trait]
impl NodeExecutor for ScriptedExecutor {
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        _ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        // Both locks are taken and released here, never across an await.
        self.calls.lock().unwrap().push(Call {
            spec: spec.clone(),
            inputs: spec
                .inputs
                .iter()
                .map(|id| (id.clone(), inputs.get(id).cloned().unwrap_or_default()))
                .collect(),
        });
        let mut script = self.script.lock().unwrap();
        let next = if script.len() > 1 {
            script.pop()
        } else {
            script.last().cloned()
        };
        next.unwrap_or_else(|| Err(NodeError::ProviderError("empty script".into())))
            .map(NodeResponse::new)
    }
}

/// Runs the planner over `executor` and returns its result, the calls made
/// and the feedback of each invalid attempt.
async fn run_plan(
    executor: ScriptedExecutor,
    request: PlanRequest<'_>,
    max_repairs: u8,
) -> (Result<Plan, PlanError>, Vec<Call>, Vec<(u32, String)>) {
    let executor = std::sync::Arc::new(executor);
    let planner = Planner::new(Box::new(Shared(std::sync::Arc::clone(&executor))));
    let mut invalid = Vec::new();
    let result = planner
        .plan(&request, max_repairs, &mut |a: &InvalidAttempt<'_>| {
            invalid.push((a.attempt, a.feedback()));
        })
        .await;
    let calls = executor.calls.lock().unwrap().clone();
    (result, calls, invalid)
}

/// Lets a test keep a handle on the executor it gives the planner.
struct Shared(std::sync::Arc<ScriptedExecutor>);

#[async_trait]
impl NodeExecutor for Shared {
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        self.0.execute(spec, inputs, ctx).await
    }
}

#[tokio::test]
async fn repair_inputs_are_in_order() {
    let executor = ScriptedExecutor::answers(&[&cyclic(), "not = [toml", &valid()]);
    let (result, calls, invalid) = run_plan(executor, PlanRequest::Goal(GOAL), 3).await;
    let plan = result.unwrap();
    assert_eq!(plan.attempts, 3);
    assert_eq!(plan.toml, valid());
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].names(), ["goal"]);
    assert_eq!(calls[1].names(), ["goal", "answer_1", "error_1", "task"]);
    assert_eq!(
        calls[2].names(),
        ["goal", "answer_1", "error_1", "answer_2", "error_2", "task"]
    );
    let third = &calls[2];
    assert_eq!(third.input("goal"), GOAL);
    assert_eq!(third.input("answer_1"), cyclic());
    assert_eq!(third.input("error_1"), "cycle detected: a -> b -> a");
    assert_eq!(third.input("answer_2"), "not = [toml\n");
    assert!(third
        .input("error_2")
        .starts_with("failed to parse config file `<generated>`: TOML parse error at line 1"));
    assert!(third.input("task").contains("failed validation"));
    // Every attempt is the same node with the same agent settings.
    assert!(calls
        .iter()
        .all(|call| call.spec.id == Planner::NODE_ID && call.spec.agent == calls[0].spec.agent));
    assert_eq!(invalid.len(), 2);
    assert_eq!(invalid[0], (1, third.input("error_1").to_owned()));
}

#[tokio::test]
async fn invalid_answers_give_up_after_the_last_repair() {
    for (max_repairs, calls_made) in [(0_u8, 1_usize), (3, 4), (10, 11)] {
        let executor = ScriptedExecutor::answers(&[&cyclic()]);
        let (result, calls, invalid) =
            run_plan(executor, PlanRequest::Goal(GOAL), max_repairs).await;
        assert_eq!(calls.len(), calls_made);
        assert_eq!(invalid.len(), calls_made);
        match result {
            Err(PlanError::Invalid { attempts, source }) => {
                assert_eq!(attempts as usize, calls_made);
                assert!(matches!(source, ConfigError::CycleDetected { .. }));
            }
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn each_executor_error_stops_the_loop() {
    for error in [
        NodeError::ProviderError("HTTP 401".into()),
        NodeError::Timeout("60 s".into()),
        NodeError::BudgetExhausted("max_tokens".into()),
    ] {
        let executor = ScriptedExecutor::new(vec![Ok(cyclic()), Err(error.clone()), Ok(valid())]);
        let (result, calls, _) = run_plan(executor, PlanRequest::Goal(GOAL), 3).await;
        assert_eq!(calls.len(), 2, "{error:?}");
        match result {
            Err(PlanError::Executor { attempt, source }) => {
                assert_eq!(attempt, 2);
                assert_eq!(source, error);
            }
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn blank_goal_is_rejected_before_any_call() {
    let (result, calls, _) = run_plan(
        ScriptedExecutor::answers(&[&valid()]),
        PlanRequest::Goal(" \n"),
        3,
    )
    .await;
    assert!(
        matches!(result, Err(PlanError::Empty { what: "goal" })),
        "{result:?}"
    );
    assert!(calls.is_empty());
}

/// The detail the `toml` crate gives, with all sources, as
/// `Planner::validate` reports it.
fn full_error(answer: &str) -> String {
    let error = Planner::validate(answer).unwrap_err();
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    text
}

#[tokio::test]
async fn parse_error_detail_is_fed_back() {
    // Run 1: a syntax error at line 3, column 9.
    let bad = "[[nodes]]\nid = \"a\"\nmodel = openai:auto\npreamble = \"p\"\n";
    let executor = ScriptedExecutor::answers(&[bad, &valid()]);
    let (result, calls, invalid) = run_plan(executor, PlanRequest::Goal(GOAL), 3).await;
    assert!(result.is_ok(), "{result:?}");
    let error_1 = calls[1].input("error_1");
    assert!(error_1.contains("line 3, column 9"), "{error_1}");
    assert_eq!(invalid[0].1, error_1);

    // Run 2: a 2,000-character line of multi-byte characters inside the
    // error's snippet.
    let long = format!(
        "[[nodes]]\nid = \"a\"\npreamble = \"{}\" x\n",
        "é".repeat(2000)
    );
    let full = full_error(&long);
    assert!(
        full.chars().count() > 1000,
        "the toml crate no longer quotes long lines: {full}"
    );
    let executor = ScriptedExecutor::answers(&[&long, &valid()]);
    let (result, calls, invalid) = run_plan(executor, PlanRequest::Goal(GOAL), 3).await;
    assert!(result.is_ok(), "{result:?}");
    let error_1 = calls[1].input("error_1");
    assert_eq!(error_1.chars().count(), 1000);
    assert!(full.starts_with(error_1));
    assert_eq!(invalid[0].1, error_1);
}

#[tokio::test]
async fn blank_instruction_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("p.toml");
    std::fs::write(&path, valid()).unwrap();
    let input = RefineInput::load(&path).unwrap();
    let request = PlanRequest::Refine {
        input: &input,
        instruction: "  ",
    };
    let (result, calls, _) = run_plan(ScriptedExecutor::answers(&[&valid()]), request, 3).await;
    assert!(
        matches!(
            result,
            Err(PlanError::Empty {
                what: "instruction"
            })
        ),
        "{result:?}"
    );
    assert!(calls.is_empty());
}

/// A refinement keeps the tools a node had, and may drop them, but cannot
/// add one, change one or move one to another node.
#[tokio::test]
async fn refinement_cannot_add_or_change_tools() {
    let tool = |extra: &str| {
        format!(
            "\n[[nodes.tools]]\nname = \"add\"\ndescription = \"d\"\nmodule = \"add.wasm\"\n{extra}\n"
        )
    };
    let (a, b) = (pipeline(&[("a", &[])]), pipeline(&[("b", &["a"])]));
    let original = format!("{a}{}{b}", tool(""));
    let input = RefineInput::from_text(original.clone(), std::path::Path::new("p.toml")).unwrap();
    let check = |answer: &str| super::validate_refinement(answer, &input);

    check(&original).unwrap();
    check(&format!("{a}{b}")).unwrap();
    for (what, answer) in [
        ("changed", format!("{a}{}{b}", tool("folders = [\"..\"]"))),
        ("moved", format!("{a}{b}{}", tool(""))),
    ] {
        let error = check(&answer).unwrap_err();
        assert!(
            matches!(error, ConfigError::GeneratedTool { .. }),
            "{what}: {error:?}"
        );
    }
}
