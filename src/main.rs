//! CLI entry point for dag-agent, a deterministic multi-agent DAG runtime.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{ensure, Context};
use chrono::Utc;
use clap::{Parser, Subcommand};
use serde::Deserialize;
use similar::TextDiff;

use dag_agent::config::{Dag, NodeSpec};
use dag_agent::engine::{self, NodeOutput};
use dag_agent::nodes::RigNodeExecutor;
use dag_agent::planner::Planner;
use dag_agent::replay::{CachedExecutor, ResponseCache};
use dag_agent::state::RunContext;
use dag_agent::ui::{self, UiOptions};

const API_KEY_VAR: &str = "FREELLMAPI_API_KEY";

/// Runs a pipeline of LLM agents described by a TOML file.
#[derive(Debug, Parser)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Path to pipeline TOML
    #[arg(long, required_unless_present = "diff")]
    config: Option<PathBuf>,

    /// Path to a UTF-8 text document given to the nodes without inputs
    #[arg(long)]
    input: Option<PathBuf>,

    /// Check the pipeline and print its execution plan without running it
    #[arg(long, conflicts_with_all = ["input", "ui", "replay", "verbose", "cache"])]
    validate: bool,

    /// Compare the responses in two cache files; exits with 1 if they differ
    #[arg(
        long,
        num_args = 2,
        value_names = ["FILE1", "FILE2"],
        conflicts_with_all = ["config", "input", "validate", "ui", "replay", "verbose", "cache"]
    )]
    diff: Option<Vec<PathBuf>>,

    /// Open the interactive terminal UI instead of running once
    #[arg(long, conflicts_with_all = ["replay", "verbose"])]
    ui: bool,

    /// Use response cache (offline re-run)
    #[arg(long)]
    replay: bool,

    /// Print each node's input/output to stderr
    #[arg(long)]
    verbose: bool,

    /// Path to cache file (default: runs/run_<UTC timestamp>.jsonl)
    #[arg(long)]
    cache: Option<PathBuf>,

    /// Randomness seed (not used by any node yet)
    #[arg(long, default_value = "42")]
    seed: u64,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Generate a pipeline from a goal written in natural language
    Plan {
        /// What the pipeline should achieve
        goal: String,

        /// Where to save the generated TOML; an existing file is overwritten
        #[arg(long, default_value = "generated.toml")]
        output: PathBuf,

        /// Generate and validate the pipeline without saving it
        #[arg(long)]
        dry_run: bool,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    let cli = Cli::parse();
    if let Some(Command::Plan {
        goal,
        output,
        dry_run,
    }) = cli.command
    {
        plan(&goal, (!dry_run).then_some(output.as_path())).await?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some([old, new]) = cli.diff.as_deref() {
        let (old, new) = (read_responses(old)?, read_responses(new)?);
        let differs = write_diff(&mut io::stdout().lock(), &old, &new)
            .context("could not write to stdout")?;
        return Ok(ExitCode::from(u8::from(differs)));
    }

    let config = cli.config.context("--config is required")?;
    let context = RunContext {
        document: cli.input.as_deref().map(read_document).transpose()?,
    };
    let cache_path = cli.cache.unwrap_or_else(|| default_cache_path("run"));
    if cli.ui {
        ui::run(UiOptions {
            config,
            cache: cache_path,
            context,
        })
        .context("terminal UI failed")?;
        return Ok(ExitCode::SUCCESS);
    }

    let dag = Dag::from_toml(&config).context("could not load the pipeline")?;
    let layers = engine::topological_sort(&dag.nodes).context("could not order the pipeline")?;
    if cli.validate {
        write_plan(&mut io::stdout().lock(), &layers).context("could not write to stdout")?;
        return Ok(ExitCode::SUCCESS);
    }

    check_run_mode(cli.replay, &cache_path)?;
    if cli.verbose {
        eprintln!("seed: {}", cli.seed);
        eprintln!("cache: {}", cache_path.display());
    }

    // Live runs also go through the cache: that is what records the responses
    // a later `--replay` reads.
    let executor = CachedExecutor::new(
        Box::new(RigNodeExecutor::new()),
        ResponseCache::new(cache_path),
    );
    let outputs = engine::execute(&layers, &executor, &context)
        .await
        .context("pipeline run failed")?;

    if cli.verbose {
        write_trace(&mut io::stderr().lock(), &dag.nodes, &outputs, &context)
            .context("could not write to stderr")?;
    }
    write_final_outputs(&mut io::stdout().lock(), &dag.nodes, &outputs)
        .context("could not write to stdout")?;
    Ok(ExitCode::SUCCESS)
}

/// Reads the source document passed with `--input`.
fn read_document(path: &Path) -> anyhow::Result<String> {
    fs::read_to_string(path)
        .with_context(|| format!("could not read input document `{}`", path.display()))
}

/// Generates a pipeline for `goal`, prints it and saves it to `output`.
///
/// Without an `output`, this is a dry run: no file is written, so the LLM
/// response is not recorded in a cache file either.
async fn plan(goal: &str, output: Option<&Path>) -> anyhow::Result<()> {
    let cache_path = default_cache_path("plan");
    check_run_mode(false, &cache_path)?;
    let llm = Box::new(RigNodeExecutor::new());
    let planner = Planner::new(if output.is_some() {
        Box::new(CachedExecutor::new(
            llm,
            ResponseCache::new(cache_path.clone()),
        ))
    } else {
        llm
    });

    let toml = planner
        .generate_dag(goal)
        .await
        .context("could not generate a pipeline")?;
    Planner::validate(&toml).with_context(|| {
        let message = "the generated pipeline is invalid";
        if output.is_some() {
            format!("{message} (see the response in `{}`)", cache_path.display())
        } else {
            message.to_owned()
        }
    })?;

    let mut stdout = io::stdout().lock();
    write!(stdout, "{toml}").context("could not write to stdout")?;
    if let Some(path) = output {
        if path.exists() {
            eprintln!("overwriting existing file: {}", path.display());
        }
        fs::write(path, &toml)
            .with_context(|| format!("could not save the pipeline to `{}`", path.display()))?;
        let path = path.display();
        writeln!(
            stdout,
            "✓ Saved to {path}. Run with: dag-agent --config {path}"
        )
        .context("could not write to stdout")?;
    }
    Ok(())
}

/// Writes the nodes of each layer, followed by a summary.
fn write_plan(writer: &mut impl Write, layers: &[Vec<&NodeSpec>]) -> io::Result<()> {
    for (i, layer) in layers.iter().enumerate() {
        let ids: Vec<&str> = layer.iter().map(|node| node.id.as_str()).collect();
        writeln!(writer, "Layer {}: {}", i + 1, ids.join(", "))?;
    }
    let widest = layers.iter().map(Vec::len).max().unwrap_or(0);
    let noun = if widest == 1 { "node" } else { "nodes" };
    writeln!(writer, "Parallelism: max {widest} {noun} per layer")?;
    let total: usize = layers.iter().map(Vec::len).sum();
    writeln!(writer, "Total nodes: {total}")
}

/// The fields of a cache file line that `--diff` compares.
#[derive(Debug, Deserialize)]
struct Response {
    key: String,
    node_id: String,
    response: String,
}

/// Reads the responses in a cache file, in order of each key's first line.
///
/// If a key occurs more than once, the last line wins, as in `ResponseCache`.
/// Unlike there, a malformed line is an error: skipping it could make files
/// that differ look identical.
fn read_responses(path: &Path) -> anyhow::Result<Vec<Response>> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("could not read cache file `{}`", path.display()))?;
    let mut responses: Vec<Response> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let response: Response = serde_json::from_str(line)
            .with_context(|| format!("invalid cache entry at {}:{}", path.display(), i + 1))?;
        if let Some(&position) = positions.get(&response.key) {
            responses[position] = response;
        } else {
            positions.insert(response.key.clone(), responses.len());
            responses.push(response);
        }
    }
    Ok(responses)
}

