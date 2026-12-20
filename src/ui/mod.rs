//! Interactive terminal UI: runs, replays, compares and edits a pipeline.

mod error;
mod events;
mod runner;
mod state;
mod widgets;

use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{enable_raw_mode, EnterAlternateScreen};
use ratatui::backend::Backend;
use ratatui::{DefaultTerminal, Terminal};
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use dag_agent::config::{ConfigError, Dag};
use dag_agent::engine::{self, NodeExecutor};
use dag_agent::nodes::{ProviderSet, RetryEvent, RetryObserver, RigNodeExecutor};
use dag_agent::replay::ResponseCache;
use dag_agent::state::RunContext;
use runner::Progress;

pub use error::UiError;
pub use events::{action_for, Action};
pub use state::{Mode, NodeRun, NodeStatus, Notice, RunResult};

/// How long to wait for a key before redrawing anyway.
const TICK: Duration = Duration::from_millis(200);

/// Editor used if `$EDITOR` is not set.
const DEFAULT_EDITOR: &str = "vi";

/// Settings for [`run`].
#[derive(Debug, Clone)]
pub struct UiOptions {
    /// Path of the pipeline TOML file.
    pub config: PathBuf,
    /// Path of the cache file that live runs add to and replays read.
    pub cache: PathBuf,
    /// State passed to every node, such as the source document.
    pub context: RunContext,
}

/// Runs the terminal UI until the user quits.
///
/// This blocks the calling thread while runs execute in tokio tasks, so it must
/// be called from within a multi-threaded tokio runtime.
///
/// # Errors
///
/// Returns [`UiError::Config`] if the pipeline cannot be loaded, or
/// [`UiError::Terminal`] if the terminal cannot be used.
pub fn run(options: UiOptions) -> Result<(), UiError> {
    let dag = Dag::from_toml(&options.config)?;
    let (sender, receiver) = mpsc::unbounded_channel();
    let live = RigNodeExecutor::with_providers(ProviderSet::from_env(&dag)?)
        .with_retry_observer(Arc::new(ChannelRetries(sender)));
    let mut app = App::new(
        dag,
        options.config,
        ResponseCache::new(options.cache),
        Arc::new(live),
        options.context,
    )
    .with_retry_events(receiver);
    // Enters raw mode and the alternate screen, and restores both on a panic.
    let result = ratatui::try_init()
        .map_err(UiError::from)
        .and_then(|mut terminal| event_loop(&mut terminal, &mut app));
    let restored = ratatui::try_restore();
    result?;
    Ok(restored?)
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> Result<(), UiError> {
    let mut event = None;
    loop {
        step(terminal, app, event.as_ref())?;
        if app.should_quit {
            return Ok(());
        }
        if app.mode == Mode::Editing {
            let edited = edit_file(terminal, &app.config)?;
            app.finish_editing(edited);
            event = None;
            continue;
        }
        event = if event::poll(TICK)? {
            Some(event::read()?)
        } else {
            None
        };
    }
}

/// Runs one iteration of the event loop: applies the progress of the current
/// run, handles `event`, and draws a frame.
///
/// # Errors
///
/// Returns [`UiError::Terminal`] if the frame cannot be drawn.
pub fn step<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    event: Option<&Event>,
) -> Result<(), UiError>
where
    B::Error: Send + Sync + 'static,
{
    app.poll_progress();
    if let Some(action) = event.and_then(action_for) {
        app.handle(action);
    }
    terminal
        .draw(|frame| widgets::draw(frame, app))
        .map_err(io::Error::other)?;
    Ok(())
}

/// The part of a [`RetryEvent`] the UI shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryNotice {
    /// ID of the node being retried.
    pub node_id: String,
    /// Number of the attempt about to start: 2 for the first retry.
    pub attempt: u32,
}

/// Forwards each retry to the UI.
struct ChannelRetries(UnboundedSender<RetryNotice>);

impl RetryObserver for ChannelRetries {
    fn on_retry(&self, event: &RetryEvent) {
        // Sending only fails once the UI has closed.
        let _ = self.0.send(RetryNotice {
            node_id: event.node_id.clone(),
            attempt: event.attempt,
        });
    }
}

