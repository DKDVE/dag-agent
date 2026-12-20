//! Tests of item 01 that drive the terminal UI, moved from the `mod tui` of
//! `tests/per_node_hashing.rs` (spec 06, AC7a). The file-level helpers they
//! use are copies of the ones there (Decision 06.10).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use dag_agent::config::{Dag, NodeSpec};
use dag_agent::engine::{self, NodeError, NodeExecutor, NodeResponse};
use dag_agent::nodes::MockNodeExecutor;
use dag_agent::replay::{CachedExecutor, ResponseCache};
use dag_agent::state::RunContext;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::Value;

use super::{step, App, Mode};

const PIPELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/pipeline.toml");
const BASELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ci/baseline.jsonl");

/// A line written by a future dag-agent.
const NEWER_LINE: &str =
    r#"{"version":2,"key":"future","node_id":"researcher","response":"r","ts":"t"}"#;

/// Responses for `pipeline.toml`.
const RESPONSES: [(&str, &str); 3] = [
    ("researcher", "notes"),
    ("writer", "draft"),
    ("critic", "critique"),
];

/// Runs the pipeline in `toml` through [`CachedExecutor`] over a mock that
/// returns `responses`, recording into the new cache file `dir/<name>.jsonl`.
async fn record(
    dir: &Path,
    name: &str,
    toml: &str,
    responses: &[(&str, &str)],
    document: Option<&str>,
) -> PathBuf {
    let config = dir.join(format!("{name}.toml"));
    std::fs::write(&config, toml).unwrap();
    let dag = Dag::from_toml(&config).unwrap();
    let layers = engine::topological_sort(&dag.nodes).unwrap();
    let cache = dir.join(format!("{name}.jsonl"));
    assert!(!cache.exists(), "{}", cache.display());
    let executor = CachedExecutor::new(
        Box::new(MockNodeExecutor::new(responses.iter().copied())),
        ResponseCache::new(cache.clone()),
    );
    let ctx = RunContext {
        document: document.map(str::to_owned),
    };
    engine::execute(&layers, &executor, &ctx).await.unwrap();
    cache
}

fn pipeline_toml() -> String {
    std::fs::read_to_string(PIPELINE).unwrap()
}

/// Parses every line of a cache file.
fn lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Returns the line of `node_id`.
fn line_of<'a>(lines: &'a [Value], node_id: &str) -> &'a Value {
    lines
        .iter()
        .find(|line| line["node_id"] == node_id)
        .unwrap_or_else(|| panic!("no line for `{node_id}`"))
}

/// Asserts that `text` names the refused line the way AC9 requires.
fn assert_names_newer_line(text: &str, path: &Path, line: usize) {
    for fact in [
        path.display().to_string(),
        format!("line {line}"),
        "version 2".to_owned(),
        "up to 1".to_owned(),
        "upgrade dag-agent".to_owned(),
    ] {
        assert!(text.contains(&fact), "`{fact}` not in:\n{text}");
    }
}

/// Counts calls, then returns the mock's response.
struct CountingExecutor {
    inner: MockNodeExecutor,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl NodeExecutor for CountingExecutor {
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.execute(spec, inputs, ctx).await
    }
}

/// The terminal UI for `pipeline.toml` on a headless backend, wide enough
/// that no message is wrapped.
struct Ui {
    app: App,
    terminal: Terminal<TestBackend>,
    calls: Arc<AtomicUsize>,
}

