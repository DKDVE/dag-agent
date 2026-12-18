# 07 — WASM sandbox for tools

**Status:** In review
**Backlog item:** 07 · **Depends on:** none

## What

A pipeline node can declare tools that the model may call, each implemented as a WebAssembly module. dag-agent runs each tool call in a sandbox that never has network access and, by default, has no file system, clock or randomness (whether any file access may be granted is Open question 5), with limits on CPU work and memory. The node's response is cached as today, so a replay gives the same output without running any tool or model. The feature is behind a Cargo feature that is off by default, so the standard binary stays as small as it is.

## Why

- **Problem:**
  - Tools can be declared but never run: `AgentSpec.tools` exists (`src/config/mod.rs:43-45`) with only a name and description (`src/config/mod.rs:51-56`), and `RigNodeExecutor` rejects any node that declares one with "tool `…` has no implementation" (`src/nodes/llm.rs:66-71`). The planner is told not to give nodes tools (`src/planner.rs:28`).
  - `budget.max_tool_calls` (`src/config/mod.rs:64-65`) only sets rig's turn limit (`src/nodes/llm.rs:76-86`); it never applies to a real tool.
  - Tools are not part of the cache key (`src/replay/mod.rs:59-66`). As soon as tools can run, changing a node's tools would not change its key, and a replay would return a response produced with different tools.
- **Who hits it:** pipeline authors who need agents to compute, look things up in provided data, or transform text deterministically; library users.
- **Cost of not doing it:** agents can only produce text from their prompt; anything requiring computation is left to the model's guesswork. Running tools as native code or shell commands instead would give a model-controlled process full access to the host.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | Default build unchanged. With the feature, a tool call adds sandbox start-up time, measured in AC7; replays run no tools. |
| Reliable | + | Tools run with bounded fuel, memory and time; failures surface as node errors. Tool results are replayable. |
| Lightweight | − (contained) | A WebAssembly runtime is large. **Containment:** it lives behind a Cargo feature that is off by default; the default build has no WASM runtime in its dependency tree and the same binary size within 1 % (AC1, AC2). |

## Why Rust helps here

Specific: the main WebAssembly runtimes (e.g. wasmtime) are written in Rust and embed in-process as a library, with fuel metering and memory limits per call and no separate runtime process. Python can also embed wasmtime through bindings, so the difference is an in-process sandbox with no FFI layer and no interpreter in the single binary, not capability. Nothing here makes the LLM call itself faster.

## Non-goals

- Native (non-WASM) tools, shell commands or HTTP tools.
- Granting network access to tools.
- A tool registry or package manager for WASM modules.
- Letting the planner generate pipelines with tools.

## Acceptance criteria

