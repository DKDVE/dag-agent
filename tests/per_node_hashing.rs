//! Tests of item 01: the key components recorded in each cache line, the
//! refusal of newer cache formats, and `--diff` by node ID.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use dag_agent::config::{Dag, NodeBudget};
use dag_agent::engine;
use dag_agent::nodes::MockNodeExecutor;
use dag_agent::replay::{CachedExecutor, ResponseCache};
use dag_agent::state::RunContext;
use serde_json::Value;
use sha2::{Digest, Sha256};

const PIPELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/pipeline.toml");
const BASELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ci/baseline.jsonl");
const EXPECTED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ci/expected.txt");

/// The prompt a node without inputs is given, as `format_inputs` builds it.
const NO_INPUTS_PROMPT: &str = "Complete the task described in your instructions.";

/// A line written by a future dag-agent.
const NEWER_LINE: &str =
    r#"{"version":2,"key":"future","node_id":"researcher","response":"r","ts":"t"}"#;

/// Responses for `pipeline.toml`.
const RESPONSES: [(&str, &str); 3] = [
    ("researcher", "notes"),
    ("writer", "draft"),
    ("critic", "critique"),
];

fn sha256(text: &str) -> String {
    Sha256::digest(text)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Runs the binary without an API key, so a live LLM call could not succeed.
fn run<S: AsRef<OsStr>>(args: &[S]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dag-agent"))
        .args(args)
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL")
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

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

#[tokio::test]
async fn new_lines_carry_version_and_components() {
    let dir = tempfile::tempdir().unwrap();
    let cache = record(
        dir.path(),
        "run",
        &pipeline_toml(),
        &RESPONSES,
        Some("paper"),
    )
    .await;
    let dag = Dag::from_toml(PIPELINE).unwrap();
    let lines = lines(&cache);
    assert_eq!(lines.len(), 3);

    let researcher_response = line_of(&lines, "researcher")["response"]
        .as_str()
        .unwrap()
        .to_owned();
    let writer_response = line_of(&lines, "writer")["response"]
        .as_str()
        .unwrap()
        .to_owned();
    let expected_input = |id: &str| match id {
        "researcher" => NO_INPUTS_PROMPT.to_owned(),
        "writer" => format!("## researcher\n\n{researcher_response}"),
        _ => format!("## writer\n\n{writer_response}"),
    };
    for spec in &dag.nodes {
        let line = line_of(&lines, &spec.id);
        assert_eq!(line["version"], 1, "{line}");

        let components = line["components"].as_object().unwrap();
        let mut names: Vec<&str> = components.keys().map(String::as_str).collect();
        names.sort_unstable();
        // Exactly five components, and none for the node ID.
        assert_eq!(
            names,
            [
                "document_hash",
                "input_hash",
                "max_tokens",
                "model",
                "preamble_hash"
            ]
        );
        assert_eq!(components["input_hash"], sha256(&expected_input(&spec.id)));
        assert_eq!(components["preamble_hash"], sha256(&spec.agent.preamble));
        assert_eq!(components["document_hash"], sha256("paper"));
        assert_eq!(components["model"], "openai:auto");
        assert!(components["max_tokens"].is_u64(), "{line}");
        assert_eq!(components["max_tokens"], NodeBudget::default().max_tokens);

        let upstream = line["upstream"].as_object().unwrap();
        let expected: Vec<(String, String)> = spec
            .inputs
            .iter()
            .map(|id| {
                let response = line_of(&lines, id)["response"].as_str().unwrap();
                (id.clone(), sha256(response))
            })
            .collect();
        let actual: Vec<(String, String)> = upstream
            .iter()
            .map(|(id, hash)| (id.clone(), hash.as_str().unwrap().to_owned()))
            .collect();
        assert_eq!(actual, expected, "{line}");
    }
}

#[test]
fn old_format_lines_still_replay() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("baseline.jsonl");
    std::fs::copy(BASELINE, &cache).unwrap();
    let output = run(&[
        OsStr::new("--config"),
        OsStr::new(PIPELINE),
        OsStr::new("--replay"),
        OsStr::new("--cache"),
        cache.as_os_str(),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), std::fs::read_to_string(EXPECTED).unwrap());
}

#[test]
fn newer_version_is_refused_by_replay() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("run.jsonl");
    // The newer line comes first, before every matching entry.
    let baseline = std::fs::read_to_string(BASELINE).unwrap();
    std::fs::write(&cache, format!("{NEWER_LINE}\n{baseline}")).unwrap();
    let output = run(&[
        OsStr::new("--config"),
        OsStr::new(PIPELINE),
        OsStr::new("--replay"),
        OsStr::new("--cache"),
        cache.as_os_str(),
    ]);
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "");
    let stderr = stderr(&output);
    assert_names_newer_line(stderr, &cache, 1);
    assert!(!stderr.contains("API_KEY"), "{stderr}");
}