/// Writes the differences between two runs and returns whether there are any.
///
/// Changed and removed entries come first, in the order of `old`, followed by
/// added entries in the order of `new`.
fn write_diff(writer: &mut impl Write, old: &[Response], new: &[Response]) -> io::Result<bool> {
    let old_keys: HashSet<&str> = old.iter().map(|entry| entry.key.as_str()).collect();
    let new_by_key: HashMap<&str, &Response> = new
        .iter()
        .map(|entry| (entry.key.as_str(), entry))
        .collect();
    let mut differs = false;

    for before in old {
        let Some(after) = new_by_key.get(before.key.as_str()) else {
            writeln!(writer, "  removed: {}", before.node_id)?;
            differs = true;
            continue;
        };
        if before.response != after.response {
            let diff = TextDiff::from_lines(&before.response, &after.response);
            let old_header = format!("{} (run 1)", before.node_id);
            let new_header = format!("{} (run 2)", after.node_id);
            write!(
                writer,
                "{}",
                diff.unified_diff().header(&old_header, &new_header)
            )?;
            differs = true;
        }
    }
    for entry in new {
        if !old_keys.contains(entry.key.as_str()) {
            writeln!(writer, "+ added: {}", entry.node_id)?;
            differs = true;
        }
    }
    Ok(differs)
}

