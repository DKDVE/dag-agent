//! CLI entry point for dag-agent, a deterministic multi-agent DAG runtime.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::{ensure, Context};
use async_trait::async_trait;
use chrono::Utc;
#[cfg(not(feature = "tui"))]
use clap::error::ErrorKind;
#[cfg(not(feature = "tui"))]
use clap::CommandFactory;
use clap::{Args, Parser, Subcommand};
use sha2::{Digest, Sha256};

use dag_agent::config::{Dag, NodeSpec};
use dag_agent::engine::{self, NodeError, NodeExecutor, NodeOutput, NodeResponse};
use dag_agent::nodes::{
    FailoverEvent, KeyLookup, Provider, ProviderSet, RetryEvent, RetryObserver, RigNodeExecutor,
    API_KEY_VAR, LEGACY_API_KEY_VAR,
};
use dag_agent::planner::{
    InvalidAttempt, PlanError, PlanRequest, Planner, RefineInput, DEFAULT_MAX_REPAIRS, MAX_NODES,
    MAX_REPAIRS,
};
use dag_agent::replay::{CachedExecutor, ResponseCache};
use dag_agent::state::RunContext;
#[cfg(feature = "tui")]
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
    #[cfg_attr(not(feature = "tui"), arg(hide = true))]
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
    Plan(PlanArgs),
}

/// Arguments of `dag-agent plan`.
#[derive(Debug, Args)]
struct PlanArgs {
    /// What the pipeline should achieve; with `--refine`, how to change it
    goal: String,

    /// Change this pipeline file as the goal says, instead of starting over;
    /// the file itself is only overwritten if --output names it
    #[arg(long, value_name = "FILE")]
    refine: Option<PathBuf>,

    /// Where to save the generated TOML (default: generated.toml); an
    /// existing file is overwritten
    #[arg(long)]
    output: Option<PathBuf>,

    /// Generate and validate the pipeline without saving it; the session
    /// is still recorded in its cache file
    #[arg(long)]
    dry_run: bool,

    /// Times an invalid answer is sent back to the model to be repaired
    #[arg(
        long,
        value_parser = clap::value_parser!(u8).range(0..=i64::from(MAX_REPAIRS)),
        default_value_t = DEFAULT_MAX_REPAIRS
    )]
    max_repairs: u8,

    /// Path to the session's cache file (default: runs/plan_<hash of the
    /// goal, or of the --refine file and the instruction>.jsonl); running
    /// the same command again replays it
    #[arg(long)]
    cache: Option<PathBuf>,
}

/// Exits with a usage error (code 2) if `--ui` was given to a binary built
/// without the `tui` feature.
#[cfg(not(feature = "tui"))]
fn reject_ui_without_tui(cli: &Cli) {
    if cli.ui {
        Cli::command()
            .error(
                ErrorKind::InvalidValue,
                "--ui needs the `tui` feature; this binary was built without it \
                 (rebuild with default features)",
            )
            .exit();
    }
}