/// Hands the terminal to `$EDITOR` until it closes.
///
/// The outer error means the terminal is unusable; the inner result describes
/// whether the editor ran.
fn edit_file(terminal: &mut DefaultTerminal, path: &Path) -> Result<Result<(), String>, UiError> {
    let editor = env::var("EDITOR")
        .ok()
        .filter(|editor| !editor.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_EDITOR.to_owned());

    ratatui::try_restore()?;
    // `$EDITOR` may contain arguments, as in `code --wait`, so a shell parses it.
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(path)
        .status();
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen)?;
    terminal.clear()?;

    Ok(match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("editor `{editor}` failed: {status}")),
        Err(error) => Err(format!("could not start editor `{editor}`: {error}")),
    })
}

/// State of the terminal UI.
pub struct App {
    dag: Dag,
    mode: Mode,
    /// Index into `dag.nodes` and `nodes`.
    selected_node: usize,
    /// Successful runs, oldest first.
    runs: Vec<RunResult>,
    cache: ResponseCache,

    config: PathBuf,
    /// Makes the live calls.
    live: Arc<dyn NodeExecutor>,
    /// Passed to every node of every run.
    context: Arc<RunContext>,
    /// The current or latest run, parallel to `dag.nodes`.
    nodes: Vec<NodeRun>,
    /// Whether that run is a replay.
    replay: bool,
    /// Reports from the run in progress.
    progress: Option<UnboundedReceiver<Progress>>,
    /// Retries reported by the live executor.
    retry_events: Option<UnboundedReceiver<RetryNotice>>,
    notice: Option<Notice>,
    /// Feedback shown in the status bar.
    message: String,
    /// First visible line of the output panel.
    scroll: usize,
    /// Height of the output panel when last drawn.
    page: usize,
    should_quit: bool,
}

impl App {
    /// Creates the UI state for `dag`, which was loaded from `config`.
    ///
    /// Live runs call `live` and record its responses in `cache`. All runs pass
    /// `context` to their nodes.
    pub fn new(
        dag: Dag,
        config: PathBuf,
        cache: ResponseCache,
        live: Arc<dyn NodeExecutor>,
        context: RunContext,
    ) -> Self {
        let nodes = pending_nodes(&dag);
        Self {
            dag,
            mode: Mode::Idle,
            selected_node: 0,
            runs: Vec::new(),
            cache,
            config,
            live,
            context: Arc::new(context),
            nodes,
            replay: false,
            progress: None,
            retry_events: None,
            notice: None,
            message: String::new(),
            scroll: 0,
            page: 0,
            should_quit: false,
        }
    }

    /// Shows the retries reported on `events` on their nodes: the receiving
    /// end of a channel fed by the live executor's
    /// [`RetryObserver`].
    pub fn with_retry_events(mut self, events: UnboundedReceiver<RetryNotice>) -> Self {
        self.retry_events = Some(events);
        self
    }

    /// Returns what the UI is currently doing.
    #[cfg(test)]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Returns the successful runs so far, oldest first.
    #[cfg(test)]
    pub fn runs(&self) -> &[RunResult] {
        &self.runs
    }

    /// Returns whether the user has asked to quit.
    #[cfg(test)]
    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    /// Carries out `action`. Starting a run requires a tokio runtime.
    pub fn handle(&mut self, action: Action) {
        match action {
            Action::Quit => self.should_quit = true,
            Action::SelectNext => self.select(self.selected_node + 1),
            Action::SelectPrevious => self.select(self.selected_node.saturating_sub(1)),
            // Drawing limits `scroll` to the length of the text.
            Action::LineDown => self.scroll += 1,
            Action::LineUp => self.scroll = self.scroll.saturating_sub(1),
            Action::PageDown => self.scroll += self.page.max(1),
            Action::PageUp => self.scroll = self.scroll.saturating_sub(self.page.max(1)),
            _ if self.mode == Mode::Running => {
                self.message = "Not available until the run finishes.".into();
            }
            Action::Run => self.start_run(false),
            Action::Replay => self.start_run(true),
            Action::ShowPlan => self.show_plan(),
            Action::Diff => self.show_diff(),
            Action::Edit => self.enter(Mode::Editing),
            Action::Back => self.enter(self.resting_mode()),
        }
    }

    /// Switches to `mode`, closing whatever the output panel was showing.
    fn enter(&mut self, mode: Mode) {
        self.mode = mode;
        self.notice = None;
        self.message.clear();
        self.scroll = 0;
    }

