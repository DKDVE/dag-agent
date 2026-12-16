<div align="center">

# ⚡ dag-agent

**Describe a goal → get a validated pipeline → run it → replay it byte-identical → diff two runs in CI.**

![Rust 1.97+](https://img.shields.io/badge/rust-1.97%2B-orange?logo=rust)
![Tests: 98 passing](https://img.shields.io/badge/tests-98%20passing-brightgreen)
![Clippy: clean](https://img.shields.io/badge/clippy-clean-brightgreen)
![Unsafe: zero](https://img.shields.io/badge/unsafe-zero-blue)
![License: MIT](https://img.shields.io/badge/license-MIT-blue)

</div>

## Why?

Python agent frameworks are great for prototyping. But when you need deterministic replay, pipelines that run in CI, zero GC pauses and deployment as a single binary, you need Rust.

| Metric | Rust | Python | Advantage |
|---|---|---|---|
| Peak memory (single agent) | ~1,046 MB | ~5,100 MB | 5× less |
| CPU per request | 3–10 ms | 38–179 ms | ~13–18× less |
| Cold start | 4–180 ms | 60–140 ms (up to 6 s) | Up to 15× faster, but ranges overlap |
| Binary size | ~17 MB (dag-agent) | 200+ MB (Docker) | ~12× smaller |
| Throughput | ~4.97 rps | ~2.7 rps | ~84% more |

<sub>Benchmarks: multi-step Q&A agent with tool use, 8-core x86, Ollama local model. Apart from binary size, these figures compare Rust and Python agent frameworks in general. They were not measured on dag-agent, which does not run tools yet.</sub>

## Features

| Feature | Flag / Command | Description |
|---|---|---|
| Run pipeline | `--config p.toml` | Execute a TOML-defined agent DAG |
| Deterministic replay | `--replay --cache <file>` | Offline re-run, byte-identical |
| Dry-run | `--validate` | Show the execution plan, no LLM calls |
| Diff two runs | `--diff run1.jsonl run2.jsonl` | Unified diff per node; exits with 1 if they differ |
| NL plan | `plan "goal"` | LLM generates a validated DAG |
| Document input | `--input paper.txt` | Pass a source document to root nodes |
| Interactive TUI | `--ui` | Live DAG view, keybinding-driven |
| OpenAI-compatible | Any endpoint | FreeLLMAPI, OpenAI, vLLM, Ollama |

## Quick Start

### Prerequisites

- Rust 1.97.1 or later (required by `rig`)
- An OpenAI-compatible endpoint. The default is `http://localhost:3001/v1`; to use another, change `BASE_URL` in `src/nodes/llm.rs` and rebuild.

### Install

```bash
git clone https://github.com/DKDVE/dag-agent.git
cd dag-agent
cargo build --release
```

### Define a Pipeline

This is the included `pipeline.toml`:

```toml
[[nodes]]
id = "researcher"
model = "openai:auto"
preamble = "You are a research assistant. Summarize the topic of how rust can be useful for AI related workflows."
inputs = []

[[nodes]]
id = "writer"
model = "openai:auto"
preamble = "You are a technical writer. Use the research to draft an article."
inputs = ["researcher"]

[[nodes]]
id = "critic"
model = "openai:auto"
preamble = "You are a harsh editor. Critique the draft."
inputs = ["writer"]
```

Models are written `openai:<model-name>`, whichever endpoint serves them. Each node also accepts an optional budget, shown here with its defaults: `budget = { max_tokens = 4096, max_tool_calls = 10, timeout_ms = 60000 }`.

### Run It

```bash
export FREELLMAPI_API_KEY="your-key"   # must be set, even if the endpoint ignores it

# Live run: records every response in the cache file
./target/release/dag-agent --config pipeline.toml --cache runs/run1.jsonl --verbose

# Replay twice from the cache, without LLM calls, and verify determinism
./target/release/dag-agent --config pipeline.toml --cache runs/run1.jsonl --replay > out1.txt
./target/release/dag-agent --config pipeline.toml --cache runs/run1.jsonl --replay > out2.txt
diff out1.txt out2.txt && echo "byte-identical"

# Make a second live run, then compare the two
./target/release/dag-agent --config pipeline.toml --cache runs/run2.jsonl
./target/release/dag-agent --diff runs/run1.jsonl runs/run2.jsonl
```

`--diff` matches responses by cache key. A node whose prompt, model or input changed has a new key, so it is listed as removed and added rather than as a unified diff.

### Generate a Plan

```bash
# Self-contained goal
./target/release/dag-agent plan "Explain Rust ownership to Python developers in a blog post" \
  --output ownership.toml
./target/release/dag-agent --config ownership.toml

# Goal that depends on a document, which is supplied at run time
./target/release/dag-agent plan "Summarize a research paper and write a blog post" \
  --output paper.toml
./target/release/dag-agent --config paper.toml --input sample_paper.txt
```

Add `--dry-run` to print the plan without saving it. `--input` takes UTF-8 text, of which the first 8,000 characters are sent to the root nodes.

## The TUI

```bash
./target/release/dag-agent --config pipeline.toml --ui
```

```text
┌ Pipeline ──────────────────────┐┌ writer ──────────────────────────────────┐
│ [researcher  done       2.1s]  ││System prompt                             │
│              │                 ││You are a technical writer. Use the       │
│              ↓                 ││research to draft an article.             │
│   [writer  running    1.4s]    ││                                          │
│              │                 ││Input                                     │
│              ↓                 ││## researcher                             │
│   [critic  pending       -]    ││                                          │
│                                ││Rust offers memory safety without a GC... │
│                                ││                                          │
│                                ││Output                                    │
│                                ││(waiting for a response)                  │
└────────────────────────────────┘└──────────────────────────────────────────┘
 RUNNING (live)   runs: 0
r run  R replay  v plan  d diff  e edit  ↑↓ node  j/k PgUp/PgDn scroll  q quit
```

| Key | Action |
|---|---|
| `r` | Run live |
| `R` | Replay from the cache |
| `↑` / `↓` or `Tab` / `Shift+Tab` | Select a node |
| `d` | Diff the last two successful runs side by side |
| `v` | Show the execution plan |
| `e` | Edit the pipeline in `$EDITOR`, then reload it |
| `j` / `k`, `PgUp` / `PgDn` | Scroll the output panel |
| `Esc` | Close the plan or diff |
| `q` | Quit |

## Architecture

```text
┌──────────┐     ┌──────────────┐     ┌──────────────┐     ┌────────────────┐
│  config  │────▶│    engine    │────▶│    nodes     │────▶│     replay     │
│ TOML,    │     │ toposort,    │     │ LLM calls    │     │ response cache │
│ checks   │     │ concurrency  │     │ through rig  │     │ (JSONL)        │
└──────────┘     └──────────────┘     └──────────────┘     └────────────────┘
┌──────────┐     ┌──────────────┐     ┌──────────────┐     ┌────────────────┐
│ planner  │     │    state     │     │      ui      │     │      main      │
│ goal to  │     │ RunContext   │     │ ratatui TUI  │     │ clap CLI       │
│ TOML     │     │ (document)   │     │              │     │                │
└──────────┘     └──────────────┘     └──────────────┘     └────────────────┘
```

During a run, the cache sits in front of the LLM executor: a hit never reaches the provider.

### Key Design Decisions

| Decision | Choice |
|---|---|
| Concurrency | `futures::future::join_all` per layer, on tokio |
| Cache key | SHA-256(node_id + input + model + preamble + max_tokens + doc_hash) |
| Error handling | `thiserror` (library) + `anyhow` (binary) |
| LLM calls | Pipeline runs always go through `ResponseCache`; only `plan --dry-run` skips it |
| DAG source | Static TOML (v1), LLM-generated via `plan` (v1.5) |

## CI Integration

```yaml
on: pull_request
jobs:
  replay:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: rustup toolchain install stable && rustup default stable
      - run: cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt
      - run: diff ci/expected.txt actual.txt
```

**Commit your baseline. Every PR that changes a prompt or model shows a diff. Fail the build on regression.**

The included baseline holds placeholder responses. To record a real one, or a new one after changing the pipeline:

```bash
rm -f ci/baseline.jsonl
cargo run --release -- --config pipeline.toml --cache ci/baseline.jsonl > ci/expected.txt
git add -f ci/baseline.jsonl   # *.jsonl is ignored by default; ci/ is an exception, so -f is a safeguard
git add ci/expected.txt
```

Recording needs an API key; the CI replay does not. If a prompt or model changes without a new baseline, the replay misses the cache and the build fails.

## Project Structure

```text
src/
├── main.rs          CLI entry point
├── lib.rs           Library modules
├── planner.rs       Generates a pipeline from a natural-language goal
├── config/          TOML parsing and validation
├── engine/          Topological sort and layer-by-layer execution
├── nodes/
│   ├── llm.rs       Calls the LLM endpoint through rig
│   └── mock.rs      Canned outputs for tests
├── replay/          Response cache, stored as JSONL
├── state/           RunContext, shared by all nodes of a run
└── ui/
    ├── mod.rs       App state and event loop
    ├── events.rs    Keybindings
    ├── runner.rs    Background runs and progress reports
    ├── state.rs     Modes, node statuses and run results
    └── widgets.rs   DAG, output, diff and status bar drawing
tests/
├── cli.rs           --validate, --diff and --input flags
├── e2e.rs           Run a pipeline, then replay it from its cache
├── nodes.rs         Node executors
├── planner.rs       Planner and the plan subcommand
├── replay.rs        Cache hits and misses
└── ui.rs            TUI on a headless backend
```

## Roadmap

| Status | Item |
|---|---|
| ✅ | TOML-defined pipelines with concurrent layers |
| ✅ | Deterministic replay |
| ✅ | Dry-run validation |
| ✅ | Diff of two runs |
| ✅ | Natural-language planning |
| ✅ | Document input |
| ✅ | Interactive TUI |
| ✅ | OpenAI-compatible endpoints |
| 🔜 | WASM sandbox |
| 🔜 | Iterative plan refinement |
| 🔜 | Per-node input hashing |
| 🔜 | Multi-provider failover |
| 🔜 | `cargo publish` |

## License

MIT

<div align="center">

Built with ❤️ and Rust. No GC. No GIL. No surprises.

</div>