/// Returns `runs/<kind>_<UTC timestamp>.jsonl`.
fn default_cache_path(kind: &str) -> PathBuf {
    let timestamp = Utc::now().format("%Y%m%dT%H%M%S%3fZ");
    PathBuf::from(format!("runs/{kind}_{timestamp}.jsonl"))
}

/// Checks that the cache file and API key suit the requested kind of run.
///
/// A live run must not start from an existing cache file, since it would
/// silently return old responses. A replay needs no API key if its cache file
/// exists; should a response be missing from it, the node reports the key.
fn check_run_mode(replay: bool, cache_path: &Path) -> anyhow::Result<()> {
    let cache_exists = cache_path
        .try_exists()
        .with_context(|| format!("could not access cache file `{}`", cache_path.display()))?;
    if replay && cache_exists {
        return Ok(());
    }
    ensure!(
        !cache_exists,
        "cache file `{}` already exists. Pass --replay to reuse it, or choose another --cache path.",
        cache_path.display()
    );
    if replay {
        eprintln!(
            "warning: no cache file at `{}`, so nodes will make live LLM calls",
            cache_path.display()
        );
    }
    ensure!(
        env::var_os(API_KEY_VAR).is_some_and(|key| !key.is_empty()),
        "{API_KEY_VAR} not set. Export it to run live LLM calls."
    );
    Ok(())
}

/// Writes the ID, inputs and output of every node in execution order.
fn write_trace(
    writer: &mut impl Write,
    nodes: &[NodeSpec],
    outputs: &[NodeOutput],
    context: &RunContext,
) -> io::Result<()> {
    for NodeOutput { node_id, output } in outputs {
        writeln!(writer, "=== node: {node_id} ===")?;
        let spec = nodes.iter().find(|node| node.id == *node_id);
        let inputs = spec.map_or(&[][..], |node| &node.inputs);
        if inputs.is_empty() {
            let input = context
                .document
                .as_ref()
                .map_or("(none)", |_| "(source document)");
            writeln!(writer, "--- input: {input} ---")?;
        }
        for id in inputs {
            writeln!(writer, "--- input: {id} ---")?;
            if let Some(input) = outputs.iter().find(|output| output.node_id == *id) {
                writeln!(writer, "{}", input.output)?;
            }
        }
        writeln!(writer, "--- output ---\n{output}\n")?;
    }
    Ok(())
}

/// Writes the outputs of the nodes that no other node consumes.
///
/// A single output is written as is; several are each preceded by a heading.
fn write_final_outputs(
    writer: &mut impl Write,
    nodes: &[NodeSpec],
    outputs: &[NodeOutput],
) -> io::Result<()> {
    let consumed: HashSet<&str> = nodes
        .iter()
        .flat_map(|node| node.inputs.iter().map(String::as_str))
        .collect();
    let finals: Vec<&NodeOutput> = outputs
        .iter()
        .filter(|output| !consumed.contains(output.node_id.as_str()))
        .collect();
    for NodeOutput { node_id, output } in &finals {
        if finals.len() > 1 {
            writeln!(writer, "=== {node_id} ===")?;
        }
        writeln!(writer, "{output}")?;
    }
    Ok(())
}