    /// Returns the mode to be in when nothing is going on.
    fn resting_mode(&self) -> Mode {
        let started = |node: &NodeRun| node.status != NodeStatus::Pending;
        if self.nodes.iter().any(started) {
            Mode::Done
        } else {
            Mode::Idle
        }
    }

    fn select(&mut self, index: usize) {
        self.selected_node = index.min(self.dag.nodes.len().saturating_sub(1));
        self.notice = None;
        self.scroll = 0;
    }

    fn start_run(&mut self, replay: bool) {
        // Each run reads the cache file afresh (item 08, Decision 08.5); the
        // check and the executor share that run's one read. A replay refuses
        // newer cache lines through its lookups; a live run only appends, so
        // it checks the file before the first node starts.
        let cache = self.cache.new_run();
        let check = (!replay).then(|| cache.clone());
        let executor = if replay {
            runner::replay_executor(cache)
        } else {
            runner::live_executor(Arc::clone(&self.live), cache)
        };
        self.enter(Mode::Running);
        self.nodes = pending_nodes(&self.dag);
        self.replay = replay;
        self.progress = Some(runner::spawn(
            self.dag.nodes.clone(),
            executor,
            Arc::clone(&self.context),
            check,
        ));
    }

    fn show_plan(&mut self) {
        self.enter(self.resting_mode());
        let text = match engine::topological_sort(&self.dag.nodes) {
            Ok(layers) => layers
                .iter()
                .enumerate()
                .map(|(i, layer)| {
                    let ids: Vec<&str> = layer.iter().map(|node| node.id.as_str()).collect();
                    format!("Layer {}: {}\n", i + 1, ids.join(", "))
                })
                .collect(),
            Err(error) => runner::describe(&error),
        };
        self.notice = Some(Notice {
            title: "Execution plan".into(),
            text,
        });
    }

    fn show_diff(&mut self) {
        if self.runs.len() < 2 {
            self.message = "Comparing needs two successful runs.".into();
        } else {
            self.enter(Mode::Diff);
        }
    }

    /// Leaves [`Mode::Editing`] and reloads the pipeline.
    ///
    /// `edited` says why the editor failed, if it did. The previous pipeline is
    /// kept if the file is no longer valid.
    fn finish_editing(&mut self, edited: Result<(), String>) {
        match edited {
            Ok(()) => self.reload(Dag::from_toml(&self.config)),
            Err(message) => {
                self.enter(self.resting_mode());
                self.message = message;
            }
        }
    }

    fn reload(&mut self, loaded: Result<Dag, ConfigError>) {
        match loaded {
            Ok(dag) if dag == self.dag => {
                self.enter(self.resting_mode());
                self.message = "Pipeline unchanged.".into();
            }
            Ok(dag) => {
                let provider_changed = dag.provider != self.dag.provider
                    || dag.providers != self.dag.providers
                    || dag.default_provider != self.dag.default_provider;
                self.nodes = pending_nodes(&dag);
                self.dag = dag;
                self.enter(Mode::Idle);
                self.select(self.selected_node);
                self.message = if provider_changed {
                    "Pipeline reloaded. Provider settings apply after restarting the TUI.".into()
                } else {
                    "Pipeline reloaded.".into()
                };
            }
            Err(error) => {
                self.enter(self.resting_mode());
                self.message = "Invalid pipeline file; still using the previous version.".into();
                self.notice = Some(Notice {
                    title: "Invalid pipeline file".into(),
                    text: runner::describe(&error),
                });
            }
        }
    }

