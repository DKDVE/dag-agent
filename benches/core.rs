//! Criterion benchmarks of dag-agent's offline hot paths (spec 00, AC1).
//!
//! Nothing here can reach a provider: the executor behind the cache is a
//! `MockNodeExecutor` with no responses, so a cache miss is an error, never a
//! live call. Every cache file is a copy in a temporary directory, so nothing
//! is ever appended under `ci/`.
//!
//! Benchmark IDs (item 05 greps for them): `topological_sort`, `cache_key`,
//! `replay_pipeline`, `cache_lookup_1000/last` and `cache_lookup_1000/first`.
//! Item 01 adds `cache_lookup_1000_v1/last` and `cache_lookup_1000_v1/first`.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context};
use criterion::{black_box, Criterion};
use tokio::runtime::{Builder, Runtime};

use dag_agent::config::{Dag, NodeSpec};
use dag_agent::engine::{self, NodeOutput};
use dag_agent::nodes::MockNodeExecutor;
use dag_agent::replay::{CachedExecutor, ResponseCache};
use dag_agent::state::RunContext;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

/// Number of lines in the synthetic cache of the lookup benchmarks.
const SYNTHETIC_LINES: usize = 1000;

fn main() -> anyhow::Result<()> {
    let root = Path::new(ROOT);
    let dag = Dag::from_toml(root.join("pipeline.toml")).context("could not load pipeline.toml")?;
    let dir = tempfile::tempdir().context("could not create a temporary directory")?;
    let baseline = dir.path().join("baseline.jsonl");
    fs::copy(root.join("ci/baseline.jsonl"), &baseline)
        .context("could not copy ci/baseline.jsonl")?;
    let expected = fs::read_to_string(root.join("ci/expected.txt"))
        .context("could not read ci/expected.txt")?;
    // `run_node` wraps every node in `tokio::time::timeout`, which needs the
    // time driver, so the runtime enables all drivers.
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .context("could not build the tokio runtime")?;

    let mut c = Criterion::default().configure_from_args();
    bench_topological_sort(&mut c, &dag);
    bench_cache_key(&mut c, &dag, &rt, &baseline)?;
    bench_replay_pipeline(&mut c, &dag, &rt, &baseline, &expected)?;
    bench_cache_lookup(&mut c, &rt, dir.path())?;
    c.final_summary();
    Ok(())
}

/// Orders the nodes of `pipeline.toml` into layers.
fn bench_topological_sort(c: &mut Criterion, dag: &Dag) {
    c.bench_function("topological_sort", |b| {
        b.iter(|| engine::topological_sort(black_box(&dag.nodes)));
    });
}

/// Computes the cache key of the `writer` node with its real arguments.
fn bench_cache_key(
    c: &mut Criterion,
    dag: &Dag,
    rt: &Runtime,
    baseline: &Path,
) -> anyhow::Result<()> {
    let researcher = node(dag, "researcher")?;
    let writer = node(dag, "writer")?;
    // `format_inputs` is crate-private, so the writer's input is built here the
    // way it formats a single input.
    let research_key = ResponseCache::key(
        &researcher.id,
        "Complete the task described in your instructions.",
        &researcher.agent.model,
        &researcher.agent.preamble,
        researcher.budget.max_tokens,
        None,
    );
    let cache = ResponseCache::new(baseline.to_path_buf());
    let Some(research) = rt
        .block_on(cache.get(&research_key))
        .context("could not read ci/baseline.jsonl")?
    else {
        bail!("ci/baseline.jsonl has no response for `researcher`");
    };
    let input = format!("## researcher\n\n{research}");

    c.bench_function("cache_key", |b| {
        b.iter(|| {
            ResponseCache::key(
                black_box(&writer.id),
                black_box(&input),
                black_box(&writer.agent.model),
                black_box(&writer.agent.preamble),
                black_box(writer.budget.max_tokens),
                black_box(None),
            )
        });
    });
    Ok(())
}