/// A version 0 line, as written before this item.
fn v0(key: &str, node_id: &str, response: &str) -> Value {
    serde_json::json!({"key": key, "node_id": node_id, "response": response, "ts": "t"})
}

/// A version 1 line whose components are placeholders; tests change them.
fn v1(key: &str, node_id: &str, response: &str) -> Value {
    serde_json::json!({
        "version": 1,
        "key": key,
        "node_id": node_id,
        "response": response,
        "ts": "t",
        "components": {
            "input_hash": "input",
            "preamble_hash": "preamble",
            "document_hash": null,
            "model": "openai:auto",
            "max_tokens": 4096,
        },
        "upstream": {},
    })
}

/// Writes `lines` to `dir/name`.
fn write_lines(dir: &Path, name: &str, lines: &[Value]) -> PathBuf {
    let path = dir.join(name);
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(&path, text).unwrap();
    path
}

/// Runs `--diff old new`.
fn diff(old: &Path, new: &Path) -> Output {
    run(&[OsStr::new("--diff"), old.as_os_str(), new.as_os_str()])
}

/// Runs `--diff` on two files holding `old` and `new`.
fn diff_lines(old: &[Value], new: &[Value]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let old = write_lines(dir.path(), "old.jsonl", old);
    let new = write_lines(dir.path(), "new.jsonl", new);
    diff(&old, &new)
}

/// The note `--diff` prints for a file with version 0 lines.
fn note(path: &Path) -> String {
    format!(
        "note: `{}` has entries without a format version; \
         their nodes are compared by cache key only\n",
        path.display()
    )
}

#[test]
fn last_entry_per_node_id_wins() {
    let old = [v1("k1", "writer", "one\n"), v1("k2", "writer", "two\n")];

    // Only the last line of `writer` is compared, and it matches.
    let output = diff_lines(&old, &[v1("k2", "writer", "two\n")]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "");
    assert_eq!(stderr(&output), "");

    // Compared with the first line, the node is reported once, as changed.
    let output = diff_lines(&[v1("k2", "writer", "two\n")], &old[..1]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let stdout = stdout(&output);
    assert!(stdout.starts_with("~ "), "{stdout}");
    assert!(stdout.contains("--- writer (run 1)\n+++ writer (run 2)\n"));
    assert!(stdout.contains("-two\n+one\n"), "{stdout}");
    assert!(!stdout.contains("removed") && !stdout.contains("added"));
}

#[test]
fn old_format_falls_back_to_key_matching() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();

    // One file wholly version 0: matched by key, one note for that file.
    let old = write_lines(
        dir,
        "old.jsonl",
        &[
            v0("k1", "researcher", "r\n"),
            v0("k2", "writer", "w\n"),
            v0("k2", "writer", "w\n"),
        ],
    );
    let new = write_lines(
        dir,
        "new.jsonl",
        &[v1("k1", "researcher", "r\n"), v1("k3", "writer", "w2\n")],
    );
    let output = diff(&old, &new);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "~ changed: writer\n--- writer (run 1)\n+++ writer (run 2)\n\
         @@ -1 +1 @@\n-w\n+w2\n"
    );
    assert_eq!(stderr(&output), note(&old));

    // Both files version 0, same node ID, different keys: changed, no reason.
    let both = write_lines(dir, "both.jsonl", &[v0("k4", "writer", "w\n")]);
    let output = diff(&old, &both);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "  removed: researcher\n~ changed: writer\n"
    );
    assert_eq!(stderr(&output), format!("{}{}", note(&old), note(&both)));

    // The same file twice: no differences, and one note.
    let output = diff(&old, &old);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "");
    assert_eq!(stderr(&output), note(&old));
}