    /// Applies everything the run in progress has reported since the last call.
    fn poll_progress(&mut self) {
        self.poll_retries();
        while let Some(receiver) = &mut self.progress {
            match receiver.try_recv() {
                Ok(progress) => self.apply(progress),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.finish_run(Err("the run stopped unexpectedly".into()));
                }
            }
        }
    }

    fn apply(&mut self, progress: Progress) {
        match progress {
            Progress::Started { node_id, prompt } => {
                if let Some(node) = self.node_mut(&node_id) {
                    node.status = NodeStatus::Running;
                    node.input = Some(prompt);
                    node.started = Some(Instant::now());
                }
            }
            Progress::Finished {
                node_id,
                result,
                duration,
            } => {
                if let Some(node) = self.node_mut(&node_id) {
                    node.duration = Some(duration);
                    (node.status, node.output, node.served_by) = match result {
                        Ok(response) => {
                            // Only a fallback is worth pointing out.
                            let fallback = response
                                .served_by
                                .filter(|served_by| served_by.fallback)
                                .map(|served_by| served_by.provider);
                            (NodeStatus::Done, Some(response.output), fallback)
                        }
                        Err(error) => (NodeStatus::Failed, Some(error.to_string()), None),
                    };
                }
            }
            Progress::RunFinished(result) => self.finish_run(result),
        }
    }

    /// Counts the retries reported since the last call, whatever the status
    /// of their node: the last retry of a node can arrive after its result.
    fn poll_retries(&mut self) {
        let Some(receiver) = &mut self.retry_events else {
            return;
        };
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            events.push(event);
        }
        for event in events {
            if let Some(node) = self.node_mut(&event.node_id) {
                node.retries = node.retries.max(event.attempt.saturating_sub(1));
            }
        }
    }

    fn node_mut(&mut self, node_id: &str) -> Option<&mut NodeRun> {
        self.nodes.iter_mut().find(|node| node.node_id == node_id)
    }

    fn finish_run(&mut self, result: Result<(), String>) {
        self.progress = None;
        self.mode = Mode::Done;
        // The engine drops a node that exceeds its time limit, so the node
        // itself cannot report that it stopped.
        for (node, spec) in self.nodes.iter_mut().zip(&self.dag.nodes) {
            if node.status == NodeStatus::Running {
                node.status = NodeStatus::Failed;
                node.duration = node.elapsed();
                node.output = Some(format!(
                    "stopped before finishing (time limit: {} ms)",
                    spec.budget.timeout_ms
                ));
            }
        }
        match result {
            Ok(()) => {
                self.message = "Run finished.".into();
                self.runs.push(RunResult {
                    nodes: self.nodes.clone(),
                    replay: self.replay,
                });
            }
            Err(message) => self.message = format!("Run failed: {message}"),
        }
    }
}

