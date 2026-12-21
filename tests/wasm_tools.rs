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
    use std::sync::LazyLock;
    use std::time::{Duration, Instant, SystemTime};

    use dag_agent::config::{ConfigError, ToolSpec};
    use dag_agent::engine::{NodeError, ToolResult};
    use dag_agent::nodes::WasmTools;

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

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tools");

    /// Tool settings that never run out of fuel in a test.
    const ENDLESS_FUEL: u64 = 1_000_000_000_000_000;

    /// A folder with the probe tool and a pipeline whose node `calc` has it
    /// as its tool `probe`, with `extra` lines in the tool's table.
    fn probe_project(extra: &str) -> tempfile::TempDir {
        let dir = project(extra);
        let probe = Path::new(FIXTURES).join("probe.wasm");
        fs::copy(probe, dir.path().join("probe.wasm")).unwrap();
        let toml = pipeline(extra)
            .replace("\"add\"", "\"probe\"")
            .replace("add.wasm", "probe.wasm");
        fs::write(dir.path().join("p.toml"), toml).unwrap();
        dir
    }

    /// The tool of the pipeline in `dir`, with its files read.
    fn tool_of(dir: &Path) -> ToolSpec {
        let mut dag = Dag::from_toml(dir.join("p.toml")).unwrap();
        dag.nodes.remove(0).agent.tools.remove(0)
    }

    /// Shared by the tests, since compiling the probe takes over a second in
    /// a debug build.
    static TOOLS: LazyLock<WasmTools> = LazyLock::new(WasmTools::new);

    /// Calls the probe of the project in `dir` with `input`.
    async fn probe(dir: &Path, input: &str) -> Result<ToolResult, NodeError> {
        TOOLS.call(&tool_of(dir), input).await
    }

    /// The error text the tool itself returned.
    async fn probe_err(dir: &Path, input: &str) -> String {
        match probe(dir, input).await {
            Ok(ToolResult::Err(text)) => text,
            other => panic!("`{input}`: {other:?}"),
        }
    }

    /// The text the tool returned.
    async fn probe_ok(dir: &Path, input: &str) -> String {
        match probe(dir, input).await {
            Ok(ToolResult::Ok(text)) => text,
            other => panic!("`{input}`: {other:?}"),
        }
    }

    #[tokio::test]
    async fn runaway_tool_is_stopped() {
        let dir = probe_project("");
        probe_ok(dir.path(), "echo").await;
        let started = Instant::now();
        assert_eq!(
            probe(dir.path(), "loop").await,
            Err(NodeError::BudgetExhausted(
                "tool `probe` exceeded its fuel limit of 5000000000".into()
            ))
        );
        // Fuel, which is the same everywhere, ends it before the clock does.
        assert!(started.elapsed() < Duration::from_secs(4), "{started:?}");
    }

    #[tokio::test]
    async fn memory_limit_is_enforced() {
        let dir = probe_project("");
        assert_eq!(probe_ok(dir.path(), "grow 32").await, "32");
        assert_eq!(
            probe(dir.path(), "grow 100").await,
            Err(NodeError::BudgetExhausted(
                "tool `probe` exceeded its memory limit of 64 MiB".into()
            ))
        );
    }

    #[tokio::test]
    async fn wall_clock_limit_is_enforced() {
        let dir = probe_project(&format!("limits = {{ fuel = {ENDLESS_FUEL} }}"));
        let (tools, tool) = (&*TOOLS, tool_of(dir.path()));
        // Compiled first: only the call itself is timed.
        tools.call(&tool, "echo").await.unwrap();
        let started = Instant::now();
        let result = tools.call(&tool, "loop").await;
        let elapsed = started.elapsed();
        assert_eq!(
            result,
            Err(NodeError::Timeout(
                "tool `probe` exceeded its time limit of 2000 ms".into()
            ))
        );
        let (low, high) = (Duration::from_millis(1800), Duration::from_millis(2200));
        assert!((low..=high).contains(&elapsed), "{elapsed:?}");
    }

    #[tokio::test]
    async fn limits_can_be_overridden_per_tool() {
        let dir = probe_project("limits = { memory_mib = 128 }");
        assert_eq!(probe_ok(dir.path(), "grow 100").await, "100");
        let dir = probe_project("limits = { fuel = 10 }");
        assert_eq!(
            probe(dir.path(), "echo").await,
            Err(NodeError::BudgetExhausted(
                "tool `probe` exceeded its fuel limit of 10".into()
            ))
        );
    }

    /// All calls share one engine, so a stop must reach only its own call.
    #[tokio::test]
    async fn stopping_one_call_leaves_the_others() {
        let tools = WasmTools::new();
        let limits =
            |timeout| format!("limits = {{ fuel = {ENDLESS_FUEL}, timeout_ms = {timeout} }}");
        let (short, long) = (probe_project(&limits(100)), probe_project(&limits(700)));
        let (short, long) = (tool_of(short.path()), tool_of(long.path()));
        tools.call(&short, "echo").await.unwrap();
        let started = Instant::now();
        let (first, second) = tokio::join!(tools.call(&short, "loop"), async {
            let result = tools.call(&long, "loop").await;
            (result, started.elapsed())
        });
        let timeout = |ms| {
            Err(NodeError::Timeout(format!(
                "tool `probe` exceeded its time limit of {ms} ms"
            )))
        };
        assert_eq!(first, timeout(100));
        assert_eq!(second.0, timeout(700));
        assert!(second.1 >= Duration::from_millis(700), "{:?}", second.1);
        assert_eq!(tools.calls(), 3);
    }

    #[tokio::test]
    async fn sandbox_denies_host_access() {
        let dir = probe_project("");
        // Opening a file is an error the tool sees; there is no folder at all.
        for input in ["read /etc/passwd", "read p.toml", "list .", "write x"] {
            probe_err(dir.path(), input).await;
        }
        // The others stop the tool and name what it called.
        for (input, denied) in [
            ("clock", "wasi:clocks/wall-clock@"),
            ("instant", "wasi:clocks/monotonic-clock@"),
            ("sleep", "wasi:clocks/monotonic-clock@"),
            ("random", "wasi:random/random@"),
            ("default-map a", "wasi:random/"),
            ("socket", "wasi:sockets/"),
            ("resolve", "wasi:sockets/"),
        ] {
            match probe(dir.path(), input).await {
                Err(NodeError::ValidationError(message)) => assert!(
                    message.starts_with(&format!("tool `probe` failed: access denied: {denied}")),
                    "`{input}`: {message}"
                ),
                other => panic!("`{input}`: {other:?}"),
            }
        }
        let host = probe_ok(dir.path(), "host").await;
        assert_eq!(host, "args 0, vars 0, stdin 0");
        assert_eq!(probe_ok(dir.path(), "print").await, "printed");
    }

    #[tokio::test]
    async fn granted_folder_is_read_only() {
        let dir = probe_project("folders = [\"data/prices\"]");
        let data = dir.path().join("data/prices");
        fs::create_dir_all(data.join("empty")).unwrap();
        fs::write(data.join("a.txt"), "one").unwrap();
        let before = File::open(data.join("a.txt")).unwrap().metadata().unwrap();
        assert_eq!(probe_ok(dir.path(), "read data/prices/a.txt").await, "one");
        for input in [
            "write data/prices/a.txt",
            "write data/prices/new",
            "append data/prices/a.txt",
            "mkdir data/prices/new",
            "rmdir data/prices/empty",
            "remove data/prices/a.txt",
            "rename data/prices/a.txt data/prices/b.txt",
            "link data/prices/a.txt data/prices/b.txt",
            "symlink a.txt b.txt",
            "touch data/prices/a.txt",
        ] {
            probe_err(dir.path(), input).await;
        }
        let mut names: Vec<_> = fs::read_dir(&data)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["a.txt", "empty"]);
        assert_eq!(fs::read_to_string(data.join("a.txt")).unwrap(), "one");
        let after = File::open(data.join("a.txt")).unwrap().metadata().unwrap();
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn granted_folder_does_not_leak() {
        use std::os::unix::fs::symlink;
        let dir = probe_project("folders = [\"data\"]");
        let data = dir.path().join("data");
        fs::create_dir(&data).unwrap();
        fs::write(data.join("a.txt"), "one").unwrap();
        fs::write(dir.path().join("secret"), "secret").unwrap();
        symlink("a.txt", data.join("inside")).unwrap();
        symlink("../secret", data.join("outside")).unwrap();
        symlink(dir.path().join("secret"), data.join("absolute")).unwrap();
        symlink("..", data.join("parent")).unwrap();

        assert_eq!(probe_ok(dir.path(), "read data/inside").await, "one");
        for path in [
            "data/../secret",
            "data/outside",
            "data/absolute",
            "data/parent/secret",
            "secret",
            "/etc/passwd",
        ] {
            probe_err(dir.path(), &format!("read {path}")).await;
        }
        probe_err(dir.path(), "list data/parent").await;
    }

    /// What the folder hash does not cover is hidden from the tool.
    #[tokio::test]
    async fn file_times_and_order_are_hidden() {
        let dir = probe_project("folders = [\"data\"]");
        let data = dir.path().join("data");
        fs::create_dir_all(data.join("sub")).unwrap();
        let mut names: Vec<String> = (0..40).map(|i| format!("f{}", i * 7 % 40)).collect();
        for name in &names {
            fs::write(data.join(name), name).unwrap();
        }
        names.push("sub".into());
        names.sort();
        assert_eq!(probe_ok(dir.path(), "list data").await, names.join(" "));
        assert_eq!(
            probe_ok(dir.path(), "stat f10").await,
            "links 1 size 3 times 0"
        );
        assert_eq!(
            probe_ok(dir.path(), "stat sub").await,
            "links 1 size 0 times 0"
        );
        assert_eq!(probe_ok(dir.path(), "stat").await, "links 1 size 0 times 0");
        // Numbered in the order they are first asked about.
        assert_eq!(
            probe_ok(dir.path(), "identity f9 f1 f9").await,
            "1:1 2:2 1:1"
        );
    }

    #[tokio::test]
    async fn fixed_seed_hashmap_works() {
        let dir = probe_project("");
        assert_eq!(probe_ok(dir.path(), "fixed-map a b a").await, "2");
        let error = probe(dir.path(), "default-map a b a").await.unwrap_err();
        assert!(error.to_string().contains("wasi:random/"), "{error}");
    }

    #[tokio::test]
    async fn broken_tool_fails_with_its_cause() {
        let dir = probe_project("");
        for (input, cause) in [
            (
                "panic",
                "wasm trap: wasm `unreachable` instruction executed",
            ),
            ("exit", "it exited with code 3"),
        ] {
            assert_eq!(
                probe(dir.path(), input).await,
                Err(NodeError::ValidationError(format!(
                    "tool `probe` failed: {cause}"
                ))),
                "{input}"
            );
        }
        // The next call starts afresh.
        assert_eq!(probe_ok(dir.path(), "echo a b").await, "a b");
        assert_eq!(probe_err(dir.path(), "fail no luck").await, "no luck");
    }
}
