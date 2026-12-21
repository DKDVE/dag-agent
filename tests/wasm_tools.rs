//! WASM tools (spec 07). Tests that run a tool need the `wasm-tools` feature
//! and are in the module `with_feature`; the others run in every build. None
//! of them call an LLM.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output};

use dag_agent::config::Dag;
use dag_agent::engine;
use dag_agent::nodes::MockNodeExecutor;
use dag_agent::replay::{CachedExecutor, ResponseCache};
use dag_agent::state::RunContext;
use serde_json::Value;

/// Runs the binary with `args`.
fn run<S: AsRef<OsStr>>(args: &[S]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dag-agent"))
        .args(args)
        .env_remove("DAG_AGENT_API_KEY")
        .env_remove("FREELLMAPI_API_KEY")
        .env_remove("DAG_AGENT_BASE_URL")
        .output()
        .unwrap()
}

/// Runs `--validate` on the pipeline at `config`.
fn validate(config: &Path) -> Output {
    run(&[
        OsStr::new("--config"),
        config.as_os_str(),
        OsStr::new("--validate"),
    ])
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

/// A pipeline with one node `calc` whose only tool is `add`, with `extra`
/// lines in the tool's table.
fn pipeline(extra: &str) -> String {
    format!(
        "[[nodes]]\nid = \"calc\"\nmodel = \"openai:auto\"\npreamble = \"Add the numbers.\"\n\n\
         [[nodes.tools]]\nname = \"add\"\ndescription = \"Adds two integers.\"\n\
         module = \"add.wasm\"\n{extra}\n"
    )
}

/// Runs `dag` over a mock that gives each node of `responses` its text,
/// recording into the new file `cache`, and returns the file's lines.
async fn record(dag: &Dag, cache: &Path, responses: &[(&str, &str)]) -> Vec<Value> {
    let layers = engine::topological_sort(&dag.nodes).unwrap();
    let executor = CachedExecutor::new(
        Box::new(MockNodeExecutor::new(responses.iter().copied())),
        ResponseCache::new(cache.to_path_buf()),
    );
    engine::execute(&layers, &executor, &RunContext::default())
        .await
        .unwrap();
    std::fs::read_to_string(cache)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn tool_less_lines_have_no_tools_hash() {
    let dir = tempfile::tempdir().unwrap();
    let dag = Dag::from_toml(concat!(env!("CARGO_MANIFEST_DIR"), "/pipeline.toml")).unwrap();
    let responses = [("researcher", "a"), ("writer", "b"), ("critic", "c")];
    let lines = record(&dag, &dir.path().join("run.jsonl"), &responses).await;
    assert_eq!(lines.len(), 3);
    for line in lines {
        assert_eq!(line["version"], 1);
        assert!(line.get("tools_hash").is_none(), "{line}");
        assert!(line.get("tool_calls").is_none(), "{line}");
    }
}

/// Runs `--diff` on two files.
fn diff(old: &Path, new: &Path) -> Output {
    run(&[OsStr::new("--diff"), old.as_os_str(), new.as_os_str()])
}

/// The same literal output is expected with and without the feature (AC9b).
#[test]
fn diff_names_tools_changed_in_every_build() {
    let line = |key: &str, tools_hash: Option<&str>| {
        let mut line = serde_json::json!({
            "version": 1,
            "key": key,
            "node_id": "calc",
            "response": format!("{key}\n"),
            "ts": "t",
            "components": {
                "input_hash": "i",
                "preamble_hash": "p",
                "document_hash": null,
                "model": "openai:auto",
                "max_tokens": 4096,
            },
            "upstream": {},
        });
        if let Some(hash) = tools_hash {
            line["tools_hash"] = hash.into();
        }
        format!("{line}\n")
    };
    let expected = "~ changed: calc\n    tools changed\n--- calc (run 1)\n+++ calc (run 2)\n\
                    @@ -1 +1 @@\n-one\n+two\n";
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = (dir.path().join("old.jsonl"), dir.path().join("new.jsonl"));
    for (before, after) in [
        (Some("h1"), Some("h2")),
        (None, Some("h2")),
        (Some("h1"), None),
    ] {
        std::fs::write(&old, line("one", before)).unwrap();
        std::fs::write(&new, line("two", after)).unwrap();
        let output = diff(&old, &new);
        assert_eq!(std::str::from_utf8(&output.stdout).unwrap(), expected);
        assert_eq!(stderr(&output), "");
        assert_eq!(output.status.code(), Some(1));
    }
}

/// A build without the feature refuses the pipeline when it loads, whether
/// or not the module exists.
#[cfg(not(feature = "wasm-tools"))]
#[test]
fn tools_need_the_feature() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("p.toml");
    std::fs::write(&config, pipeline("")).unwrap();
    let run_args = [
        OsStr::new("--config"),
        config.as_os_str(),
        OsStr::new("--cache"),
        OsStr::new("unused.jsonl"),
    ];
    for output in [validate(&config), run(&run_args)] {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let expected = "node `calc`: tool `add` needs the `wasm-tools` feature; \
                        rebuild with `--features wasm-tools`";
        assert!(stderr(&output).contains(expected), "{}", stderr(&output));
        assert!(output.stdout.is_empty(), "{output:?}");
    }
}

#[cfg(feature = "wasm-tools")]
mod with_feature {
    use std::fs::{self, File};

    use std::collections::HashMap;
    use std::time::{Duration, SystemTime};

    use dag_agent::config::ConfigError;

    use super::*;

    /// 50 MiB, the most a granted folder may hold (AC12).
    const FOLDER_LIMIT: u64 = 52_428_800;

    /// Writes the pipeline [`pipeline`] gives for `extra`, next to a file
    /// `add.wasm` that need not be a real module.
    fn project(extra: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("p.toml"), pipeline(extra)).unwrap();
        fs::write(dir.path().join("add.wasm"), "not loaded").unwrap();
        dir
    }

    /// Creates `data/<name>` files with these sizes. They are sparse, so they
    /// take no disk space.
    fn sparse_files(dir: &Path, sizes: &[u64]) {
        fs::create_dir_all(dir.join("data")).unwrap();
        for (i, size) in sizes.iter().enumerate() {
            let file = File::create(dir.join(format!("data/{i}"))).unwrap();
            file.set_len(*size).unwrap();
        }
    }

    /// The cache key of the node `calc` of the pipeline in `dir`, loaded
    /// afresh.
    fn key_of(dir: &Path) -> String {
        let dag = Dag::from_toml(dir.join("p.toml")).unwrap();
        ResponseCache::key_for(&dag.nodes[0], &HashMap::new(), &RunContext::default())
            .unwrap()
            .key
    }

    /// Asserts that all of `keys` differ.
    fn assert_distinct(keys: &[(&str, String)]) {
        for (i, (name, key)) in keys.iter().enumerate() {
            for (other_name, other) in &keys[i + 1..] {
                assert_ne!(key, other, "{name} and {other_name}");
            }
        }
    }

    #[test]
    fn tool_change_changes_key() {
        let dir = project("");
        let config = dir.path().join("p.toml");
        fs::create_dir(dir.path().join("data")).unwrap();
        fs::write(dir.path().join("data/x"), "1").unwrap();
        fs::create_dir(dir.path().join("same")).unwrap();
        fs::write(dir.path().join("same/x"), "1").unwrap();
        let original = key_of(dir.path());
        let mut keys = vec![("original", original.clone())];

        fs::write(dir.path().join("add.wasm"), "not loadeD").unwrap();
        keys.push(("module byte", key_of(dir.path())));
        fs::write(dir.path().join("add.wasm"), "not loaded").unwrap();

        let edits = [
            ("name", pipeline("").replace("\"add\"", "\"plus\"")),
            ("description", pipeline("").replace("Adds two", "Sums two")),
            ("fuel", pipeline("limits = { fuel = 1 }")),
            ("memory", pipeline("limits = { memory_mib = 1 }")),
            ("timeout", pipeline("limits = { timeout_ms = 1 }")),
            ("folder", pipeline("folders = [\"data\"]")),
            ("other folder", pipeline("folders = [\"same\"]")),
            ("two folders", pipeline("folders = [\"data\", \"same\"]")),
            ("no tools", {
                let text = pipeline("");
                text[..text.find("[[nodes.tools]]").unwrap()].to_owned()
            }),
        ];
        for (name, text) in edits {
            fs::write(&config, text).unwrap();
            keys.push((name, key_of(dir.path())));
        }
        assert_distinct(&keys);

        // Written-out defaults and another spelling of a path change nothing.
        let defaults = "limits = { fuel = 5_000_000_000, memory_mib = 64, timeout_ms = 2000 }";
        fs::write(&config, pipeline(defaults)).unwrap();
        assert_eq!(key_of(dir.path()), original);
        fs::write(&config, pipeline("folders = [\"./data//\"]")).unwrap();
        let folder = keys.iter().find(|(name, _)| *name == "folder").unwrap();
        assert_eq!(key_of(dir.path()), folder.1);
    }

    #[test]
    fn folder_content_changes_key() {
        let dir = project("folders = [\"data\"]");
        let data = dir.path().join("data");
        fs::create_dir(&data).unwrap();
        fs::write(data.join("a"), "one").unwrap();
        fs::write(data.join("b"), "two").unwrap();
        let original = key_of(dir.path());
        let mut keys = vec![("original", original.clone())];

        fs::write(data.join("a"), "onE").unwrap();
        keys.push(("one byte", key_of(dir.path())));
        fs::write(data.join("a"), "one").unwrap();
        fs::write(data.join("c"), "").unwrap();
        keys.push(("added", key_of(dir.path())));
        fs::rename(data.join("c"), data.join("d")).unwrap();
        keys.push(("renamed", key_of(dir.path())));
        fs::remove_file(data.join("d")).unwrap();
        assert_eq!(key_of(dir.path()), original);
        fs::remove_file(data.join("b")).unwrap();
        keys.push(("removed", key_of(dir.path())));
        assert_distinct(&keys);
    }

    #[test]
    fn mtime_does_not_change_key() {
        let dir = project("folders = [\"data\"]");
        fs::create_dir(dir.path().join("data")).unwrap();
        let file = File::create(dir.path().join("data/a")).unwrap();
        let before = key_of(dir.path());
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        file.set_modified(old).unwrap();
        let module = File::options()
            .write(true)
            .open(dir.path().join("add.wasm"))
            .unwrap();
        module.set_modified(old).unwrap();
        assert_eq!(key_of(dir.path()), before);
    }

    #[tokio::test]
    async fn diff_names_tools_changed() {
        let dir = project("folders = [\"data\"]");
        let path = |name: &str| dir.path().join(name);
        fs::create_dir(path("data")).unwrap();
        fs::write(path("data/x"), "1").unwrap();
        let config = path("p.toml");
        let toml = fs::read_to_string(&config).unwrap();
        let dag = Dag::from_toml(&config).unwrap();
        let lines = record(&dag, &path("old.jsonl"), &[("calc", "3\n")]).await;
        assert_eq!(lines[0]["version"], 1);
        assert_eq!(lines[0]["tools_hash"].as_str().unwrap().len(), 64);

        type Edit<'a> = (&'a str, &'a str, String);
        let edits: [Edit; 3] = [
            ("module", "add.wasm", "other".into()),
            ("folder", "data/x", "2".into()),
            (
                "description",
                "p.toml",
                toml.replace("Adds two", "Sums two"),
            ),
        ];
        for (name, file, contents) in edits {
            let original = fs::read(path(file)).unwrap();
            fs::write(path(file), contents).unwrap();
            let dag = Dag::from_toml(&config).unwrap();
            let new = path(&format!("{name}.jsonl"));
            record(&dag, &new, &[("calc", "4\n")]).await;
            fs::write(path(file), original).unwrap();

            let output = diff(&path("old.jsonl"), &new);
            assert_eq!(
                std::str::from_utf8(&output.stdout).unwrap(),
                "~ changed: calc\n    tools changed\n--- calc (run 1)\n+++ calc (run 2)\n\
                 @@ -1 +1 @@\n-3\n+4\n",
                "{name}"
            );
            assert_eq!(stderr(&output), "", "{name}");
            assert_eq!(output.status.code(), Some(1), "{name}");
        }
    }

    #[test]
    fn missing_module_fails_at_load() {
        let dir = project("");
        fs::remove_file(dir.path().join("add.wasm")).unwrap();
        let config = dir.path().join("p.toml");
        let error = Dag::from_toml(&config).unwrap_err();
        assert!(matches!(error, ConfigError::ToolFile { .. }), "{error:?}");
        let module = dir.path().join("add.wasm");
        let expected = format!(
            "node `calc`: tool `add`: could not read `{}`",
            module.display()
        );
        assert_eq!(error.to_string(), expected);
        let output = validate(&config);
        assert_eq!(output.status.code(), Some(1));
        assert!(stderr(&output).contains(&expected), "{}", stderr(&output));
    }

    #[test]
    fn oversized_folder_is_rejected() {
        let dir = project("folders = [\"data\"]");
        // Over the limit only together.
        sparse_files(dir.path(), &[FOLDER_LIMIT, 1]);
        let output = validate(&dir.path().join("p.toml"));
        assert_eq!(output.status.code(), Some(1));
        let expected = "node `calc`: tool `add`: the files of folder `data` total more than \
                        52428800 bytes (50 MiB)";
        assert!(stderr(&output).contains(expected), "{}", stderr(&output));
    }

    #[test]
    fn folder_at_limit_loads() {
        let dir = project("folders = [\"data\"]");
        sparse_files(dir.path(), &[FOLDER_LIMIT - 1, 1]);
        let output = validate(&dir.path().join("p.toml"));
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    }
}
