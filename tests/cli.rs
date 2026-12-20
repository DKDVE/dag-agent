//! Tests of the `--validate`, `--diff` and `--input` flags and of `plan`'s usage
//! errors, run against the built binary.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use dag_agent::config::NodeBudget;
use dag_agent::replay::ResponseCache;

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

/// Runs a live pipeline in a temp dir with only `DAG_AGENT_API_KEY` among
/// dag-agent's variables, if `key` is given.
fn run_live(key: Option<&str>) -> Output {
    // A port nothing listens on: it was free a moment ago.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .unwrap()
        .port();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("pipeline.toml");
    std::fs::write(
        &config,
        format!(
            "[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n\n\
             [provider]\nbase_url = \"http://127.0.0.1:{port}/v1\"\nmax_attempts = 1\n"
        ),
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_dag-agent"));
    command
        .arg("--config")
        .arg(&config)
        .current_dir(dir.path())
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL");
    if let Some(key) = key {
        command.env("DAG_AGENT_API_KEY", key);
    }
    command.output().unwrap()
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

/// Runs `--validate` on a pipeline of nodes given as `(id, inputs)`.
fn validate(nodes: &[(&str, &[&str])]) -> Output {
    let toml: String = nodes
        .iter()
        .map(|(id, inputs)| {
            format!(
                "[[nodes]]\nid = \"{id}\"\nmodel = \"openai:auto\"\n\
                 preamble = \"p\"\ninputs = {inputs:?}\n"
            )
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("pipeline.toml");
    std::fs::write(&config, toml).unwrap();
    run(&[
        OsStr::new("--validate"),
        OsStr::new("--config"),
        config.as_os_str(),
    ])
}

/// Writes a cache file with one line per `(key, node_id, response)`.
fn write_cache(dir: &Path, name: &str, entries: &[(&str, &str, &str)]) -> PathBuf {
    let lines: String = entries
        .iter()
        .map(|(key, node_id, response)| {
            let entry = serde_json::json!({
                "key": key,
                "node_id": node_id,
                "response": response,
                "ts": name, // Differs between files, and must be ignored.
            });
            format!("{entry}\n")
        })
        .collect();
    let path = dir.join(name);
    std::fs::write(&path, lines).unwrap();
    path
}

/// Runs `--diff` on two cache files with the given entries.
fn diff(old: &[(&str, &str, &str)], new: &[(&str, &str, &str)]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let old = write_cache(dir.path(), "old.jsonl", old);
    let new = write_cache(dir.path(), "new.jsonl", new);
    run(&[OsStr::new("--diff"), old.as_os_str(), new.as_os_str()])
}

#[test]
fn validate_prints_plan() {
    let output = validate(&[
        ("critic", &["writer"]),
        ("researcher", &[]),
        ("writer", &["researcher"]),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "Layer 1: researcher\nLayer 2: writer\nLayer 3: critic\n\
         Parallelism: max 1 node per layer\nTotal nodes: 3\n"
    );
}

#[test]
fn validate_prints_parallel_nodes_on_one_line() {
    let output = validate(&[("a", &[]), ("b", &[]), ("c", &["a", "b"])]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "Layer 1: a, b\nLayer 2: c\n\
         Parallelism: max 2 nodes per layer\nTotal nodes: 3\n"
    );
}

#[test]
fn validate_rejects_cycle() {
    let output = validate(&[("a", &["b"]), ("b", &["a"])]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    let stderr = stderr(&output);
    assert!(stderr.contains("cycle"), "{stderr}");
    assert!(stderr.contains("a -> b -> a"), "{stderr}");
}

#[test]
fn diff_prints_changed_response() {
    let output = diff(
        &[
            ("k1", "researcher", "same\n"),
            ("k2", "writer", "one\ntwo\nthree\n"),
        ],
        &[
            ("k1", "researcher", "same\n"),
            ("k2", "writer", "one\n2\nthree\n"),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "--- writer (run 1)\n+++ writer (run 2)\n\
         @@ -1,3 +1,3 @@\n one\n-two\n+2\n three\n"
    );
}

#[test]
fn diff_prints_removed_and_added_nodes() {
    let output = diff(
        &[("k1", "researcher", "r"), ("k2", "writer", "w")],
        &[("k3", "critic", "c"), ("k1", "researcher", "r")],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(stdout(&output), "  removed: writer\n+ added: critic\n");
}

#[test]
fn diff_of_same_responses_is_empty() {
    // The last line of a repeated key wins, and the order does not matter.
    let output = diff(
        &[("k1", "a", "old"), ("k2", "b", "b"), ("k1", "a", "new")],
        &[("k2", "b", "b"), ("k1", "a", "new")],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "");
}

#[test]
fn diff_reports_malformed_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.jsonl");
    std::fs::write(&path, "{\"key\":\"k\n").unwrap();
    let output = run(&[OsStr::new("--diff"), path.as_os_str(), path.as_os_str()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("bad.jsonl:1"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn conflicting_flags_are_rejected() {
    let config = ["--config", "pipeline.toml"];
    for args in [
        &["--validate", "--replay"][..],
        &["--diff", "a", "b"],
        &["--diff", "a", "b", "--validate"],
        &["--validate", "--input", "paper.txt"],
    ] {
        let output = run(&[args, &config].concat());
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn input_document_selects_the_cached_response() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    let toml = "[[nodes]]\nid = \"reader\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n";
    std::fs::write(path("pipeline.toml"), toml).unwrap();
    std::fs::write(path("paper.txt"), "paper").unwrap();
    std::fs::write(path("other.txt"), "other").unwrap();
    let key = ResponseCache::key(
        "reader",
        "Complete the task described in your instructions.",
        "openai:auto",
        "p",
        NodeBudget::default().max_tokens,
        Some("paper"),
    );
    let cache = write_cache(dir.path(), "run.jsonl", &[(&key, "reader", "summary")]);
    let replay = |input: &str| {
        run(&[
            OsStr::new("--replay"),
            OsStr::new("--config"),
            path("pipeline.toml").as_os_str(),
            OsStr::new("--cache"),
            cache.as_os_str(),
            OsStr::new("--input"),
            path(input).as_os_str(),
        ])
    };

    let output = replay("paper.txt");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "summary\n");

    // Not in the cache, and there is no API key for a live call.
    assert_eq!(replay("other.txt").status.code(), Some(1));

    let output = replay("missing.txt");
    assert_eq!(output.status.code(), Some(1));
    let stderr = stderr(&output);
    assert!(stderr.contains("could not read input document"), "{stderr}");
    assert!(stderr.contains("missing.txt"), "{stderr}");
}

#[test]
fn new_key_passes_run_check() {
    let output = run_live(Some("k"));
    let stderr = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("provider error"), "{stderr}");
    assert!(!stderr.contains("not set"), "{stderr}");
}

#[test]
fn missing_key_error_names_new_variable() {
    let output = run_live(None);
    let stderr = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("DAG_AGENT_API_KEY not set. Export it to run live LLM calls."),
        "{stderr}"
    );
}

/// Without the `tui` feature, `--ui` is a usage error (spec 05, AC7). Run with
/// `cargo test --no-default-features --test cli`.
#[cfg(not(feature = "tui"))]
#[test]
fn ui_without_tui_feature_is_rejected() {
    let output = run(&["--config", "pipeline.toml", "--ui"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stderr(&output).contains("tui"), "{}", stderr(&output));
}

/// `--seed` was removed (spec 06, AC6): passing it is a usage error and
/// `--help` does not mention it.
#[test]
fn seed_flag_is_rejected() {
    let output = run(&["--config", "pipeline.toml", "--validate", "--seed", "7"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stderr(&output).contains("--seed"), "{}", stderr(&output));

    let help = run(&["--help"]);
    assert_eq!(help.status.code(), Some(0), "{}", stderr(&help));
    assert!(!stdout(&help).contains("seed"), "{}", stdout(&help));
}

/// A goal for the `plan` subcommand.
const GOAL: &str = "Summarize a research paper and write a blog post";

/// Runs the binary in an empty directory without an API key. Moved with the
/// two `plan` tests below from `tests/planner.rs` (spec 06, AC7a).
fn run_in_empty_dir(args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_dag-agent"))
        .args(args)
        .current_dir(dir.path())
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL")
        .output()
        .unwrap()
}

#[test]
fn plan_needs_an_api_key_but_no_config() {
    let output = run_in_empty_dir(&["plan", GOAL, "--dry-run"]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("DAG_AGENT_API_KEY not set"), "{stderr}");
}

#[test]
fn plan_usage_errors_are_rejected() {
    for args in [&["plan"][..], &["--config", "a.toml", "plan", GOAL], &[]] {
        assert_eq!(run_in_empty_dir(args).status.code(), Some(2), "{args:?}");
    }
}
