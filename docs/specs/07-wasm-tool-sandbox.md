# 07 — WASM sandbox for tools

**Status:** In review
**Backlog item:** 07 · **Depends on:** 01 (`ResponseCache::key_for`, the cache format-version policy, `--diff`'s pairing and reasons, AC4–AC6, and unknown fields ignored, AC10), 06 (README "Optional features" section)

## What

A pipeline node can declare tools that the model may call, each implemented as a WebAssembly component that exports one function, `run(input: string) -> result<string, string>`. dag-agent runs each tool call in a wasmtime sandbox that never has network access, clock or randomness, and has no file access unless the pipeline grants a tool read-only access to folders it lists. Each call is limited to 64 MiB of memory, 2 s of wall-clock time and a fuel budget, and a tool may override these limits in the pipeline TOML. Every tool call and result is recorded in the cache file next to the node's response, so a replay gives the same output without running any tool or model. The contents of granted folders (at most 50 MiB each) are part of the cache key, so editing a file a tool can read gives a new key. The feature is the Cargo feature `wasm-tools`, off by default and documented in the README as experimental, so the standard binary stays as small as it is. When only a node's tools change, `--diff` names the reason `tools changed`, in every build.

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
| Faster | 0 | Default build unchanged. With the feature, a tool call adds sandbox overhead: under 5 ms once warm and under 50 ms for the first (cold) call (AC7); replays run no tools. Loading a pipeline that grants folders hashes their contents, at most 50 MiB per folder, also on `--validate` and `--replay`. |
| Reliable | + | Tools run with bounded fuel, memory (64 MiB) and time (2 s) per call; failures surface as node errors. Every tool call is recorded and replayable; a changed file in a granted folder can no longer replay a stale answer. |
| Lightweight | − (contained) | wasmtime is large. Cache lines of tool-using nodes also carry a 64-character `tools_hash` (AC9a); other lines are unchanged. **Containment:** it lives behind the `wasm-tools` Cargo feature, off by default; the default build has no WASM runtime in its dependency tree and the same binary size within 1 % (AC1, AC2). Cache lines of tool-using nodes grow by the recorded calls; lines of other nodes do not. |

## Why Rust helps here

Specific: wasmtime is written in Rust and embeds in-process as a library, with fuel metering and memory limits per call and no separate runtime process. Python can also embed wasmtime through bindings, so the difference is an in-process sandbox with no FFI layer and no interpreter in the single binary, not capability. Nothing here makes the LLM call itself faster.

## Non-goals

- Native (non-WASM) tools, shell commands or HTTP tools.
- Granting network access, write access or clock and randomness to tools.
- A tool registry or package manager for WASM modules.
- Letting the planner generate pipelines with tools.
- A smaller interpreter as an alternative runtime (Decision 07.1).
- A core-module ABI; only the WIT interface of Decision 07.2.

## Acceptance criteria

- [ ] AC1 — The default build contains no WebAssembly runtime. (checked by: `cargo tree -e normal | grep -c wasmtime` prints `0`; `cargo tree -e normal --features wasm-tools | grep -c wasmtime` prints at least `1`)
- [ ] AC2 — The default release binary's size changes by less than 1 % compared with the commit before this item. (checked by: `stat -c %s target/release/dag-agent` on both commits)
- [ ] AC3 — With `wasm-tools` enabled, a node with one tool (a component implementing `run` that adds two integers given as text) completes a run against a mock model that calls the tool once; the final output contains the tool's result. A component whose `run` returns `err(…)` gives the model that error text as the tool result. (checked by: `cargo test --features wasm-tools --test wasm_tools -- tool_call_round_trip tool_error_is_returned_to_model`, 2 passed)
- [ ] AC4 — Limits, with defaults: a tool that loops forever is stopped by its fuel limit; one that grows memory past 64 MiB is stopped by the memory limit; one that sleeps in a host-call-free busy loop with fuel set very high is stopped at 2 s wall-clock time (± 200 ms). Each time the node fails with a `NodeError` naming the tool and the limit. A tool whose TOML sets a memory limit of 128 MiB may grow to 100 MiB without being stopped. (checked by: `tests/wasm_tools.rs::runaway_tool_is_stopped`, `tests/wasm_tools.rs::memory_limit_is_enforced`, `tests/wasm_tools.rs::wall_clock_limit_is_enforced`, `tests/wasm_tools.rs::limits_can_be_overridden_per_tool`)
- [ ] AC5 — Host access: by default, a tool that tries to open a file, read the clock, get random bytes or open a socket gets an error, not access. When the TOML grants a tool read-only access to folder `F`, the tool can read a file inside `F`, cannot read a file outside `F` (including through `..` or a symlink pointing out of `F`), and cannot create, write or delete anything inside `F`. (checked by: `tests/wasm_tools.rs::sandbox_denies_host_access`, `tests/wasm_tools.rs::granted_folder_is_read_only`, `tests/wasm_tools.rs::granted_folder_does_not_leak`)
- [ ] AC6 — Recording: the cache line of a tool-using node records each tool call in order, with the tool's name, its input and its result (ok or err). (checked by: `tests/wasm_tools.rs::tool_calls_are_recorded`)
- [ ] AC7 — Overhead per call of the add-two-integers component (instantiate + call + return, excluding its own work): median under 5 ms once warm, and under 50 ms for the first call in a process (cold instantiation). (checked by: `cargo bench --features wasm-tools --bench wasm_tool_call`, two criterion benchmarks, `warm` and `cold`, medians compared with 5 ms and 50 ms; the `cold` case starts a fresh engine per iteration)
- [ ] AC8 — Replay: replaying a run that used tools, with the mock model stopped and the `.wasm` file left in place (its hash is part of the key, Decision 07.7), prints the same output byte for byte, makes 0 model requests and 0 tool calls (counted by an instrumented host). (checked by: `tests/wasm_tools.rs::tool_run_replays_offline`)
- [ ] AC9 — Key: the SHA-256 of a tool's `.wasm` file, computed when the pipeline loads, is part of its node's cache key, together with the tool's declaration (name, description, limits and granted folders) and, for each granted folder, the SHA-256 of its contents: its files' relative paths in sorted order plus each file's bytes. Changing one byte of the `.wasm` file, any of those declaration fields, one byte of a file in a granted folder, or adding, removing or renaming a file there changes the key; changing only a file's modification time does not; nodes without tools keep their current keys, and `ci/baseline.jsonl` still replays to `ci/expected.txt`. A missing `.wasm` file fails at load time, naming the file. (checked by: `tests/wasm_tools.rs::tool_change_changes_key`, `tests/wasm_tools.rs::folder_content_changes_key`, `tests/wasm_tools.rs::mtime_does_not_change_key`, `tests/wasm_tools.rs::missing_module_fails_at_load`; `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged; the CI replay, `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0 (`.github/workflows/dag-agent.yml:15-16`))
- [ ] AC9a — `tools_hash` and the `tools changed` reason: every cache line written for a node with tools carries an optional `tools_hash` field, the SHA-256 of everything AC9 adds to the key for that node (each tool's `.wasm` hash, its declaration and its granted folders' content hashes); lines for nodes without tools have no such field, and every line stays at format version 1 (Decision 01.11). When two runs of a node differ in `tools_hash`, or only one side has it, `--diff` prints the node once and names `tools changed` as the reason, alongside any of item 01's components that also changed, followed by a unified diff of the two responses; no note is printed on stderr and the exit code is 1. Cases tested: only the `.wasm` file differs; only one file inside a granted folder differs; only the tool's description differs. (checked by: `tests/wasm_tools.rs::diff_names_tools_changed`, one case per change, with `--features wasm-tools`; `tests/wasm_tools.rs::tool_less_lines_have_no_tools_hash`)
- [ ] AC9b — `--diff` output does not depend on build features: a build without `wasm-tools` gives byte-identical stdout, stderr and exit code to a build with it for the same two cache files, and names `tools changed` when `tools_hash` differs or only one side has it (Decision 07.14). The comparison of `tools_hash` is compiled in every build. (checked by: `tests/wasm_tools.rs::diff_names_tools_changed_in_every_build`, not gated on the feature, run by plain `cargo test` and again by `cargo test --features wasm-tools`; two cases with hand-written version-1 lines, one where `tools_hash` differs and one where only one side has it; each run asserts the same literal expected stdout naming `tools changed`, empty stderr and exit code 1)
- [ ] AC10 — More tool calls than `budget.max_tool_calls` fail the node with `NodeError::BudgetExhausted`. (checked by: `tests/wasm_tools.rs::tool_call_limit_is_enforced`)
- [ ] AC11 — A pipeline that declares a tool, run on a build without `wasm-tools`, fails with an error naming the tool and the `wasm-tools` feature. (checked by: `cargo test --test wasm_tools -- tools_need_the_feature`, without `--features`; the test is compiled only when `wasm-tools` is off)
- [ ] AC12 — A granted folder whose files total more than 52,428,800 bytes (50 MiB) fails at load time (`--validate` exits non-zero) with an error naming the folder and the limit; one of exactly 50 MiB loads. (checked by: `tests/wasm_tools.rs::oversized_folder_is_rejected`, `tests/wasm_tools.rs::folder_at_limit_loads`)
- [ ] AC13 — The README's "Optional features" section (created by item 06) lists `wasm-tools`, off by default, marked experimental. (checked by: `grep -n 'wasm-tools' README.md` prints a line inside that section containing "experimental")

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: a tool-using node is still one executor call wrapped by `CachedExecutor` (`src/replay/mod.rs:178-183`). On a hit nothing runs: neither the model nor any tool.
- Same inputs + same cache → same outputs: the key covers the module hash, the declaration and the contents of granted folders (AC9), so a changed tool or input file does not replay a stale answer. Modification times are excluded, so the same files give the same key on every machine, including CI. Without clock, randomness or network, a tool is a deterministic function of its input, its module and the files it is granted.
- Cache format: the recorded tool calls are an optional field on read, and lines stay at cache format version 1 (Decision 01.11), so `ci/baseline.jsonl` keeps replaying and binaries built before this item still read its caches; keys of tool-less nodes stay byte-identical.
- Adding tool data to the key (AC9) is not a change in the meaning of an existing field under Decision 01.11: no earlier binary can have cached a response for a node with tools, since it rejects such a node before any call (`src/nodes/llm.rs:66-71`), so every existing key keeps its meaning.
- `--diff` (item 01) explains a key change through five recorded components, and Decision 01.3 leaves tools out of them. This item records the optional `tools_hash` (AC9a) so a tools-only change is named `tools changed`; without it, item 01's general rule would report `changed (reason unknown)`. Lines written before this item have no `tools_hash`, and older binaries ignore the field (item 01 AC10).
- "Do NOT add `unsafe`" / "No `unsafe` without a `// SAFETY:` comment": the embedding must not need `unsafe` in dag-agent's own code.
- `tokio::spawn` closures stay `Send`; WASM execution is CPU-bound and must not block the async runtime's worker threads.
- Lightweight goal: met only through the off-by-default feature (AC1, AC2).

## Risks and catches

- Folder hashing must give the same digest on every machine: relative paths need one separator (`/`) and one byte encoding, and the How must say how it treats symlinks and empty directories inside a granted folder. A file that cannot be read at load time is a load-time error, like an oversized folder.
- The granted folders' paths are part of the declaration in the key (AC9). An absolute path would give different keys on different machines and break CI replays, the same problem Decision 07.10 avoids for mtimes; the How must put paths into the key relative to the pipeline file. A missing granted folder fails at load time, like a missing `.wasm` file.
- Hashing at load time means a granted folder must be present and unchanged for a `--replay` to hit, even though a replay runs no tool. That is the intent (Decision 07.10), but it makes caches of tool-using pipelines less portable than others.
- The 2 s wall-clock limit depends on machine speed: a tool near the limit may finish on one machine and be stopped on another. Live outputs may therefore differ between machines; replays do not, since they run no tools.
- Hashing at load time (Decision 07.7) means `--validate` and `--replay` also need every `.wasm` file present and readable, even though a replay runs no tool.
- Tool calls happen inside rig's agent loop (`src/nodes/llm.rs:82-92`); the sandbox has to plug in as rig tools, and the turn limit is already derived from `max_tool_calls` (`src/nodes/llm.rs:77-79`). Two limits on the same thing must agree (AC10).
- The TUI computes cache keys separately today (`src/ui/runner.rs:139-146`); item 01 replaces both call sites with `ResponseCache::key_for` (its Decision 01.10), so the AC9 fields are added there once and hold for the TUI too.
- `ToolSpec` uses `deny_unknown_fields` (`src/config/mod.rs:50`); adding a module path, limits and granted folders is a config format change that older binaries reject.
- Compiling a component on every call is slow; caching compiled components adds state that must not affect outputs. AC7's cold case bounds the first call.
- The fuel default is not set yet: Decision 07.4 leaves it to the plan, which must calibrate it on the reference machine and state the number before AC4 can be checked against it.
- The planner's prompt forbids tools (`src/planner.rs:28`) and `Planner::validate` does not check them (`src/planner.rs:101-113`); a hand-written TOML with tools on a build without the feature must fail with an error that names the `wasm-tools` feature (AC11); today's error (`src/nodes/llm.rs:66-71`) is raised when the node runs and does not name a feature.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **07.1 Runtime:** wasmtime, behind the Cargo feature.
- **07.2 Interface:** a WIT interface with one function: `run(input: string) -> result<string, string>`.
- **07.3 Recording:** every tool call is recorded in the cache file; replay needs it for determinism.
- **07.4 Limits:** defaults per call: 64 MiB memory, 2 s wall-clock time, and a fuel limit calibrated in the plan. Each tool can override them in the pipeline TOML.
- **07.5 File access:** none by default. A tool may be given read-only access to folders listed explicitly in the TOML. Never write access.
- **07.6 Feature name:** `wasm-tools`, off by default.
- **07.7 Module identity:** the SHA-256 of the `.wasm` file, computed when the pipeline loads. Not a hash declared in the TOML.
- **07.8 Overhead:** per tool call, excluding the tool's own work: under 5 ms once warm, under 50 ms for the first call (cold instantiation).
- **07.9 Documentation (answered 2026-12-18):** document `wasm-tools` in the README under "Optional features", marked experimental.
- **07.10 Granted folders in the key (answered 2026-12-18):** add the SHA-256 of each granted folder's contents (sorted relative paths plus file bytes) to the key. A granted folder is capped at 50 MiB in total; a bigger folder is a load-time error. Modification times are not used: they differ between machines and would break CI replays.
- **07.11 Dependency on item 06 (accepted 2026-12-18):** this item depends on 06, which creates the README "Optional features" section that AC13 adds `wasm-tools` to.
- **07.12 Cache format version (answered 2026-12-18, Decision 01.11):** this item adds only optional fields to cache lines and stays at format version 1.
- **07.13 `--diff` reason for tools (answered 2026-12-18, revised the same day):** add an optional `tools_hash` field to cache lines; the cache stays at version 1 (Decision 01.11). `--diff` reports `tools changed` when `tools_hash` differs. Item 01's five recorded components are unchanged; its general `changed (reason unknown)` rule (Decision 01.13) covers any key change no recorded component explains.
- **07.14 `tools changed` in every build (answered 2026-12-18):** every build names `tools changed` when `tools_hash` differs, with or without the `wasm-tools` feature. The comparison needs no WebAssembly runtime, and `--diff` output must not depend on build features.

## Open questions

1. (plan stage) The default fuel limit per call (Decision 07.4).
2. (plan stage) How folder hashing treats symlinks and empty directories, and the exact relative-path form of granted folders in the key (Risks).

## How

_Left empty until Status is `Approved`._