- [ ] AC1 — The default build contains no WebAssembly runtime: `cargo tree -e normal` with default features lists no `wasmtime` (or chosen runtime) crate. (checked by: `cargo tree -e normal | grep -c wasmtime` prints `0`)
- [ ] AC2 — The default release binary's size changes by less than 1 % compared with the commit before this item. (checked by: `stat -c %s target/release/dag-agent` on both commits)
- [ ] AC3 — With the feature enabled, a node with one tool (a WASM module that adds two integers) completes a run against a mock model that calls the tool once; the final output contains the tool's result. (checked by: `cargo test --features <feature> --test wasm_tools tool_call_round_trip`, which must report 1 passed)
- [ ] AC4 — A tool module that loops forever is stopped by its fuel limit, and one that grows memory past its limit is stopped by the memory limit; the node fails with a `NodeError` naming the tool and the limit, within the node's time budget. (checked by: `tests/wasm_tools.rs::runaway_tool_is_stopped`, `tests/wasm_tools.rs::memory_limit_is_enforced`)
- [ ] AC5 — A tool module that tries to open a file, read the clock, get random bytes or open a socket gets an error, not access. (checked by: `tests/wasm_tools.rs::sandbox_denies_host_access`)
- [ ] AC6 — Replaying a run that used tools, with the mock model stopped and the tool module file left in place (it may be needed to compute the key, Open question 7), prints the same output byte for byte, makes 0 model requests and 0 tool calls (counted by an instrumented host). (checked by: `tests/wasm_tools.rs::tool_run_replays_offline`)
- [ ] AC7 — The overhead of one sandboxed call of the add-two-integers module (instantiate + call + return) has a median at or below the threshold answered by Open question 8. (checked by: `cargo bench --features <feature> --bench wasm_tool_call`, criterion median compared with that threshold)
- [ ] AC8 — Changing a tool's module (as identified by the source chosen in Open question 7) or its declaration changes the node's cache key; nodes without tools keep their current keys, and `ci/baseline.jsonl` still replays to `ci/expected.txt`. (checked by: `tests/wasm_tools.rs::tool_change_changes_key`; `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged; the CI replay, `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0 (`.github/workflows/dag-agent.yml:15-16`))
- [ ] AC9 — More tool calls than `budget.max_tool_calls` fail the node with `NodeError::BudgetExhausted`. (checked by: `tests/wasm_tools.rs::tool_call_limit_is_enforced`)

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: a tool-using node is still one executor call wrapped by `CachedExecutor` (`src/replay/mod.rs:178-183`). On a hit nothing runs: neither the model nor any tool.
- Same inputs + same cache → same outputs: the key must cover what the tool can affect (module hash and declaration), or a changed tool replays a stale answer (AC8). Without WASI clock, random and file access, a tool is a deterministic function of its arguments, given the same module and the same fuel.
- Cache format: any new fields are optional on read so `ci/baseline.jsonl` keeps replaying; keys of tool-less nodes stay byte-identical.
- "Do NOT add `unsafe`" / "No `unsafe` without a `// SAFETY:` comment": the embedding must not need `unsafe` in dag-agent's own code.
- `tokio::spawn` closures stay `Send`; WASM execution is CPU-bound and must not block the async runtime's worker threads.
- Lightweight goal: met only through the off-by-default feature (AC1, AC2).

## Risks and catches

- One cache entry stores only the node's final response (`src/replay/mod.rs:24-29`). Recording individual tool calls and results is needed for `--diff` and debugging, not for replay; whether to record them is Open question 3.
- Tool calls happen inside rig's agent loop (`src/nodes/llm.rs:82-92`); the sandbox has to plug in as rig tools, and the turn limit is already derived from `max_tool_calls` (`src/nodes/llm.rs:77-79`). Two limits on the same thing must agree.
- The TUI computes cache keys separately (`src/ui/runner.rs:139-146`); AC8 must hold there too.
- `ToolSpec` uses `deny_unknown_fields` (`src/config/mod.rs:50`); adding fields such as a module path is a config format change that older binaries reject.
- Compiling a WASM module on every call is slow; caching compiled modules adds state that must not affect outputs.
- The planner's prompt forbids tools (`src/planner.rs:28`) and `Planner::validate` does not check them (`src/planner.rs:101-113`); a hand-written TOML with tools on a build without the feature must fail with a clear error, as it does today (`src/nodes/llm.rs:66-71`).

## Open questions

1. Which runtime: wasmtime, or a smaller interpreter (slower, lighter)? This decides the size of the feature build.
2. Which interface do tool modules implement (WASI preview 2 component with a defined WIT interface, or a plain core-module ABI)?
3. Should individual tool calls and results be recorded in the cache file, beyond the final response?
4. Default fuel, memory and per-call time limits, and are they set per tool, per node `budget`, or globally?
5. May a pipeline grant a tool read access to a specific directory (e.g. for the `--input` document), or is everything denied?
6. What is the feature called, and does the published crate (item 06) document it?
7. What identifies a tool's module in the cache key: a hash of the module file's bytes read at run time (the file must then exist during a replay), or a `sha256` declared in the TOML and checked against the file when the tool runs (a config-format change)?
8. What is the acceptable median overhead of one sandboxed tool call, in milliseconds, for AC7?

## How

_Left empty until Status is `Approved`._