fn pending_nodes(dag: &Dag) -> Vec<NodeRun> {
    let nodes = dag.nodes.iter();
    nodes.map(|node| NodeRun::pending(&node.id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dag_agent::engine::NodeError;
    use dag_agent::nodes::MockNodeExecutor;

    const PIPELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/pipeline.toml");

    /// Returns an app for `pipeline.toml`, caching in a new temp dir.
    fn app() -> Result<(tempfile::TempDir, App), UiError> {
        let dir = tempfile::tempdir()?;
        let cache = ResponseCache::new(dir.path().join("run.jsonl"));
        let mock = MockNodeExecutor::new([
            ("researcher", "notes"),
            ("writer", "draft"),
            ("critic", "critique"),
        ]);
        let dag = Dag::from_toml(PIPELINE)?;
        let app = App::new(
            dag,
            PIPELINE.into(),
            cache,
            Arc::new(mock),
            RunContext::default(),
        );
        Ok((dir, app))
    }

    /// Waits for the run in progress to end, applying its reports.
    async fn finish(app: &mut App) {
        while app.mode == Mode::Running {
            tokio::time::sleep(Duration::from_millis(1)).await;
            app.poll_progress();
        }
    }

    fn statuses(app: &App) -> Vec<NodeStatus> {
        app.nodes.iter().map(|node| node.status).collect()
    }

    #[tokio::test]
    async fn run_goes_from_idle_to_running_to_done() -> Result<(), UiError> {
        let (_dir, mut app) = app()?;
        assert_eq!(app.mode, Mode::Idle);

        app.handle(Action::Run);
        assert_eq!(app.mode, Mode::Running);
        assert_eq!(statuses(&app), [NodeStatus::Pending; 3]);

        finish(&mut app).await;
        assert_eq!(app.mode, Mode::Done);
        assert_eq!(statuses(&app), [NodeStatus::Done; 3]);
        assert_eq!(
            app.nodes[1].input.as_deref(),
            Some("## researcher\n\nnotes")
        );
        assert_eq!(app.nodes[1].output.as_deref(), Some("draft"));
        assert_eq!(app.runs.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn replay_never_calls_the_live_executor() -> Result<(), UiError> {
        let (_dir, mut app) = app()?;
        // Nothing has been recorded yet.
        app.handle(Action::Replay);
        finish(&mut app).await;
        assert_eq!(app.nodes[0].status, NodeStatus::Failed);
        assert!(app.runs.is_empty());

        app.handle(Action::Run);
        finish(&mut app).await;
        // Without responses, this executor would fail if it were called.
        app.live = Arc::new(MockNodeExecutor::default());
        app.handle(Action::Replay);
        finish(&mut app).await;
        assert_eq!(statuses(&app), [NodeStatus::Done; 3]);
        assert!(app.runs[1].replay);
        Ok(())
    }

    #[tokio::test]
    async fn live_runs_ignore_recorded_responses() -> Result<(), UiError> {
        let (_dir, mut app) = app()?;
        app.handle(Action::Run);
        finish(&mut app).await;
        app.live = Arc::new(MockNodeExecutor::new([
            ("researcher", "notes"),
            ("writer", "draft 2"),
            ("critic", "critique"),
        ]));
        app.handle(Action::Run);
        finish(&mut app).await;
        assert_eq!(app.runs[0].output("writer"), Some("draft"));
        assert_eq!(app.runs[1].output("writer"), Some("draft 2"));

        // A replay returns the latest responses.
        app.handle(Action::Replay);
        finish(&mut app).await;
        assert_eq!(app.runs[2].output("writer"), Some("draft 2"));
        Ok(())
    }

    #[tokio::test]
    async fn diff_needs_two_successful_runs() -> Result<(), UiError> {
        let (_dir, mut app) = app()?;
        app.handle(Action::Run);
        finish(&mut app).await;
        app.handle(Action::Diff);
        assert_eq!(app.mode, Mode::Done);

        app.handle(Action::Replay);
        finish(&mut app).await;
        app.handle(Action::Diff);
        assert_eq!(app.mode, Mode::Diff);
        app.handle(Action::Back);
        assert_eq!(app.mode, Mode::Done);
        Ok(())
    }

    #[tokio::test]
    async fn run_in_progress_blocks_other_actions() -> Result<(), UiError> {
        let (_dir, mut app) = app()?;
        app.handle(Action::Run);
        for action in [Action::Run, Action::Replay, Action::ShowPlan, Action::Edit] {
            app.handle(action);
            assert_eq!(app.mode, Mode::Running);
            assert!(app.notice.is_none() && !app.replay);
        }
        app.handle(Action::Quit);
        assert!(app.should_quit);
        Ok(())
    }

    #[test]
    fn failed_run_ends_in_done_without_history() -> Result<(), UiError> {
        let (_dir, mut app) = app()?;
        app.mode = Mode::Running;
        for node_id in ["researcher", "writer"] {
            app.apply(Progress::Started {
                node_id: node_id.into(),
                prompt: "prompt".into(),
            });
        }
        app.apply(Progress::Finished {
            node_id: "researcher".into(),
            result: Err(NodeError::ProviderError("boom".into())),
            duration: Duration::ZERO,
        });
        // `writer` never reports back, as if it had timed out.
        app.apply(Progress::RunFinished(Err("node failed".into())));

        assert_eq!(app.mode, Mode::Done);
        assert_eq!(
            statuses(&app),
            [NodeStatus::Failed, NodeStatus::Failed, NodeStatus::Pending]
        );
        assert_eq!(app.nodes[0].output.as_deref(), Some("provider error: boom"));
        assert!(app.runs.is_empty());
        Ok(())
    }

    fn retry(node_id: &str, attempt: u32) -> RetryNotice {
        RetryNotice {
            node_id: node_id.into(),
            attempt,
        }
    }

    /// Draws `app` on a test terminal and returns the screen.
    fn screen(app: &mut App) -> Result<String, UiError> {
        let Ok(mut terminal) = Terminal::new(ratatui::backend::TestBackend::new(140, 30));
        step(&mut terminal, app, None)?;
        Ok(terminal.backend().to_string())
    }

    #[test]
    fn retry_count_is_shown() -> Result<(), UiError> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let (_dir, app) = app()?;
        let mut app = app.with_retry_events(receiver);
        app.mode = Mode::Running;
        app.apply(Progress::Started {
            node_id: "researcher".into(),
            prompt: "prompt".into(),
        });
        let before = screen(&mut app)?;
        assert!(
            !before.contains('↻') && !before.contains("Retries:"),
            "{before}"
        );

        for attempt in [2, 3] {
            let _ = sender.send(retry("researcher", attempt));
        }
        let shown = screen(&mut app)?;
        assert_eq!(app.nodes[0].retries, 2);
        assert!(shown.contains("↻2"), "{shown}");
        assert!(shown.contains("Retries: 2"), "{shown}");
        Ok(())
    }

    #[test]
    fn served_by_is_shown() -> Result<(), UiError> {
        use dag_agent::engine::{NodeResponse, ServedBy};
        let (_dir, mut app) = app()?;
        app.mode = Mode::Running;
        for (node_id, fallback) in [("researcher", true), ("writer", false)] {
            app.apply(Progress::Started {
                node_id: node_id.into(),
                prompt: "prompt".into(),
            });
            app.apply(Progress::Finished {
                node_id: node_id.into(),
                result: Ok(NodeResponse::served(
                    "answer",
                    ServedBy::new(
                        if fallback { "backup" } else { "default" },
                        "openai:auto",
                        fallback,
                    ),
                )),
                duration: Duration::ZERO,
            });
        }
        assert_eq!(app.nodes[0].served_by.as_deref(), Some("backup"));
        assert_eq!(app.nodes[1].served_by, None);
        let shown = screen(&mut app)?;
        assert!(shown.contains("Served by: backup (fallback)"), "{shown}");
        Ok(())
    }

    #[tokio::test]
    async fn retry_count_survives_late_events() -> Result<(), UiError> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let (_dir, app) = app()?;
        let mut app = app.with_retry_events(receiver);
        app.mode = Mode::Running;
        app.apply(Progress::Started {
            node_id: "researcher".into(),
            prompt: "prompt".into(),
        });
        app.apply(Progress::Finished {
            node_id: "researcher".into(),
            result: Err(NodeError::ProviderError("boom".into())),
            duration: Duration::ZERO,
        });
        // The events arrive after the node has failed, and out of order.
        for attempt in [3, 2] {
            let _ = sender.send(retry("researcher", attempt));
        }
        app.poll_progress();
        assert_eq!(app.nodes[0].status, NodeStatus::Failed);
        assert_eq!(app.nodes[0].retries, 2);
        assert!(screen(&mut app)?.contains("↻2"));

        // A new run starts from zero.
        app.mode = Mode::Done;
        app.progress = None;
        app.handle(Action::Run);
        assert!(app.nodes.iter().all(|node| node.retries == 0));
        finish(&mut app).await;
        Ok(())
    }

    #[test]
    fn provider_change_needs_a_restart() -> Result<(), UiError> {
        let (dir, mut app) = app()?;
        app.config = dir.path().join("pipeline.toml");
        let pipeline = std::fs::read_to_string(PIPELINE)?;
        std::fs::write(
            &app.config,
            format!("{pipeline}\n[provider]\nmax_attempts = 5\n"),
        )?;
        app.finish_editing(Ok(()));
        assert_eq!(
            app.message,
            "Pipeline reloaded. Provider settings apply after restarting the TUI."
        );
        std::fs::write(&app.config, format!("{pipeline}\n[provider]\nmax_attempts = 5\n[[nodes]]\nid = \"x\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n"))?;
        app.finish_editing(Ok(()));
        assert_eq!(app.message, "Pipeline reloaded.");
        Ok(())
    }

    #[test]
    fn plan_is_shown_in_idle_mode() -> Result<(), UiError> {
        let (_dir, mut app) = app()?;
        app.handle(Action::ShowPlan);
        assert_eq!(app.mode, Mode::Idle);
        assert_eq!(
            app.notice.as_ref().map(|notice| notice.text.as_str()),
            Some("Layer 1: researcher\nLayer 2: writer\nLayer 3: critic\n")
        );
        Ok(())
    }

    #[test]
    fn editing_reloads_valid_files_only() -> Result<(), UiError> {
        let (dir, mut app) = app()?;
        app.config = dir.path().join("pipeline.toml");
        app.select(2);

        app.handle(Action::Edit);
        assert_eq!(app.mode, Mode::Editing);
        std::fs::write(&app.config, "nodes = [")?;
        app.finish_editing(Ok(()));
        assert_eq!(app.mode, Mode::Idle);
        assert!(app.notice.is_some());
        assert_eq!(app.dag.nodes.len(), 3);

        app.handle(Action::Edit);
        let node = "[[nodes]]\nid = \"only\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n";
        std::fs::write(&app.config, node)?;
        app.finish_editing(Ok(()));
        assert_eq!(app.nodes.len(), 1);
        assert_eq!(app.selected_node, 0);
        Ok(())
    }
}

#[cfg(test)]
mod app_tests;
#[cfg(test)]
mod hashing_tests;
