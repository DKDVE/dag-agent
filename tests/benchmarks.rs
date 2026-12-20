//! Checks that the standard-library Python baseline of the benchmarks does the
//! same work as dag-agent: identical stdout in both measured modes (spec 00, AC2),
//! and that `README.md` keeps the parts of its reference numbers (spec 00, AC5).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const API_KEY_VARS: [&str; 2] = ["FREELLMAPI_API_KEY", "DAG_AGENT_API_KEY"];

/// Returns whether a `python3` of version 3.11 or later is on `PATH`.
fn has_python_311() -> bool {
    Command::new("python3")
        .args(["-c", "import sys; sys.exit(sys.version_info < (3, 11))"])
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Runs `program` with `args`, without any API key in its environment.
fn run(program: impl AsRef<std::ffi::OsStr>, args: &[&Path]) -> Output {
    let mut command = Command::new(program);
    command.args(args).current_dir(ROOT);
    for var in API_KEY_VARS {
        command.env_remove(var);
    }
    command.output().unwrap()
}

/// Asserts both runs succeeded and printed the same bytes.
fn assert_same(mode: &str, dag_agent: &Output, minimal: &Output) {
    assert!(
        dag_agent.status.success(),
        "dag-agent {mode} failed: {}",
        String::from_utf8_lossy(&dag_agent.stderr)
    );
    assert!(
        minimal.status.success(),
        "minimal baseline {mode} failed: {}",
        String::from_utf8_lossy(&minimal.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&minimal.stdout),
        String::from_utf8_lossy(&dag_agent.stdout),
        "{mode} output differs"
    );
    assert_eq!(minimal.stdout, dag_agent.stdout, "{mode} bytes differ");
}

#[test]
fn minimal_baseline_matches_dag_agent() {
    if !has_python_311() {
        eprintln!("SKIPPED: minimal_baseline_matches_dag_agent needs python3 >= 3.11");
        return;
    }
    let root = Path::new(ROOT);
    let config = root.join("pipeline.toml");
    let script = root.join("bench/python/minimal/dag_minimal.py");
    // Both implementations read a copy, so a miss could never append to ci/.
    let dir = tempfile::tempdir().unwrap();
    let cache: PathBuf = dir.path().join("baseline.jsonl");
    std::fs::copy(root.join("ci/baseline.jsonl"), &cache).unwrap();
    let binary = env!("CARGO_BIN_EXE_dag-agent");
    let flag = |name: &'static str| Path::new(name);

    let validate = [flag("--config"), &config, flag("--validate")];
    let replay = [
        flag("--config"),
        &config,
        flag("--replay"),
        flag("--cache"),
        &cache,
    ];
    let python = |args: &[&Path]| {
        let mut full: Vec<&Path> = vec![flag("-I"), flag("-S"), &script];
        full.extend_from_slice(args);
        run("python3", &full)
    };

    assert_same("--validate", &run(binary, &validate), &python(&validate));
    assert_same("--replay", &run(binary, &replay), &python(&replay));
    let replayed = std::fs::read_to_string(&cache).unwrap();
    let original = std::fs::read_to_string(root.join("ci/baseline.jsonl")).unwrap();
    assert_eq!(replayed, original, "a replay appended to the cache");
}

/// Returns the README's `## Performance` section, up to the next `## ` heading.
fn performance_section(readme: &str) -> &str {
    let start = readme
        .find("\n## Performance\n")
        .expect("README.md has a `## Performance` section")
        + 1;
    let rest = &readme[start..];
    let end = rest[1..].find("\n## ").map_or(rest.len(), |i| i + 2);
    &rest[..end]
}

#[test]
fn readme_has_reference_numbers() {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let section = performance_section(&readme);

    assert!(
        section.contains("python3 bench/compare.py --binary target/release/dag-agent"),
        "the Performance section names the command that produced the table"
    );

    let row = section
        .lines()
        .find(|line| {
            line.starts_with("| Start-up time (fresh process, warm file cache), `--replay`")
        })
        .expect("the Performance section has the `--replay` start-up row");
    let cells: Vec<&str> = row.trim_matches('|').split('|').map(str::trim).collect();
    assert_eq!(cells.len(), 4, "metric plus three implementations: {row}");
    for cell in &cells[1..] {
        let number = cell
            .strip_suffix(" ms")
            .unwrap_or_else(|| panic!("`{cell}` ends in ` ms`"));
        assert!(
            number.starts_with(|c: char| c.is_ascii_digit())
                && number
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == ',' || c == '.'),
            "`{cell}` is a number of milliseconds"
        );
    }

    assert!(
        section.lines().any(|line| line.starts_with("- CPU:")),
        "the Performance section names the runner's CPU"
    );
    assert!(
        section.lines().any(|line| line.starts_with("- Memory:")),
        "the Performance section names the runner's memory"
    );
    assert!(
        section
            .lines()
            .any(|line| line.contains("network-bound") && line.contains("Rust does not change")),
        "the Performance section says live LLM latency is network-bound"
    );
}
