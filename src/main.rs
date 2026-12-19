//! CLI entry point for dag-agent, a deterministic multi-agent DAG runtime.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::{ensure, Context};
use chrono::Utc;
use clap::{Parser, Subcommand};

use dag_agent::config::{Dag, NodeSpec};
use dag_agent::engine::{self, NodeOutput};
use dag_agent::nodes::{
    FailoverEvent, KeyLookup, Provider, ProviderSet, RetryEvent, RetryObserver, RigNodeExecutor,
    API_KEY_VAR, LEGACY_API_KEY_VAR,
};
use dag_agent::planner::Planner;
use dag_agent::replay::{CachedExecutor, ResponseCache};
use dag_agent::state::RunContext;
use dag_agent::ui::{self, UiOptions};

mod diff;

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
        conflicts_with_all = ["config", "input", "validate", "ui", "replay", "verbose", "cache", "strict"]
    )]
    diff: Option<Vec<PathBuf>>,

    /// Open the interactive terminal UI instead of running once
    #[arg(long, conflicts_with_all = ["replay", "verbose"])]
    ui: bool,

    /// Use response cache (offline re-run)
    #[arg(long)]
    replay: bool,

    /// Exit with 3 if any node was served by a fallback provider
    #[arg(long, conflicts_with_all = ["validate", "ui"])]
    strict: bool,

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
        // Both files are read before anything is printed, so a refused or
        // malformed file prints nothing on stdout.
        let (old_run, new_run) = (diff::read_run(old)?, diff::read_run(new)?);
        diff::write_notes(
            &mut io::stderr().lock(),
            &[(old, &old_run), (new, &new_run)],
        )
        .context("could not write to stderr")?;
        let differs = diff::write_diff(&mut io::stdout().lock(), &old_run, &new_run)
            .context("could not write to stdout")?;
        return Ok(ExitCode::from(u8::from(differs)));
    }

    let config = cli.config.context("--config is required")?;
    let context = RunContext {
        document: cli.input.as_deref().map(read_document).transpose()?,
    };
    let cache_path = cli.cache.unwrap_or_else(|| default_cache_path("run"));
    // Loaded before the UI takes over the terminal, so a bad file and the
    // deprecation warning stay visible.
    let dag = Dag::from_toml(&config).context("could not load the pipeline")?;
    let providers = ProviderSet::from_env(&dag).context("invalid provider settings")?;
    if cli.ui {
        // `DAG_AGENT_BASE_URL` is checked before the UI takes over the
        // terminal; the TOML's own `base_url` was checked when it loaded.
        providers.check().context("invalid provider settings")?;
        warn_legacy_key(&providers);
        ui::run(UiOptions {
            config,
            cache: cache_path,
            context,
        })
        .context("terminal UI failed")?;
        return Ok(ExitCode::SUCCESS);
    }

    let layers = engine::topological_sort(&dag.nodes).context("could not order the pipeline")?;
    if cli.validate {
        write_plan(&mut io::stdout().lock(), &layers).context("could not write to stdout")?;
        return Ok(ExitCode::SUCCESS);
    }

    warn_legacy_key(&providers);
    check_run_mode(cli.replay, &cache_path, &providers)?;
    if cli.verbose {
        eprintln!("seed: {}", cli.seed);
        eprintln!("cache: {}", cache_path.display());
    }

    let events = Arc::new(StderrEvents {
        verbose: cli.verbose,
        failovers: AtomicUsize::new(0),
    });
    let llm = RigNodeExecutor::with_providers(providers)
        .with_retry_observer(Arc::clone(&events) as Arc<dyn RetryObserver>);
    // Live runs also go through the cache: that is what records the responses
    // a later `--replay` reads.
    let executor = CachedExecutor::new(Box::new(llm), ResponseCache::new(cache_path));
    let outputs = engine::execute(&layers, &executor, &context)
        .await
        .context("pipeline run failed")?;

    if cli.verbose {
        write_trace(&mut io::stderr().lock(), &dag.nodes, &outputs, &context)
            .context("could not write to stderr")?;
    }
    write_final_outputs(&mut io::stdout().lock(), &dag.nodes, &outputs)
        .context("could not write to stdout")?;
    // The run has gone to the end, so the cache holds every answer.
    let failovers = events.failovers.load(Ordering::Relaxed);
    if cli.strict && failovers > 0 {
        let nodes = if failovers == 1 {
            "1 node was".to_owned()
        } else {
            format!("{failovers} nodes were")
        };
        eprintln!("error: --strict: {nodes} served by a fallback provider");
        return Ok(ExitCode::from(STRICT_EXIT_CODE));
    }
    Ok(ExitCode::SUCCESS)
}

