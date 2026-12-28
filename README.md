<div align="center">

# ⚡ dag-agent

**Describe a goal → get a validated pipeline → run it → replay it byte-identical → diff two runs in CI.**

[![crates.io](https://img.shields.io/crates/v/dag-agent.svg)](https://crates.io/crates/dag-agent)
![Rust 1.97.1+](https://img.shields.io/badge/rust-1.97.1%2B-orange?logo=rust)
[![CI](https://github.com/DKDVE/dag-agent/actions/workflows/dag-agent.yml/badge.svg?branch=master)](https://github.com/DKDVE/dag-agent/actions/workflows/dag-agent.yml)
![Clippy: clean](https://img.shields.io/badge/clippy-clean-brightgreen)
![Unsafe: zero](https://img.shields.io/badge/unsafe-zero-blue)
![License: MIT](https://img.shields.io/badge/license-MIT-blue)

</div>

## Features

| Feature | Flag / Command | Description |
|---|---|---|
| Run pipeline | `--config p.toml` | Execute a TOML-defined agent DAG |
| Provider failover | `--strict` | Fall back to the next listed provider; `--strict` exits with 3 if any node did |
| Deterministic replay | `--replay --cache <file>` | Offline re-run, byte-identical |
| Dry-run | `--validate` | Show the execution plan, no LLM calls |
| Diff two runs | `--diff run1.jsonl run2.jsonl` | Unified diff per node; exits with 1 if they differ |
| NL plan | `plan "goal"` | LLM generates a validated DAG |
| Document input | `--input paper.txt` | Pass a source document to root nodes |
| Interactive TUI | `--ui` | Live DAG view, keybinding-driven |
| Sandboxed tools | `--features wasm-tools` | Models call WebAssembly tools (experimental, off by default) |
| OpenAI-compatible | Any endpoint | FreeLLMAPI, OpenAI, vLLM, Ollama |

## Quick Start

### Prerequisites

- Rust 1.97.1 or later (required by `rig`)
- An OpenAI-compatible endpoint. The default is `http://localhost:3001/v1`; to use another, set `DAG_AGENT_BASE_URL` or add a `[provider]` section to the pipeline (see [Provider and retries](#provider-and-retries)).

### Install

From crates.io:

```bash
cargo install --locked dag-agent
```

`--locked` builds with the dependency versions in the crate's `Cargo.lock`, the ones its tests ran against; without it, Cargo picks the newest compatible release of each dependency.

Or build from a clone:

```bash
git clone https://github.com/DKDVE/dag-agent.git
cd dag-agent
cargo build --release
```

To leave out the terminal UI, see [Optional features](#optional-features).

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

#### Provider and retries

An optional `[provider]` section sets the endpoint and how failed calls are retried. Every field is optional; these are the defaults:

```toml
[provider]
base_url = "http://localhost:3001/v1"  # DAG_AGENT_BASE_URL, if set, takes precedence
api_key_env = "DAG_AGENT_API_KEY"      # the variable holding the API key
max_attempts = 3                       # attempts per node, the first included
backoff_base_ms = 500                  # wait bound before the first retry, doubling after
backoff_max_ms = 8000                  # largest wait bound
# attempt_timeout_ms = 20000           # cap per attempt; default: the node's remaining budget
                                       # divided by the providers not yet tried
```

The value of the variable named by `api_key_env` is sent to `base_url` as a bearer token, so only point it at a secret meant for that endpoint. A plan generated from a goal never has a `[provider]` section; add it to the saved file by hand. `plan --refine` never shows the model the input's `[provider]`, `[providers.<name>]` or `default_provider`, and copies them unchanged, comments included, into the result. Everything else in the file is sent as it is, comments and preambles included, so keep secrets out of them.

Connection errors, HTTP 429 and 5xx replies are retried with full-jitter backoff; `Retry-After` is honoured on 429 and 503. Any 4xx other than 429 fails the node at once. A 429 whose body says `insufficient_quota` ends that provider's turn without a retry, as does a `Retry-After` or backoff that would run past the node's budget: the next provider in the node's list is called straight away, and with none left the node fails. All attempts and waits, on every provider, share the node's `timeout_ms`: an attempt that gets no reply in time is not retried. `--verbose` prints one line per retry, and the TUI shows a retry count on the node. None of these settings is part of the cache key, so recorded caches replay whatever the provider.

#### Several providers and failover

The full form names each provider in a `[providers.<name>]` table, with the same fields as `[provider]`; anything omitted takes the defaults above. A node lists the providers it may use, in order, and fails over to the next when one is down: it hangs past its cap, keeps failing with a connection error, 429 or 5xx after its retries, or ends its turn as above. 401, 403 and other 4xx errors never fail over. A file has either `[provider]`, which is shorthand for one provider named `default`, or `[providers.<name>]` tables, not both.

```toml
default_provider = "primary"       # required with two or more providers

[providers.primary]
base_url = "https://primary.example/v1"
attempt_timeout_ms = 10000         # give up on a hanging primary after 10 s

[providers.backup]
base_url = "https://backup.example/v1"
api_key_env = "BACKUP_API_KEY"

[[nodes]]
id = "writer"
model = "openai:auto"
preamble = "…"
providers = ["primary", "backup"]              # default: the default provider alone
model_overrides = { backup = "openai:small" }  # optional: another model on a fallback
```

A node without a `providers` list uses the default provider. `DAG_AGENT_BASE_URL` moves the default provider only. Without `model_overrides`, every provider is sent the node's own `model`; an override may name a fallback, not the node's first provider. Each attempt is capped at the node's remaining budget divided by the providers not yet tried, so with two providers and the default 60 s budget a hanging primary is abandoned at 30 s.

A node served by a fallback prints one line on stderr, e.g. ``warning: node `writer` was served by fallback provider `backup` after `primary` failed (3 attempts failed, last: HTTP 503)``, and the run still exits with 0. With `--strict` the run finishes and records every answer, then exits with 3. The cache stores the response under the key of the node's requested `model`, with the provider and model that served it, so a `--replay` returns it without contacting any provider. Every defined provider's key must be set before a live run.

### Run It

```bash
export DAG_AGENT_API_KEY="your-key"    # must be set, even if the endpoint ignores it
# FREELLMAPI_API_KEY still works, with a deprecation warning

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

`--diff` pairs the two runs by node ID and reports each node once. When a node's cache key changed, it names what changed: `model` and `max_tokens` with their old and new values, the preamble, the input, the `--input` document or the node's tools (`tools changed`: a tool's description, module, limits or granted files). An input that changed only because an upstream node's response changed is reported as such. Each changed response is followed by a unified diff. For example, after editing only `writer`'s preamble:

```text
~ changed: writer
    preamble changed
--- writer (run 1, served by `default`)
+++ writer (run 2, served by `default`)
@@ -1 +1 @@
-…
+…
~ changed: critic
    input changed because upstream `writer` changed
--- critic (run 1, served by `default`)
…
```

The headers name the provider that served each response, e.g. ``served by `primary` `` and ``served by `backup` `` after a failover, or `served by unknown` for a line recorded before dag-agent recorded it; when neither line records it, the headers are just `writer (run 1)` and `writer (run 2)`.

Nodes present in only one run are listed as `  removed: <id>` or `+ added: <id>`. A node whose key changed while every recorded part matches is listed as `~ changed (reason unknown): <id>`. The exit code is 1 if anything differs; a run that `--strict` fails exits with 3.

Cache files written before per-node hashing have no format version. Their nodes are compared by cache key only and reported as `~ changed: <id>` without a reason, and `--diff` prints a note on stderr naming each such file. A cache file written by a newer dag-agent is refused by `--diff`, `--replay` and the TUI, with an error that says to upgrade.

**Cache-key stability.** The cache-key derivation (what is hashed and how) is part of dag-agent's version contract: it changes only in a minor version (0.x → 0.(x+1)), never in a patch release, so recorded caches keep replaying across patch updates.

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

# Change an existing pipeline instead of starting over
./target/release/dag-agent plan --refine paper.toml "add a fact-checker before the writer" \
  --output paper-checked.toml
```

Add `--dry-run` to print the plan without saving it; the session is still recorded in its cache file. `--input` takes UTF-8 text, of which the first 8,000 characters are sent to the root nodes.

When the model's answer fails validation (a cycle, a duplicate ID, an unknown input, a TOML syntax error, more than 7 nodes), the error is sent back and the model tries again: 3 repairs by default, so at most 4 calls. `--max-repairs N` sets the number of repairs, from 0 to 10. A provider error, timeout or exhausted budget ends the command at once.

`--refine <file>` takes the goal as an instruction for changing that file. The request goes where a run of the file would go: `DAG_AGENT_BASE_URL` if set, otherwise the file's default provider. A generated plan cannot declare [tools](#wasm-tools-experimental), and a refined one can remove the original's tools but not add or change any. Their paths are relative to the pipeline file, so save the refined file next to the original. The result is written to `--output` (default `generated.toml`), and the input file is only overwritten when `--output` names it. Refining `generated.toml` itself needs an explicit `--output` (or `--dry-run`).

Every attempt is recorded in the session's cache file: `runs/plan_<h>.jsonl`, where `<h>` is the first 12 hex characters of the SHA-256 of the goal, or for `--refine` of the input file's bytes followed by the instruction. `--cache <file>` chooses another path. Running the same command again replays the session from that file, with no API key and the same TOML; an attempt the file lacks is a live call, announced with a warning. Since a session replays, a fresh attempt at the same goal needs another `--cache`.

## Optional features

| Feature | Default | What it does |
|---|---|---|
| `tui` | on | The interactive terminal UI. Turned off, `ratatui`, `crossterm` and `ascii-dag` are not compiled, and `--ui` is rejected as a usage error. |
| `wasm-tools` | off | **Experimental.** Lets a node's model call tools, each a WebAssembly component run in a sandbox (`wasmtime`). The stripped release binary grows by 8.3 MB, to 16,215,264 bytes (x86_64 Linux). Without it, a pipeline that declares a tool is rejected when it is loaded. |

To install or build without the terminal UI, use one of these:

```bash
# From crates.io
cargo install --locked --no-default-features dag-agent

# Or inside a clone of this repository
cargo build --release --no-default-features
```

Library users can set `default-features = false` on the `dag-agent` dependency. CI builds, lints and tests this configuration with `cargo clippy --no-default-features --all-targets -- -D warnings` and `cargo test --no-default-features`.

### WASM tools (experimental)

Use one of these:

```bash
# From crates.io
cargo install --locked --features wasm-tools dag-agent

# Or inside a clone of this repository
cargo build --release --features wasm-tools
```

To install from a local checkout instead of crates.io, use `cargo install --locked --features wasm-tools --path <checkout>`.

A node declares the tools its model may call:

```toml
[[nodes]]
id = "pricing"
model = "openai:auto"
preamble = "Answer with the total price. Use the add tool for sums."
max_tool_calls = 5

[[nodes.tools]]
name = "add"
description = "Adds two integers given as text, e.g. \"2 3\"."
module = "tools/add.wasm"        # relative to the pipeline file, or absolute
folders = ["data/prices"]        # optional, read-only
limits = { fuel = 5_000_000_000, memory_mib = 64, timeout_ms = 2000 }  # optional; these are the defaults
```

- **Sandbox.** A tool has no network, clock or randomness, and sees no files except the folders granted to it, which it can only read. A tool that calls something it is denied, panics or exceeds a limit fails the node, and is not retried. An error the tool returns goes to the model, which can go on.
- **Limits.** Each call gets its own fuel (a count of executed instructions, the same on every machine), memory and wall-clock time. `max_tool_calls` bounds the calls of a node. A call that has more than 256 files, folders and listings open at once fails the node. Tool calls count towards the node's `timeout_ms` and towards the time one attempt may take, so a slow tool needs a larger budget.
- **Replay.** Every call and its result is recorded in the cache line of the node, so a replay runs no tool. The tool's module, description, limits and the contents of its folders are part of the cache key. If any of them changed between two runs, `--diff` reports `tools changed`.
- **Folders.** Paths are relative to the pipeline file and use `/`. A folder may hold at most 50 MiB, and is hashed each time the pipeline is loaded, also for `--validate` and `--replay`. It is hashed again after an answer that used a tool, and the node fails if it changed since the pipeline was loaded. Symlinks are not followed when hashing, and one that leads out of the folder cannot be read. Empty directories count, though Git does not store them, so a checkout without one misses the cache. Hard links between granted files and a folder inside another granted folder are refused. Do not grant the folder that holds the run's own cache file: it changes during the run.
- **First call.** A tool is compiled once per run, before its node's first model request, and never on a replay. That takes longer for larger tools and on fewer cores; later calls only start the compiled tool.

To make a tool, see [Writing a tool](#writing-a-tool).

## Writing a tool

A tool is a WebAssembly component (WASI 0.2) that exports one function. It gets the text the model wrote and returns text for the model, or an error the model can react to:

```wit
package dag-agent:tool@0.1.0;

world tool {
  export run: func(input: string) -> result<string, string>;
}
```

In Rust, start a library crate and a folder for the interface:

```bash
cargo new --lib count-words
cd count-words
mkdir wit
```

Put that text in `wit/tool.wit`, and replace the generated `Cargo.toml` and `src/lib.rs` with these two files:

```toml
# Cargo.toml
[package]
name = "count-words"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[dependencies]
wit-bindgen = "0.57"

[profile.release]
opt-level = "s"
lto = true
strip = true
```

```rust
// src/lib.rs
use std::collections::{hash_map::DefaultHasher, HashMap};
use std::hash::BuildHasherDefault;

wit_bindgen::generate!({ path: "wit", world: "tool" });

type FixedMap<K, V> = HashMap<K, V, BuildHasherDefault<DefaultHasher>>;

struct Tool;

impl Guest for Tool {
    fn run(input: String) -> Result<String, String> {
        let mut counts: FixedMap<&str, u64> = FixedMap::default();
        for word in input.split_whitespace() {
            *counts.entry(word).or_insert(0) += 1;
        }
        Ok(counts.len().to_string())
    }
}

export!(Tool);
```

```bash
rustup target add wasm32-wasip2
cargo build --release --target wasm32-wasip2
# The tool: target/wasm32-wasip2/release/count_words.wasm
```

Tools get no clock, randomness or network, no setting in this version grants them, and a call to one fails the node. A tool may read files in its granted folders, under the paths the pipeline declares; file times, and anything else that differs between machines, are hidden.

**Rust's default `HashMap` therefore fails**, because it seeds its hasher with random bytes. Use the fixed-seed form above, created with `FixedMap::default()`: `FixedMap::new()` does not compile, because `new` exists only for the default hasher. `HashSet` takes the same hasher, and `BTreeMap` needs none.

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
| Cache key | SHA-256(node_id + input + model + preamble + max_tokens + doc_hash); a node with tools adds a hash of its tools and their granted files |
| Error handling | `thiserror` (library) + `anyhow` (binary) |
| LLM calls | Every call goes through `ResponseCache`: pipeline runs and `plan`, `--dry-run` included |
| DAG source | Static TOML (v1), LLM-generated via `plan` (v1.5) |

## Performance

dag-agent is compared with two Python programs that do the same offline work on `pipeline.toml`: `minimal`, which uses only the standard library, and `idiomatic`, which uses langgraph and openai. The method is in [bench/README.md](bench/README.md).

| Metric | `dag-agent` | `minimal` | `idiomatic` |
| --- | ---: | ---: | ---: |
| Start-up time (fresh process, warm file cache), `--validate`, median | 2.72 ms | 43.50 ms | 1,291.93 ms |
| Start-up time (fresh process, warm file cache), `--replay`, median | 2.99 ms | 44.12 ms | 1,325.30 ms |
| Peak RSS, `--replay` (max over runs) | 7,241,728 B (6.9 MiB) | 19,042,304 B (18.2 MiB) | 97,005,568 B (92.5 MiB) |
| Installed size (dag-agent: stripped binary; Python: own files + venv) | 7,840,736 B (7.5 MiB) | 26,593 B (26.0 KiB) | 93,479,735 B (89.1 MiB) |
| Python interpreter installation (`/opt/hostedtoolcache/Python/3.13.18/x64`) | n/a | 333,399,251 B (318.0 MiB) | 333,399,251 B (318.0 MiB) |

Start-up time is a fresh process with a warm file cache, not a cold start; medians of 50 runs after 3 discarded warm-up runs, and no run touches the network. The minimal baseline's own files are 26 KiB, but it needs a Python interpreter (318 MiB here); dag-agent needs nothing else.

A live run is dominated by network-bound LLM latency, which Rust does not change; these numbers cover only the work around the calls: start-up, replay, memory and size.

The table was produced by:

```bash
cargo build --release && python3 bench/compare.py --binary target/release/dag-agent
```

Runner (GitHub Actions `ubuntu-latest`, 2026-12-20, commit `78c9d34`, [CI run](https://github.com/DKDVE/dag-agent/actions/runs/50645472159/attempts/2#summary-156284251182)):

- CPU: AMD EPYC 7763 64-Core Processor, 2 cores
- Memory: 8,316,989,440 B (7.7 GiB)
- OS: Ubuntu 26.04.1 LTS (kernel 7.0.0-1024-azure)
- Rust: rustc 1.100.1 (20ddd0171 2026-11-25)
- Python (runs the baselines): 3.13.18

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
├── main.rs          CLI entry point (binary)
├── diff.rs          --diff: compares two cache files node by node (binary)
├── planner/         Generates or refines a pipeline, repairing invalid answers (binary)
├── lib.rs           Public library API: config, engine, nodes, replay, state (unstable while 0.x)
├── hash.rs          SHA-256 helpers
├── config/          TOML parsing and validation
│   └── tools.rs     Tool declarations, and the hashes of modules and granted folders
├── engine/          Topological sort and layer-by-layer execution
├── nodes/
│   ├── llm.rs       Calls the LLM endpoint through rig
│   ├── provider.rs  Providers, API keys and the provider set
│   ├── retry.rs     Retries and backoff within one provider
│   ├── failover.rs  Tries a node's providers in order
│   ├── wasm/        Sandboxed tools and the calls a model makes (`wasm-tools` feature)
│   └── mock.rs      Canned outputs for tests
├── replay/          Response cache, stored as JSONL and read once per run
├── state/           RunContext, shared by all nodes of a run
└── ui/              Terminal UI (binary, `tui` feature)
    ├── mod.rs       App state and event loop
    ├── events.rs    Keybindings
    ├── runner.rs    Background runs and progress reports
    ├── state.rs     Modes, node statuses and run results
    └── widgets.rs   DAG, output, diff and status bar drawing
tests/
├── cli.rs           --validate, --diff and --input flags, plan's usage errors
├── cache_index.rs   The cache file read once per run, and what a run sees
├── common/          Mock server and fake transport shared by provider tests
├── e2e.rs           Run a pipeline, then replay it from its cache
├── failover.rs      Named providers, failover, --strict and served_by
├── fixtures/        Recorded sessions replayed by the tests
├── nodes.rs         Node executors
├── per_node_hashing.rs  Cache format versions, key components and --diff reasons
├── plan_refinement.rs  Repairs, plan --refine and plan sessions that replay
├── provider_retries.rs  Provider settings, API keys, retries and backoff
├── replay.rs        Cache hits and misses
└── wasm_tools.rs    Tools: sandbox, limits, recording, cache keys and --diff
```

The planner's and the TUI's in-process tests are unit tests of the binary, next to their code (`src/planner/*_tests.rs`, `src/ui/*_tests.rs`); `cargo test` runs them.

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
| ✅ | WASM sandbox for tools (experimental) |
| ✅ | Iterative plan refinement |
| ✅ | Per-node input hashing |
| ✅ | Configurable provider, retries and backoff |
| ✅ | Multi-provider failover |
| ✅ | In-memory cache index |
| ✅ | `cargo publish` |

## License

MIT

<div align="center">

Built with ❤️ and Rust. No GC. No GIL. No surprises.

</div>
