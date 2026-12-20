//! Tests that drive the terminal UI on ratatui's headless backend, moved
//! from `tests/ui.rs` (spec 06, AC7a).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use dag_agent::config::{Dag, NodeSpec};
use dag_agent::engine::{NodeError, NodeExecutor, NodeResponse};
use dag_agent::replay::ResponseCache;
use dag_agent::state::RunContext;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use ratatui::Terminal;
use tokio::sync::Semaphore;

use super::{step, App, Mode};

/// Returns `<id> output <call number>`, once the test adds a permit.
struct GatedExecutor {
    gate: Arc<Semaphore>,
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl NodeExecutor for GatedExecutor {
    async fn execute(
        &self,
        spec: &NodeSpec,
        _inputs: &HashMap<String, String>,
        _ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        self.gate.acquire().await.unwrap().forget();
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(format!("{} output {call}", spec.id).into())
    }
}

struct Ui {
    app: App,
    terminal: Terminal<TestBackend>,
    gate: Arc<Semaphore>,
    cache: PathBuf,
    _dir: tempfile::TempDir,
}

impl Ui {
    fn new() -> Self {
        let config = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/pipeline.toml"));
        let dir = tempfile::tempdir().unwrap();
        let gate = Arc::new(Semaphore::new(0));
        let cache = dir.path().join("run.jsonl");
        let executor = GatedExecutor {
            gate: Arc::clone(&gate),
            calls: Default::default(),
        };
        Self {
            app: App::new(
                Dag::from_toml(&config).unwrap(),
                config,
                ResponseCache::new(cache.clone()),
                Arc::new(executor),
                RunContext::default(),
            ),
            terminal: Terminal::new(TestBackend::new(120, 30)).unwrap(),
            gate,
            cache,
            _dir: dir,
        }
    }

    fn press(&mut self, key: char) {
        let key = KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE);
        step(&mut self.terminal, &mut self.app, Some(&Event::Key(key))).unwrap();
    }

    fn screen(&self) -> String {
        self.terminal.backend().to_string()
    }

    /// Redraws until the screen contains `text`.
    async fn wait_for(&mut self, text: &str) {
        let shown = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                step(&mut self.terminal, &mut self.app, None).unwrap();
                if self.screen().contains(text) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(shown.is_ok(), "`{text}` not shown:\n{}", self.screen());
    }

    /// Returns the color of the first character of `text` on the screen.
    fn color_of(&self, text: &str) -> Color {
        let buffer = self.terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let cells: Vec<&str> = buffer.content.iter().map(|cell| cell.symbol()).collect();
        let row = |start: usize| cells[start..start + width].concat();
        (0..cells.len())
            .step_by(width)
            .find_map(|start| {
                let row = row(start);
                let column = row[..row.find(text)?].chars().count();
                Some(buffer.content[start + column].fg)
            })
            .unwrap_or_else(|| panic!("`{text}` not shown:\n{}", self.screen()))
    }
}

#[tokio::test]
async fn pressing_r_runs_the_pipeline_live() {
    let mut ui = Ui::new();
    step(&mut ui.terminal, &mut ui.app, None).unwrap();
    assert_eq!(ui.app.mode(), Mode::Idle);
    assert!(ui.screen().contains("IDLE"));
    assert_eq!(ui.color_of("researcher  pending"), Color::Gray);

    ui.press('r');
    assert_eq!(ui.app.mode(), Mode::Running);
    ui.wait_for("researcher  running").await;
    assert_eq!(ui.color_of("researcher  running"), Color::Yellow);

    // Let only the first node finish: its result shows while the run goes on.
    ui.gate.add_permits(1);
    ui.wait_for("writer  running").await;
    assert_eq!(ui.app.mode(), Mode::Running);
    assert_eq!(ui.color_of("researcher  done"), Color::Green);
    assert!(ui.screen().contains("researcher output 0"));

    ui.gate.add_permits(2);
    ui.wait_for("critic  done").await;
    ui.wait_for("DONE (live)").await;
    assert_eq!(ui.app.mode(), Mode::Done);
    assert_eq!(ui.app.runs().len(), 1);
}

#[tokio::test]
async fn pressing_d_compares_two_runs() {
    let mut ui = Ui::new();
    ui.gate.add_permits(6);
    for _ in 0..2 {
        ui.press('r');
        ui.wait_for("DONE (live)").await;
    }
    ui.press('d');
    assert_eq!(ui.app.mode(), Mode::Diff);
    let screen = ui.screen();
    for text in [
        "run 1 (live)",
        "run 2 (live)",
        "researcher output 0",
        "researcher output 3",
    ] {
        assert!(screen.contains(text), "`{text}` not shown:\n{screen}");
    }
}

#[tokio::test]
async fn small_terminals_do_not_panic() {
    let mut ui = Ui::new();
    ui.gate.add_permits(6);
    for _ in 0..2 {
        ui.press('r');
        ui.wait_for("DONE (live)").await;
    }
    for (width, height) in [(1, 1), (5, 3), (20, 5)] {
        ui.terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        for key in ['v', 'j', 'd', 'j'] {
            ui.press(key);
        }
    }
    ui.press('q');
    assert!(ui.app.should_quit());
}

// Item 08, AC8 — a replay after a live run returns its responses

#[tokio::test]
async fn replay_after_live_run_returns_its_responses() {
    let mut ui = Ui::new();
    ui.gate.add_permits(3);
    ui.press('r');
    ui.wait_for("DONE (live)").await;
    ui.press('R');
    ui.wait_for("DONE (replay)").await;
    let screen = ui.screen();
    for id in ["researcher", "writer", "critic"] {
        assert!(screen.contains(&format!("{id}  done")), "{id}:\n{screen}");
    }
    // Every node's output on the replay is the live run's.
    let runs = ui.app.runs();
    assert_eq!(runs.len(), 2);
    assert!(runs[1].replay);
    for (id, call) in [("researcher", 0), ("writer", 1), ("critic", 2)] {
        let live = format!("{id} output {call}");
        assert_eq!(runs[0].output(id), Some(live.as_str()));
        assert_eq!(runs[1].output(id), Some(live.as_str()), "{id}");
    }
}

// Item 08, AC3 — deleting the file between TUI runs is a miss, not an error

#[tokio::test]
async fn deleted_between_tui_runs_is_a_miss() {
    let mut ui = Ui::new();
    ui.gate.add_permits(3);
    ui.press('r');
    ui.wait_for("DONE (live)").await;
    std::fs::remove_file(&ui.cache).unwrap();
    ui.press('R');
    ui.wait_for("no cached response").await;
    let screen = ui.screen();
    assert!(!screen.contains("changed during this run"), "{screen}");
}
