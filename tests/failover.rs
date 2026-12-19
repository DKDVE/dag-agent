//! Tests of multi-provider failover (item 03): named providers, the default
//! provider, routing, failover, the warning and `--strict`, and what the cache
//! records.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::*;

/// Writes `toml` to a pipeline file in a fresh temp dir and runs the binary
/// on it with `args`, with dag-agent's variables cleared.
fn run_with(toml: &str, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    run_in(dir.path(), toml, args, &[])
}

/// Like [`run_with`] in `dir`, with the variables `vars` set.
fn run_in(dir: &Path, toml: &str, args: &[&str], vars: &[(&str, &str)]) -> Output {
    let config = dir.join("pipeline.toml");
    std::fs::write(&config, toml).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_dag-agent"));
    command
        .arg("--config")
        .arg(&config)
        .args(args)
        .current_dir(dir)
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL");
    for (name, value) in vars {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Runs `--validate` on `extra` followed by one node `a` with the settings
/// `node`, and returns its stderr after checking that it failed.
fn rejected(extra: &str, node: &str) -> String {
    let toml = format!(
        "{extra}\n[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n{node}\n"
    );
    let output = run_with(&toml, &["--validate"]);
    assert!(!output.status.success(), "{toml} was accepted");
    stderr(&output)
}

const TWO: &str = "default_provider = \"primary\"\n[providers.primary]\n[providers.backup]\n";

#[test]
fn missing_default_provider_is_rejected() {
    let err = rejected("[providers.primary]\n[providers.backup]\n", "");
    assert!(err.contains("default_provider is required"), "{err}");
}

#[test]
fn unknown_provider_name_is_rejected() {
    let err = rejected("default_provider = \"ghost\"\n[providers.primary]\n", "");
    assert!(
        err.contains("default_provider names undefined provider `ghost`"),
        "{err}"
    );
    let err = rejected(TWO, "providers = [\"primary\", \"ghost\"]");
    assert!(
        err.contains("node `a`: providers names undefined provider `ghost`"),
        "{err}"
    );
}

#[test]
fn shorthand_and_full_form_together_are_rejected() {
    let err = rejected("[provider]\n[providers.primary]\n", "");
    assert!(err.contains("[provider]"), "{err}");
    assert!(err.contains("[providers.<name>]"), "{err}");
}

#[test]
fn override_for_unlisted_provider_is_rejected() {
    let err = rejected(
        TWO,
        "providers = [\"primary\"]\nmodel_overrides = { backup = \"openai:small\" }",
    );
    assert!(
        err.contains("model_overrides names `backup`, which is not in the node's providers"),
        "{err}"
    );
    // Decision P4: an override on the node's first provider is refused too.
    let err = rejected(
        TWO,
        "providers = [\"primary\", \"backup\"]\nmodel_overrides = { primary = \"openai:small\" }",
    );
    assert!(err.contains("set `model` instead"), "{err}");
}

#[test]
fn valid_provider_tables_pass_validate() {
    let toml = format!(
        "{TWO}\n[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n\
         providers = [\"primary\", \"backup\"]\nmodel_overrides = {{ backup = \"openai:small\" }}\n"
    );
    let output = run_with(&toml, &["--validate"]);
    assert!(output.status.success(), "{}", stderr(&output));
}

/// One node `a` with the settings `node`, after `extra`.
fn pipeline(extra: &str, node: &str) -> String {
    format!("{extra}\n[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n{node}\n")
}

/// A `[providers.<name>]` table for `url` with 1 ms backoff.
fn table(name: &str, url: &str, extra: &str) -> String {
    format!(
        "[providers.{name}]\nbase_url = \"{url}\"\nbackoff_base_ms = 1\nbackoff_max_ms = 1\n{extra}"
    )
}

/// Runs `toml` live in a fresh temp dir with `DAG_AGENT_API_KEY` set, the
/// variables `vars` and any `flags`; the cache goes to `run.jsonl` there.
/// Returns the output and the temp dir.
async fn run_live(
    toml: &str,
    flags: &[&str],
    vars: &[(&str, &str)],
) -> (Output, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("pipeline.toml");
    std::fs::write(&config, toml).unwrap();
    // Asynchronous, so the mock servers on this runtime keep answering.
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dag-agent"));
    command
        .arg("--config")
        .arg(&config)
        .args(["--cache", "run.jsonl"])
        .args(flags)
        .current_dir(dir.path())
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL")
        .env("DAG_AGENT_API_KEY", "test-key");
    for (name, value) in vars {
        command.env(name, value);
    }
    (command.output().await.unwrap(), dir)
}

// AC7 — the default provider

#[tokio::test]
async fn single_provider_is_default() {
    let only = MockServer::start(vec![Reply::ok("from only")]).await;
    let toml = pipeline(&table("only", &only.url, ""), "");
    let (output, _dir) = run_live(&toml, &[], &[]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(only.count(), 1);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "from only\n");

    let shorthand = MockServer::start(vec![Reply::ok("from shorthand")]).await;
    let toml = pipeline(
        &format!("[provider]\nbase_url = \"{}\"\n", shorthand.url),
        "",
    );
    let (output, _dir) = run_live(&toml, &[], &[]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(shorthand.count(), 1);
}

#[tokio::test]
async fn default_provider_selects() {
    let primary = MockServer::start(vec![Reply::ok("primary")]).await;
    let backup = MockServer::start(vec![Reply::ok("backup")]).await;
    let toml = pipeline(
        &format!(
            "default_provider = \"backup\"\n{}{}",
            table("primary", &primary.url, ""),
            table("backup", &backup.url, "")
        ),
        "",
    );
    let (output, _dir) = run_live(&toml, &[], &[]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!((primary.count(), backup.count()), (0, 1));
}

#[tokio::test]
async fn missing_fallback_key_is_reported_before_run() {
    let primary = MockServer::start(vec![Reply::ok("primary")]).await;
    let backup = MockServer::start(vec![Reply::ok("backup")]).await;
    let toml = pipeline(
        &format!(
            "default_provider = \"primary\"\n{}{}",
            table("primary", &primary.url, ""),
            table("backup", &backup.url, "api_key_env = \"MY_BACKUP_KEY\"\n")
        ),
        "providers = [\"primary\", \"backup\"]",
    );
    let (output, _dir) = run_live(&toml, &[], &[]).await;
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(
        err.contains("MY_BACKUP_KEY not set (provider `backup`). Export it to run live LLM calls."),
        "{err}"
    );
    assert_eq!((primary.count(), backup.count()), (0, 0));
}

const PIPELINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/pipeline.toml");

/// The cache lines a run wrote to `run.jsonl` in `dir`, parsed as JSON.
fn cache_lines(dir: &Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(dir.join("run.jsonl")).unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

// AC8 — the shorthand keeps working

#[tokio::test]
async fn shorthand_still_works() {
    let mock = MockServer::start(vec![Reply::ok("answer")]).await;
    let toml = format!(
        "{}\n[provider]\nbase_url = \"{}\"\n",
        std::fs::read_to_string(PIPELINE).unwrap(),
        mock.url
    );
    let (output, dir) = run_live(&toml, &[], &[]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(mock.count(), 3);
    let lines = cache_lines(dir.path());
    assert_eq!(lines.len(), 3);
    for line in &lines {
        assert_eq!(
            line["served_by"],
            serde_json::json!({"provider": "default", "model": "openai:auto", "fallback": false})
        );
    }
}
