//! WASM tools (spec 07). Tests that run a tool need the `wasm-tools` feature
//! and are in the module `with_feature`; the others run in every build. None
//! of them call an LLM.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output};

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

    use dag_agent::config::{ConfigError, Dag};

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
