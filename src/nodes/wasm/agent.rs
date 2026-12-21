//! Connects a node's tools to rig's agent loop (spec 07, Design 6).

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};

use rig::agent::{AgentHook, HookContext, OutcomeAction, OutcomeEvent};
use rig::message::ToolName;
use rig::run::PromptResponse;
use rig::tool::{DynamicTool, ToolExecutionError, ToolOutput};
use rig::AgentBuilder;
use serde_json::{json, Value};

use super::WasmTools;
use crate::config::{hash_folder, ToolSpec};
use crate::engine::{NodeError, ToolCall, ToolResult};
use crate::nodes::llm::Answer;

/// What the model is told about a call without a string `input`.
const BAD_ARGUMENTS: &str = "the arguments must be an object with a string field `input`";

/// The tools of one node, for every attempt to run it.
#[derive(Clone)]
pub(in crate::nodes) struct Toolbox {
    runner: WasmTools,
    /// Owned, since rig keeps the tools for as long as an agent lives.
    tools: Arc<[ToolSpec]>,
    max_calls: u32,
}

impl Toolbox {
    /// Compiles `tools`, which may make at most `max_calls` calls an attempt.
    ///
    /// # Errors
    ///
    /// Any error of [`WasmTools::prepare`], and
    /// [`NodeError::ValidationError`] for a name rig does not accept.
    pub(in crate::nodes) async fn new(
        runner: &WasmTools,
        tools: &[ToolSpec],
        max_calls: u32,
    ) -> Result<Self, NodeError> {
        for tool in tools {
            ToolName::new(&tool.name).map_err(|error| {
                NodeError::ValidationError(format!("tool `{}`: {error}", tool.name))
            })?;
        }
        runner.prepare(tools).await?;
        Ok(Self {
            runner: runner.clone(),
            tools: tools.into(),
            max_calls,
        })
    }

    /// Gives the agent of one attempt the node's tools and returns the
    /// attempt's own record of their calls. An agent without tools is
    /// returned as it is.
    pub(in crate::nodes) fn attach(&self, mut agent: AgentBuilder) -> (AgentBuilder, Attempt) {
        let log = Arc::new(Log::default());
        for index in 0..self.tools.len() {
            if let Some(tool) = self.dynamic_tool(index, &log) {
                agent = agent.dynamic_tool(tool);
            }
        }
        if !self.tools.is_empty() {
            agent = agent.add_hook(StopOnFatal(Arc::clone(&log)));
        }
        let attempt = Attempt {
            tools: Arc::clone(&self.tools),
            log,
        };
        (agent, attempt)
    }

    /// The tool at `index` as rig calls it; `None` if there is none or its
    /// name is not valid, which [`Toolbox::new`] rejects.
    fn dynamic_tool(&self, index: usize, log: &Arc<Log>) -> Option<DynamicTool> {
        let spec = self.tools.get(index)?;
        let name = ToolName::new(&spec.name).ok()?;
        let parameters = json!({
            "type": "object",
            "properties": {
                "input": { "type": "string", "description": "The tool's input text" }
            },
            "required": ["input"],
        });
        let (toolbox, log) = (self.clone(), Arc::clone(log));
        Some(DynamicTool::new(
            name,
            &spec.description,
            parameters,
            move |arguments| {
                let (toolbox, log) = (toolbox.clone(), Arc::clone(&log));
                Box::pin(async move { toolbox.call(index, &arguments, &log).await })
            },
        ))
    }

    /// Runs one call the model asked for and records it in `log`.
    ///
    /// An error the model can go on from is its tool result. Any other is
    /// kept in `log`, and [`StopOnFatal`] ends the run.
    async fn call(
        &self,
        index: usize,
        arguments: &Value,
        log: &Log,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let stopped = || ToolExecutionError::cancelled("the node has failed");
        let tool = self.tools.get(index).ok_or_else(stopped)?;
        if !log.start(self.max_calls) {
            return Err(stopped());
        }
        let Some(input) = arguments.get("input").and_then(Value::as_str) else {
            let result = ToolResult::Err(BAD_ARGUMENTS.into());
            log.record(ToolCall::new(&tool.name, arguments.to_string(), result));
            return Err(ToolExecutionError::invalid_args(BAD_ARGUMENTS));
        };
        match self.runner.call(tool, input).await {
            Ok(result) => {
                let answer = match &result {
                    ToolResult::Ok(text) => Ok(ToolOutput::text(text)),
                    ToolResult::Err(text) => Err(ToolExecutionError::other(text)),
                };
                log.record(ToolCall::new(&tool.name, input, result));
                answer
            }
            Err(error) => {
                log.fail(error);
                Err(stopped())
            }
        }
    }
}