impl Ui {
    fn new(cache: PathBuf) -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let executor = CountingExecutor {
            inner: MockNodeExecutor::new(RESPONSES),
            calls: Arc::clone(&calls),
        };
        Self {
            app: App::new(
                Dag::from_toml(PIPELINE).unwrap(),
                PIPELINE.into(),
                ResponseCache::new(cache),
                Arc::new(executor),
                RunContext::default(),
            ),
            terminal: Terminal::new(TestBackend::new(400, 30)).unwrap(),
            calls,
        }
    }

    fn press(&mut self, key: char) {
        let key = KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE);
        step(&mut self.terminal, &mut self.app, Some(&Event::Key(key))).unwrap();
    }

    fn screen(&self) -> String {
        self.terminal.backend().to_string()
    }

    /// Redraws until the run in progress has ended.
    async fn finish(&mut self) {
        let finished = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                step(&mut self.terminal, &mut self.app, None).unwrap();
                if self.app.mode() != Mode::Running {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(finished.is_ok(), "run did not finish:\n{}", self.screen());
        step(&mut self.terminal, &mut self.app, None).unwrap();
    }
}

#[tokio::test]
async fn cli_and_tui_write_same_components() {
    let dir = tempfile::tempdir().unwrap();
    let cli = record(dir.path(), "cli", &pipeline_toml(), &RESPONSES, None).await;

    let tui = dir.path().join("tui.jsonl");
    let mut ui = Ui::new(tui.clone());
    ui.press('r');
    ui.finish().await;
    assert!(ui.screen().contains("DONE (live)"), "{}", ui.screen());

    let (cli, tui) = (lines(&cli), lines(&tui));
    assert_eq!(tui.len(), 3);
    for id in ["researcher", "writer", "critic"] {
        let (cli, tui) = (line_of(&cli, id), line_of(&tui, id));
        for field in ["version", "key", "components", "upstream"] {
            assert_eq!(cli[field], tui[field], "`{field}` of `{id}`");
        }
    }
}

#[tokio::test]
async fn newer_version_is_refused_by_tui_replay() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("run.jsonl");
    let baseline = std::fs::read_to_string(BASELINE).unwrap();
    std::fs::write(&cache, format!("{NEWER_LINE}\n{baseline}")).unwrap();
    let mut ui = Ui::new(cache.clone());
    ui.press('R');
    ui.finish().await;
    let screen = ui.screen();
    assert!(screen.contains("Run failed"), "{screen}");
    assert_names_newer_line(&screen, &cache, 1);
    assert_eq!(ui.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn newer_version_blocks_tui_live_run() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("run.jsonl");
    let contents = format!("{NEWER_LINE}\n");
    std::fs::write(&cache, &contents).unwrap();
    let mut ui = Ui::new(cache.clone());
    ui.press('r');
    ui.finish().await;
    let screen = ui.screen();
    assert!(screen.contains("Run failed"), "{screen}");
    assert_names_newer_line(&screen, &cache, 1);
    assert_eq!(ui.calls.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read_to_string(&cache).unwrap(), contents);
}

// Item 08, AC8: each TUI run reads the file afresh, so a newer line
// appended between two runs is refused by the second.
#[tokio::test]
async fn newer_line_between_tui_runs_is_refused() {
    for second_is_live in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("run.jsonl");
        // The first run's pre-run check loads an existing file.
        std::fs::copy(BASELINE, &cache).unwrap();
        let mut ui = Ui::new(cache.clone());
        ui.press('r');
        ui.finish().await;
        assert!(ui.screen().contains("DONE (live)"), "{}", ui.screen());
        let calls = ui.calls.load(Ordering::SeqCst);

        let mut contents = std::fs::read_to_string(&cache).unwrap();
        contents.push_str(&format!("{NEWER_LINE}\n"));
        std::fs::write(&cache, &contents).unwrap();
        let newer_line = contents.lines().count();
        assert_eq!(newer_line, 7);

        ui.press(if second_is_live { 'r' } else { 'R' });
        ui.finish().await;
        let screen = ui.screen();
        assert!(screen.contains("Run failed"), "{screen}");
        assert_names_newer_line(&screen, &cache, newer_line);
        assert_eq!(ui.calls.load(Ordering::SeqCst), calls);
        assert_eq!(std::fs::read_to_string(&cache).unwrap(), contents);
    }
}