#[test]
fn newer_version_is_refused_by_diff() {
    let dir = tempfile::tempdir().unwrap();
    let good = write_lines(dir.path(), "good.jsonl", &[v1("k", "writer", "w")]);
    let newer = dir.path().join("newer.jsonl");
    std::fs::write(
        &newer,
        format!("{}\n{NEWER_LINE}\n", v0("k", "writer", "w")),
    )
    .unwrap();
    for (old, new) in [(&good, &newer), (&newer, &good)] {
        let output = diff(old, new);
        assert_ne!(output.status.code(), Some(0));
        assert_eq!(stdout(&output), "");
        assert_names_newer_line(stderr(&output), &newer, 2);
    }
}

#[test]
fn diff_ignores_unknown_fields() {
    let old = v1("k1", "writer", "one\n");
    let mut new = v1("k2", "writer", "two\n");
    new["components"]["preamble_hash"] = "other".into();
    let with_extra = |line: &Value| {
        let mut line = line.clone();
        line["tools_hash"] = "abc".into();
        line["components"]["future"] = true.into();
        line
    };
    let plain = diff_lines(std::slice::from_ref(&old), std::slice::from_ref(&new));
    let extra = diff_lines(&[with_extra(&old)], &[with_extra(&new)]);
    assert_eq!(plain.status.code(), Some(1), "{}", stderr(&plain));
    assert_eq!(extra.status, plain.status);
    assert_eq!(stdout(&extra), stdout(&plain));
    assert_eq!(stderr(&extra), "");
}

/// Returns `line` with `components[field]` set to `value`.
fn with_component(mut line: Value, field: &str, value: impl Into<Value>) -> Value {
    line["components"][field] = value.into();
    line
}

/// `pipeline.toml` with `from` replaced by `to`.
fn pipeline_with(from: &str, to: &str) -> String {
    let toml = pipeline_toml();
    assert!(toml.contains(from), "`{from}` not in pipeline.toml");
    toml.replacen(from, to, 1)
}

const WRITER_PREAMBLE: &str = "You are a technical writer. Use the research to draft an article.";

#[tokio::test]
async fn preamble_change_is_reported_per_node() {
    let dir = tempfile::tempdir().unwrap();
    let old = record(
        dir.path(),
        "old",
        &pipeline_toml(),
        &[
            ("researcher", "notes\n"),
            ("writer", "draft\n"),
            ("critic", "critique\n"),
        ],
        None,
    )
    .await;
    let new = record(
        dir.path(),
        "new",
        &pipeline_with(
            WRITER_PREAMBLE,
            "You are a technical writer. Write a short article.",
        ),
        &[
            ("researcher", "notes\n"),
            ("writer", "draft two\n"),
            ("critic", "critique two\n"),
        ],
        None,
    )
    .await;
    let output = diff(&old, &new);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "~ changed: writer\n    preamble changed\n\
         --- writer (run 1)\n+++ writer (run 2)\n@@ -1 +1 @@\n-draft\n+draft two\n\
         ~ changed: critic\n    input changed because upstream `writer` changed\n\
         --- critic (run 1)\n+++ critic (run 2)\n@@ -1 +1 @@\n-critique\n+critique two\n"
    );
    assert_eq!(stderr(&output), "");
}

