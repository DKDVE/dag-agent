//! Tests of multi-provider failover (item 03): named providers, the default
//! provider, routing, failover, the warning and `--strict`, and what the cache
//! records.

use std::path::Path;
use std::process::{Command, Output};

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