/// The tool calls of one attempt. A retry starts the conversation again, with
/// a log of its own.
#[derive(Default)]
struct Log {
    /// Locked only in synchronous code, never across an `.await`.
    entries: Mutex<Entries>,
}

#[derive(Default)]
struct Entries {
    /// Calls the model asked for, those with bad arguments included.
    started: u32,
    /// The calls that got an answer, in order.
    calls: Vec<ToolCall>,
    /// The error that fails the node.
    fatal: Option<NodeError>,
}

impl Log {
    /// Counts a call and returns whether it may run: not after a fatal
    /// error, and not beyond `max_calls`, which is one.
    fn start(&self, max_calls: u32) -> bool {
        let Some(mut entries) = self.entries() else {
            return false;
        };
        if entries.fatal.is_some() {
            return false;
        }
        if entries.started >= max_calls {
            entries.fatal = Some(NodeError::BudgetExhausted(format!(
                "the model asked for more than {max_calls} tool calls"
            )));
            return false;
        }
        entries.started += 1;
        true
    }

    fn record(&self, call: ToolCall) {
        if let Some(mut entries) = self.entries() {
            entries.calls.push(call);
        }
    }

    fn fail(&self, error: NodeError) {
        if let Some(mut entries) = self.entries() {
            entries.fatal.get_or_insert(error);
        }
    }

    /// The entries, or `None` if the lock is poisoned, which
    /// [`Attempt::finish`] reports.
    fn entries(&self) -> Option<MutexGuard<'_, Entries>> {
        self.entries.lock().ok()
    }
}

/// Ends the run once a tool call has failed the node, before the model is
/// asked anything more.
struct StopOnFatal(Arc<Log>);

impl AgentHook for StopOnFatal {
    async fn on_outcome(&self, _ctx: &HookContext, _event: OutcomeEvent<'_>) -> OutcomeAction {
        let failed = self
            .0
            .entries()
            .is_none_or(|entries| entries.fatal.is_some());
        if failed {
            OutcomeAction::stop("a tool call failed the node")
        } else {
            OutcomeAction::proceed()
        }
    }
}

/// One attempt to run a node, and the tool calls it made.
pub(in crate::nodes) struct Attempt {
    tools: Arc<[ToolSpec]>,
    log: Arc<Log>,
}

impl Attempt {
    /// Returns the tool failure that ended the attempt's run, if one did.
    ///
    /// It is part of the answer and not an error of the run, so it is neither
    /// retried nor passed to another provider.
    pub(in crate::nodes) fn failure(&self) -> Option<NodeError> {
        match self.log.entries() {
            Some(mut entries) => entries.fatal.take(),
            None => Some(poisoned()),
        }
    }

    /// Turns the response of a run without a tool failure into its answer.
    pub(in crate::nodes) async fn finish(self, response: PromptResponse) -> Answer {
        let calls = match self.log.entries() {
            Some(mut entries) => std::mem::take(&mut entries.calls),
            None => return Err(poisoned()),
        };
        if !calls.is_empty() {
            check_unchanged(self.tools).await?;
        }
        Ok((response, calls))
    }
}

fn poisoned() -> NodeError {
    NodeError::ValidationError("the tool call log's lock was poisoned".into())
}

/// Checks that the granted folders still have the contents whose hashes are
/// in the node's key, so an answer made from others is not stored under it.
async fn check_unchanged(tools: Arc<[ToolSpec]>) -> Result<(), NodeError> {
    let changed = tokio::task::spawn_blocking(move || {
        // Tools may share a folder, which is then read once.
        let mut seen = HashSet::new();
        let folders = tools
            .iter()
            .filter_map(|tool| tool.loaded().ok())
            .flat_map(|loaded| &loaded.folders)
            .filter(|folder| seen.insert(&folder.host));
        // A folder that can no longer be read has changed too.
        let mut changed =
            folders.filter(|folder| !hash_folder(&folder.host).is_ok_and(|now| now == folder.hash));
        changed.next().map(|folder| folder.path.clone())
    })
    .await
    .map_err(|error| {
        NodeError::ValidationError(format!("could not check the granted folders: {error}"))
    })?;
    match changed {
        Some(path) => Err(NodeError::ValidationError(format!(
            "folder `{path}` changed since the pipeline was loaded; load it again"
        ))),
        None => Ok(()),
    }
}