#[tokio::test]
async fn each_component_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let base = record(dir, "base", &pipeline_toml(), &RESPONSES, None).await;

    // model: only `writer` changes; its response, and so `critic`'s input, do not.
    let model = pipeline_with(
        "model = \"openai:auto\"\npreamble = \"You are a technical writer.",
        "model = \"openai:other\"\npreamble = \"You are a technical writer.",
    );
    let model = record(dir, "model", &model, &RESPONSES, None).await;
    let output = diff(&base, &model);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "~ changed: writer\n    model: openai:auto → openai:other\n"
    );

    // max_tokens
    let budget = pipeline_with(
        "inputs = [\"researcher\"]\n",
        "inputs = [\"researcher\"]\n\n[nodes.budget]\nmax_tokens = 1024\n",
    );
    let budget = record(dir, "budget", &budget, &RESPONSES, None).await;
    let output = diff(&base, &budget);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "~ changed: writer\n    max_tokens: 4096 → 1024\n"
    );

    // document: named on every node, after the upstream reason.
    let paper = record(dir, "paper", &pipeline_toml(), &RESPONSES, Some("paper")).await;
    let other = record(dir, "other", &pipeline_toml(), &RESPONSES, Some("other")).await;
    let output = diff(&paper, &other);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.starts_with("~ changed: researcher\n    document changed\n--- researcher (run 1)\n"),
        "{text}"
    );
    assert!(
        text.ends_with(
            "~ changed: writer\n    input changed because upstream `researcher` changed\n    \
             document changed\n~ changed: critic\n    document changed\n"
        ),
        "{text}"
    );

    // input, with identical upstream responses: no upstream reason.
    let mut old = with_component(v1("k1", "writer", "w"), "input_hash", "a");
    old["upstream"] = serde_json::json!({"researcher": "h"});
    let new = with_component(v1("k2", "writer", "w"), "input_hash", "b");
    let mut same_upstream = new.clone();
    same_upstream["upstream"] = old["upstream"].clone();
    for new in [same_upstream, new] {
        let output = diff_lines(std::slice::from_ref(&old), &[new]);
        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        assert_eq!(stdout(&output), "~ changed: writer\n    input changed\n");
    }
}

#[test]
fn key_change_with_matching_components_is_reason_unknown() {
    let output = diff_lines(&[v1("k1", "n", "same\n")], &[v1("k2", "n", "same\n")]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(stdout(&output), "~ changed (reason unknown): n\n");
    assert_eq!(stderr(&output), "");

    let output = diff_lines(&[v1("k1", "n", "one\n")], &[v1("k2", "n", "two\n")]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "~ changed (reason unknown): n\n--- n (run 1)\n+++ n (run 2)\n\
         @@ -1 +1 @@\n-one\n+two\n"
    );
    assert_eq!(stderr(&output), "");
}

#[test]
fn last_line_wins_across_versions() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let p1 = with_component(v1("k1", "writer", "w"), "preamble_hash", "p1");
    let new = write_lines(
        dir,
        "new.jsonl",
        &[with_component(
            v1("k3", "writer", "w"),
            "preamble_hash",
            "p2",
        )],
    );

    // Version 0 after version 1: matched by key, no reason.
    let old = write_lines(dir, "v0_last.jsonl", &[p1.clone(), v0("k2", "writer", "w")]);
    let output = diff(&old, &new);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(stdout(&output), "~ changed: writer\n");
    assert_eq!(stderr(&output), note(&old));

    // Version 1 after version 0: the reason is named; the note still names the file.
    let old = write_lines(dir, "v1_last.jsonl", &[v0("k2", "writer", "w"), p1.clone()]);
    let output = diff(&old, &new);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(stdout(&output), "~ changed: writer\n    preamble changed\n");
    assert_eq!(stderr(&output), note(&old));

    // Version 1 without components: no reason and no note.
    let mut bare = p1;
    bare.as_object_mut().unwrap().remove("components");
    let old = write_lines(dir, "bare.jsonl", &[bare]);
    let output = diff(&old, &new);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(stdout(&output), "~ changed: writer\n");
    assert_eq!(stderr(&output), "");
}

#[test]
fn mixed_file_falls_back_per_node() {
    let dir = tempfile::tempdir().unwrap();
    let old = write_lines(
        dir.path(),
        "old.jsonl",
        &[
            v0("k1", "researcher", "r"),
            with_component(v1("k2", "writer", "w"), "preamble_hash", "p1"),
        ],
    );
    let new = write_lines(
        dir.path(),
        "new.jsonl",
        &[
            v1("k3", "researcher", "r"),
            with_component(v1("k4", "writer", "w"), "preamble_hash", "p2"),
        ],
    );
    let output = diff(&old, &new);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "~ changed: researcher\n~ changed: writer\n    preamble changed\n"
    );
    assert_eq!(stderr(&output), note(&old));
}

/// Tests that drive the terminal UI, so they need the `tui` feature (spec 05).
#[cfg(feature = "tui")]
mod tui {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use dag_agent::config::NodeSpec;
    use dag_agent::engine::{NodeError, NodeExecutor, NodeResponse};
    use dag_agent::ui::{step, App, Mode};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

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
}