/// Replays all of `pipeline.toml` from a copy of `ci/baseline.jsonl`.
fn bench_replay_pipeline(
    c: &mut Criterion,
    dag: &Dag,
    rt: &Runtime,
    baseline: &Path,
    expected: &str,
) -> anyhow::Result<()> {
    let layers = engine::topological_sort(&dag.nodes).context("could not order the pipeline")?;
    let executor = offline_executor(baseline.to_path_buf());
    let ctx = RunContext::default();

    // A replay that misses the cache would time an error, so check it first.
    let outputs = rt
        .block_on(engine::execute(&layers, &executor, &ctx))
        .context("replay of ci/baseline.jsonl failed")?;
    let critic = outputs
        .iter()
        .find(|output| output.node_id == "critic")
        .map(|NodeOutput { output, .. }| format!("{output}\n"));
    ensure!(
        critic.as_deref() == Some(expected),
        "replay output differs from ci/expected.txt"
    );

    c.bench_function("replay_pipeline", |b| {
        b.iter(|| rt.block_on(engine::execute(black_box(&layers), &executor, &ctx)));
    });
    Ok(())
}

/// Looks up the first and the last entry of a synthetic 1,000-line cache, in
/// format version 0 (`cache_lookup_1000`) and in version 1, with key
/// components and upstream hashes (`cache_lookup_1000_v1`).
///
/// `ResponseCache::get` scans from the end of the file, so the last line is its
/// best case and the first line, which needs every line parsed, its worst.
/// After a match, the earlier lines still have their format version checked.
fn bench_cache_lookup(c: &mut Criterion, rt: &Runtime, dir: &Path) -> anyhow::Result<()> {
    for (group, version) in [("cache_lookup_1000", 0), ("cache_lookup_1000_v1", 1)] {
        let path = dir.join(format!("{group}.jsonl"));
        let lines: String = (0..SYNTHETIC_LINES)
            .map(|i| format!("{}\n", synthetic_line(i, version)))
            .collect();
        fs::write(&path, lines).context("could not write the synthetic cache")?;
        bench_lookup_group(c, rt, group, ResponseCache::new(path))?;
    }
    Ok(())
}

/// Returns synthetic cache line `i` in format `version` (0 or 1).
fn synthetic_line(i: usize, version: u32) -> serde_json::Value {
    let mut entry = serde_json::json!({
        "key": synthetic_key(i),
        "node_id": format!("node-{i}"),
        "response": format!("Synthetic response number {i}. ").repeat(8),
        "ts": "2026-01-01T00:00:00+00:00",
    });
    if version == 1 {
        let hash = |n: usize| format!("{:064x}", i * 4 + n);
        entry["version"] = 1.into();
        entry["components"] = serde_json::json!({
            "input_hash": hash(1),
            "preamble_hash": hash(2),
            "document_hash": null,
            "model": "openai:auto",
            "max_tokens": 4096,
        });
        entry["upstream"] = serde_json::json!({ format!("node-{}", i.saturating_sub(1)): hash(3) });
    }
    entry
}

/// Benchmarks lookups of the last and the first line of `cache`.
fn bench_lookup_group(
    c: &mut Criterion,
    rt: &Runtime,
    group: &str,
    cache: ResponseCache,
) -> anyhow::Result<()> {
    let cases = [("last", SYNTHETIC_LINES - 1), ("first", 0)];
    for (_, line) in cases {
        ensure!(
            rt.block_on(cache.get(&synthetic_key(line)))
                .context("could not read the synthetic cache")?
                .is_some(),
            "synthetic cache `{group}` misses line {line}"
        );
    }
    let mut group = c.benchmark_group(group);
    for (name, line) in cases {
        let key = synthetic_key(line);
        group.bench_function(name, |b| {
            b.iter(|| rt.block_on(cache.get(black_box(&key))));
        });
    }
    group.finish();
    Ok(())
}

/// Returns a cache whose misses fail instead of calling a provider.
fn offline_executor(cache: PathBuf) -> CachedExecutor {
    let no_responses = MockNodeExecutor::new(Vec::<(String, String)>::new());
    CachedExecutor::new(Box::new(no_responses), ResponseCache::new(cache))
}

/// Returns the node of `dag` with ID `id`.
fn node<'a>(dag: &'a Dag, id: &str) -> anyhow::Result<&'a NodeSpec> {
    dag.nodes
        .iter()
        .find(|node| node.id == id)
        .with_context(|| format!("pipeline.toml has no node `{id}`"))
}

/// Returns a 64-character key, like a SHA-256 in hex, for synthetic line `i`.
fn synthetic_key(i: usize) -> String {
    format!("{i:064x}")
}