/// Where `plan` saves the pipeline when `--output` is not given.
const DEFAULT_PLAN_OUTPUT: &str = "generated.toml";

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    let cli = Cli::parse();
    #[cfg(not(feature = "tui"))]
    reject_ui_without_tui(&cli);
    if let Some(Command::Plan(args)) = cli.command {
        plan(args).await?;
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
    #[cfg(feature = "tui")]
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

/// Generates a pipeline, prints it and, unless `--dry-run`, saves it.
///
/// Every attempt goes through the session's cache file, so running the same
/// command again replays the session without an API key.
async fn plan(args: PlanArgs) -> anyhow::Result<()> {
    let PlanArgs {
        goal,
        refine,
        output,
        dry_run,
        max_repairs,
        cache,
    } = args;
    let input = match &refine {
        Some(path) => Some(load_refine_input(path, output.is_some() || dry_run)?),
        None => None,
    };
    let cache_path = cache.unwrap_or_else(|| match &input {
        Some(input) => plan_cache_path(&[input.text().as_bytes(), goal.as_bytes()]),
        None => plan_cache_path(&[goal.as_bytes()]),
    });
    let providers = match &input {
        // Where a run of the file would send its default provider's calls,
        // `DAG_AGENT_BASE_URL` included. The planner never fails over.
        Some(input) => ProviderSet::from(
            ProviderSet::from_env(input.dag())
                .context("invalid provider settings")?
                .into_default(),
        ),
        // A goal has no pipeline file, so only `DAG_AGENT_BASE_URL` can move it.
        None => ProviderSet::from(Provider::from_env(None)),
    };
    // Read before `ResponseCache::new` creates `runs/`.
    let recorded = cache_path
        .try_exists()
        .with_context(|| format!("could not access cache file `{}`", cache_path.display()))?;
    warn_legacy_key(&providers);
    if !recorded {
        check_run_mode(false, &cache_path, &providers)?;
    }
    let shown = cache_path.display().to_string();
    let llm: Box<dyn NodeExecutor> = Box::new(RigNodeExecutor::with_providers(providers));
    // A recorded session answers from its file; each attempt it lacks is a
    // live call, which is announced.
    let llm = if recorded {
        Box::new(WarnOnLive {
            inner: llm,
            warning: format!(
                "warning: cache file `{shown}` has no response for this attempt, so it makes a live LLM call"
            ),
        })
    } else {
        llm
    };
    let planner = Planner::new(Box::new(CachedExecutor::new(
        llm,
        ResponseCache::new(cache_path),
    )));

    let request = match &input {
        Some(input) => PlanRequest::Refine {
            input,
            instruction: &goal,
        },
        None => PlanRequest::Goal(&goal),
    };
    let mut report = |attempt: &InvalidAttempt<'_>| {
        eprintln!(
            "attempt {} failed validation: {}",
            attempt.attempt,
            first_line(&attempt.feedback())
        );
    };
    let plan = match planner.plan(&request, max_repairs, &mut report).await {
        Ok(plan) => plan,
        Err(error @ PlanError::Invalid { .. }) => {
            return Err(anyhow::Error::new(error).context(format!("see the responses in `{shown}`")))
        }
        Err(error) => {
            return Err(anyhow::Error::new(error).context("could not generate a pipeline"))
        }
    };

    let mut stdout = io::stdout().lock();
    write!(stdout, "{}", plan.toml).context("could not write to stdout")?;
    if dry_run {
        return Ok(());
    }
    let path = output.unwrap_or_else(|| PathBuf::from(DEFAULT_PLAN_OUTPUT));
    if path.exists() {
        eprintln!("overwriting existing file: {}", path.display());
    }
    fs::write(&path, &plan.toml)
        .with_context(|| format!("could not save the pipeline to `{}`", path.display()))?;
    let path = path.display();
    writeln!(
        stdout,
        "✓ Saved to {path}. Run with: dag-agent --config {path}"
    )
    .context("could not write to stdout")?;
    Ok(())
}

/// Loads the pipeline file that `plan --refine` changes.
///
/// Warns if it has more nodes than a refined pipeline may have. Unless
/// `output_chosen` (`--output` or `--dry-run` was given), refuses a file
/// that the default output would overwrite.
fn load_refine_input(path: &Path, output_chosen: bool) -> anyhow::Result<RefineInput> {
    let input = RefineInput::load(path)
        .with_context(|| format!("could not load the pipeline to refine `{}`", path.display()))?;
    if input.node_count() > MAX_NODES {
        eprintln!(
            "warning: `{}` has {} nodes; a refined pipeline may have at most {MAX_NODES}, so the instruction must remove some",
            path.display(),
            input.node_count()
        );
    }
    // A path that cannot be canonicalized, such as a default output that
    // does not exist yet, is not the input.
    let same_file = match (
        fs::canonicalize(path),
        fs::canonicalize(DEFAULT_PLAN_OUTPUT),
    ) {
        (Ok(input), Ok(output)) => input == output,
        _ => false,
    };
    ensure!(
        output_chosen || !same_file,
        "`{DEFAULT_PLAN_OUTPUT}` is the default output; pass --output to choose where the refined pipeline goes (--output {DEFAULT_PLAN_OUTPUT} overwrites it)"
    );
    Ok(input)
}

/// Returns `runs/plan_<h>.jsonl`, where `<h>` is the first 12 hex
/// characters of the SHA-256 of `parts`, one after the other.
fn plan_cache_path(parts: &[&[u8]]) -> PathBuf {
    let digest = parts
        .iter()
        .fold(Sha256::new(), |hasher, part| hasher.chain_update(part))
        .finalize();
    let hash: String = digest
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    PathBuf::from(format!("runs/plan_{hash}.jsonl"))
}

/// The first line of `text`.
fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

/// Prints a warning before each call it passes on. Placed under the
/// [`CachedExecutor`] of a recorded session, it announces each live call
/// that a missing response causes.
struct WarnOnLive {
    inner: Box<dyn NodeExecutor>,
    warning: String,
}

#[async_trait]
impl NodeExecutor for WarnOnLive {
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        eprintln!("{}", self.warning);
        self.inner.execute(spec, inputs, ctx).await
    }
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
