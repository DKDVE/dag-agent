//! Overhead of one WASM tool call (spec 07, AC7), with the committed Rust
//! tool `tests/fixtures/tools/add.wasm`.
//!
//! ```bash
//! cargo bench --features wasm-tools --bench wasm_tool_call
//! ```
//!
//! - `warm`: instantiate, call and return, with the component compiled.
//! - `cold`: the first call of a run: a new engine, compiling included.
//!
//! Limits: a median of 5 ms for `warm`, and of 150 ms for `cold` on the
//! reference CI runner (Decision 07.16). Criterion does not check them.

use std::path::Path;

use anyhow::Context;
use criterion::Criterion;
use tokio::runtime::Runtime;

use dag_agent::config::{Dag, ToolSpec};
use dag_agent::engine::ToolResult;
use dag_agent::nodes::WasmTools;

/// Returns the tool with its file read, as `Dag::from_toml` does.
fn add_tool() -> anyhow::Result<ToolSpec> {
    let text = "[[nodes]]\nid = \"calc\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n\
                tools = [{ name = \"add\", description = \"Adds\", module = \"add.wasm\" }]\n";
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tools");
    let mut dag = Dag::parse(text, Path::new("bench.toml")).context("bad pipeline")?;
    dag.load_tools(&base).context("could not load add.wasm")?;
    let tool = dag.nodes.pop().and_then(|mut node| node.agent.tools.pop());
    tool.context("the pipeline has no tool")
}

fn main() -> anyhow::Result<()> {
    let tool = add_tool()?;
    let runtime = Runtime::new().context("could not start tokio")?;
    let warm = WasmTools::new();
    // Compiles the component, and checks that the benchmark measures a call
    // that works.
    let result = runtime.block_on(warm.call(&tool, "19 23"))?;
    anyhow::ensure!(result == ToolResult::Ok("42".into()), "got {result:?}");

    let mut criterion = Criterion::default().configure_from_args();
    let mut group = criterion.benchmark_group("wasm_tool_call");
    group.bench_function("warm", |b| {
        b.iter(|| runtime.block_on(warm.call(&tool, "19 23")));
    });
    group.sample_size(50);
    group.bench_function("cold", |b| {
        b.iter(|| {
            let cold = WasmTools::new();
            runtime.block_on(cold.call(&tool, "19 23"))
        });
    });
    group.finish();
    criterion.final_summary();
    Ok(())
}