/// Exit code of a run that `--strict` fails because a fallback provider
/// served a node; 1 is an error or `--diff` finding differences, 2 a usage
/// error.
const STRICT_EXIT_CODE: u8 = 3;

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
    // A goal has no pipeline file, so only `DAG_AGENT_BASE_URL` can move it.
    let providers = ProviderSet::from(Provider::from_env(None));
    warn_legacy_key(&providers);
    check_run_mode(false, &cache_path, &providers)?;
    let llm = Box::new(RigNodeExecutor::with_providers(providers));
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

/// Returns `runs/<kind>_<UTC timestamp>.jsonl`.
fn default_cache_path(kind: &str) -> PathBuf {
    let timestamp = Utc::now().format("%Y%m%dT%H%M%S%3fZ");
    PathBuf::from(format!("runs/{kind}_{timestamp}.jsonl"))
}

/// Prints one line per retry to stderr as it happens, under `--verbose`,
/// and one warning per node a fallback provider served, always.
struct StderrEvents {
    verbose: bool,
    /// Nodes served by a fallback provider so far, for `--strict`.
    failovers: AtomicUsize,
}

impl RetryObserver for StderrEvents {
    fn on_retry(&self, event: &RetryEvent) {
        if self.verbose {
            eprintln!("{event}");
        }
    }

    fn on_failover(&self, event: &FailoverEvent) {
        self.failovers.fetch_add(1, Ordering::Relaxed);
        eprintln!("{event}");
    }
}

/// Prints a deprecation warning, at most once, if any provider's API key
/// comes from the old variable.
///
/// Called once per run by `main`; the library itself never prints.
fn warn_legacy_key(providers: &ProviderSet) {
    let legacy = providers
        .iter()
        .any(|provider| provider.lookup_key(&|name| std::env::var(name)) == KeyLookup::Legacy);
    if legacy {
        eprintln!("warning: {LEGACY_API_KEY_VAR} is deprecated; set {API_KEY_VAR} instead");
    }
}

/// Checks that the cache file and API key suit the requested kind of run.
///
/// A live run must not start from an existing cache file, since it would
/// silently return old responses. A replay needs no API key and no valid
/// endpoint if its cache file exists; should a response be missing from it,
/// the node reports the problem.
fn check_run_mode(replay: bool, cache_path: &Path, providers: &ProviderSet) -> anyhow::Result<()> {
    let cache_exists = cache_path
        .try_exists()
        .with_context(|| format!("could not access cache file `{}`", cache_path.display()))?;
    if replay && cache_exists {
        return Ok(());
    }
    // Like the key, the endpoint matters only once a live call may be made.
    // `DAG_AGENT_BASE_URL` is checked here, before any node runs; the TOML's
    // own `base_url` was checked when the pipeline loaded.
    providers.check().context("invalid provider settings")?;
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
    // Every defined provider, not only those some node lists: any of them
    // may be reached once a node fails over.
    for provider in providers.iter() {
        if let KeyLookup::Missing { name, .. } = provider.lookup_key(&|name| std::env::var(name)) {
            if providers.len() > 1 {
                anyhow::bail!(
                    "{name} not set (provider `{}`). Export it to run live LLM calls.",
                    provider.name()
                );
            }
            anyhow::bail!("{name} not set. Export it to run live LLM calls.");
        }
    }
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
