# 07 — WASM sandbox for tools

**Status:** Done
**Backlog item:** 07 · **Depends on:** 01 (`ResponseCache::key_for`, the cache format-version policy, `--diff`'s pairing and reasons, AC4–AC6, and unknown fields ignored, AC10), 06 (README "Optional features" section)

## What

A pipeline node can declare tools that the model may call, each implemented as a WebAssembly component that exports one function, `run(input: string) -> result<string, string>`. dag-agent runs each tool call in a wasmtime sandbox that never has network access, clock or randomness, and has no file access unless the pipeline grants a tool read-only access to folders it lists. Each call is limited to 64 MiB of memory, 2 s of wall-clock time and a fuel budget, and a tool may override these limits in the pipeline TOML. Every tool call and result is recorded in the cache file next to the node's response, so a replay gives the same output without running any tool or model. The contents of granted folders (at most 50 MiB each) are part of the cache key, so editing a file a tool can read gives a new key. The feature is the Cargo feature `wasm-tools`, off by default and documented in the README as experimental, so the standard binary stays as small as it is. When only a node's tools change, `--diff` names the reason `tools changed`, in every build.

## Why

- **Problem:**
  - Tools can be declared but never run: `AgentSpec.tools` exists (`src/config/mod.rs:168-169`) with only a name and description (`src/config/mod.rs:200-205`), and `RigNodeExecutor` rejects any node that declares one with "tool `…` has no implementation" (`src/nodes/llm.rs:178-183`). The planner is told not to give nodes tools (`src/planner/mod.rs:67`).
  - `budget.max_tool_calls` (`src/config/mod.rs:213-214`) only sets rig's turn limit (`src/nodes/llm.rs:188-190`); it never applies to a real tool.
  - Tools are not part of the cache key (`src/replay/mod.rs:224-247`). As soon as tools can run, changing a node's tools would not change its key, and a replay would return a response produced with different tools.
- **Who hits it:** pipeline authors who need agents to compute, look things up in provided data, or transform text deterministically; library users.
- **Cost of not doing it:** agents can only produce text from their prompt; anything requiring computation is left to the model's guesswork. Running tools as native code or shell commands instead would give a model-controlled process full access to the host.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | Default build unchanged. With the feature, a tool call adds sandbox overhead: at most 5 ms once warm and at most 150 ms for the first call per run, for a small Rust tool (AC7, amended 2026-12-21); replays run no tools. Loading a pipeline that grants folders hashes their contents, at most 50 MiB per folder, also on `--validate` and `--replay`. |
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

- [x] AC1 — The default build contains no WebAssembly runtime. (checked by: `cargo tree -e normal | grep -c wasmtime` prints `0`; `cargo tree -e normal --features wasm-tools | grep -c wasmtime` prints at least `1`) — **Proven by:** the two commands print `0` and `32`; the CI job repeats the check.
- [x] AC2 — The default release binary's size changes by less than 1 % compared with the commit before this item. (checked by: `stat -c %s target/release/dag-agent` on both commits) — **Proven by:** 7,837,960 bytes on `master`, 7,877,704 at `f8f5bb8`: 39,744 bytes more, 0.51 % (Measurements).
- [x] AC3 — With `wasm-tools` enabled, a node with one tool (a component implementing `run` that adds two integers given as text) completes a run against a mock model that calls the tool once; the final output contains the tool's result. A component whose `run` returns `err(…)` gives the model that error text as the tool result. (checked by: `cargo test --features wasm-tools --test wasm_tools -- tool_call_round_trip tool_error_is_returned_to_model`, 2 passed) — **Proven by:** `tests/wasm_tools.rs`: `tool_call_round_trip`, `tool_error_is_returned_to_model`
- [x] AC4 — Limits, with defaults: a tool that loops forever is stopped by its fuel limit; one that grows memory past 64 MiB is stopped by the memory limit; one that sleeps in a host-call-free busy loop with fuel set very high is stopped at 2 s wall-clock time (± 200 ms). Each time the node fails with a `NodeError` naming the tool and the limit. A tool whose TOML sets a memory limit of 128 MiB may grow to 100 MiB without being stopped. (checked by: `tests/wasm_tools.rs::runaway_tool_is_stopped`, `tests/wasm_tools.rs::memory_limit_is_enforced`, `tests/wasm_tools.rs::wall_clock_limit_is_enforced`, `tests/wasm_tools.rs::limits_can_be_overridden_per_tool`) — **Proven by:** `tests/wasm_tools.rs`: `runaway_tool_is_stopped`, `memory_limit_is_enforced`, `wall_clock_limit_is_enforced`, `limits_can_be_overridden_per_tool`, on the laptop and on the reference runner ([CI run 50748764088](https://github.com/DKDVE/dag-agent/actions/runs/50748764088/attempts/1), at `dd0ba23`, and [CI run 50752664581](https://github.com/DKDVE/dag-agent/actions/runs/50752664581), at `8cd5c2a`), where the two timed tests ran one at a time after the others (2 passed, 28 filtered out). There too, the default fuel of 5,000,000,000 stops a runaway loop before the 2 s clock, so it stays (Design 5).
- [x] AC5 — Host access: by default, a tool that tries to open a file, read the clock, get random bytes or open a socket gets an error, not access. When the TOML grants a tool read-only access to folder `F`, the tool can read a file inside `F`, cannot read a file outside `F` (including through `..` or a symlink pointing out of `F`), and cannot create, write or delete anything inside `F`. (checked by: `tests/wasm_tools.rs::sandbox_denies_host_access`, `tests/wasm_tools.rs::granted_folder_is_read_only`, `tests/wasm_tools.rs::granted_folder_does_not_leak`) — **Proven by:** `tests/wasm_tools.rs`: `sandbox_denies_host_access`, `granted_folder_is_read_only`, `granted_folder_does_not_leak`
- [x] AC6 — Recording: the cache line of a tool-using node records each tool call in order, with the tool's name, its input and its result (ok or err). (checked by: `tests/wasm_tools.rs::tool_calls_are_recorded`) — **Proven by:** `tests/wasm_tools.rs`: `tool_calls_are_recorded`
- [x] AC7 — Overhead per call of a realistic tool, the committed Rust-built add-two-integers fixture `tests/fixtures/tools/add.wasm` (instantiate + call + return; the first call also includes compiling the component): median at most 5 ms once warm, and at most 150 ms for the first call per run. (checked by: `cargo bench --features wasm-tools --bench wasm_tool_call`, two criterion benchmarks, `warm` and `cold`, both with that fixture, medians compared with 5 ms and 150 ms; the `cold` case starts a fresh engine per iteration) (amended by the person 2026-12-21, Decision 07.15) (where the first-call limit applies, and what happens above it: Decision 07.16, 2026-12-21) — **Proven by:** medians on the reference runner, 2 cores, of 0.08 ms warm and 48.2 ms for the first call ([CI run 50748764088](https://github.com/DKDVE/dag-agent/actions/runs/50748764088/attempts/1), at `dd0ba23`), and of 0.09 ms and 82.6 ms ([CI run 50752664581](https://github.com/DKDVE/dag-agent/actions/runs/50752664581), at `8cd5c2a`); both within the limits (Decision 07.16). Laptop numbers are under Measurements.
- [x] AC8 — Replay: replaying a run that used tools, with the mock model stopped and the `.wasm` file left in place (its hash is part of the key, Decision 07.7), prints the same output byte for byte, makes 0 model requests and 0 tool calls (counted by an instrumented host). (checked by: `tests/wasm_tools.rs::tool_run_replays_offline`) — **Proven by:** `tests/wasm_tools.rs`: `tool_run_replays_offline`
- [x] AC9 — Key: the SHA-256 of a tool's `.wasm` file, computed when the pipeline loads, is part of its node's cache key, together with the tool's declaration (name, description, limits and granted folders) and, for each granted folder, the SHA-256 of its contents: its files' relative paths in sorted order plus each file's bytes. Changing one byte of the `.wasm` file, any of those declaration fields, one byte of a file in a granted folder, or adding, removing or renaming a file there changes the key; changing only a file's modification time does not; nodes without tools keep their current keys, and `ci/baseline.jsonl` still replays to `ci/expected.txt`. A missing `.wasm` file fails at load time, naming the file. (checked by: `tests/wasm_tools.rs::tool_change_changes_key`, `tests/wasm_tools.rs::folder_content_changes_key`, `tests/wasm_tools.rs::mtime_does_not_change_key`, `tests/wasm_tools.rs::missing_module_fails_at_load`; `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged; the CI replay, `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0 (`.github/workflows/dag-agent.yml:71-72`)) — **Proven by:** `tests/wasm_tools.rs`: `tool_change_changes_key`, `folder_content_changes_key`, `mtime_does_not_change_key`, `missing_module_fails_at_load`; `src/replay/mod.rs::tests::key_is_sha256_of_all_fields`, unchanged; the release build replays `ci/baseline.jsonl` to `ci/expected.txt`.
- [x] AC9a — `tools_hash` and the `tools changed` reason: every cache line written for a node with tools carries an optional `tools_hash` field, the SHA-256 of everything AC9 adds to the key for that node (each tool's `.wasm` hash, its declaration and its granted folders' content hashes); lines for nodes without tools have no such field, and every line stays at format version 1 (Decision 01.11). When two runs of a node differ in `tools_hash`, or only one side has it, `--diff` prints the node once and names `tools changed` as the reason, alongside any of item 01's components that also changed, followed by a unified diff of the two responses; no note is printed on stderr and the exit code is 1. Cases tested: only the `.wasm` file differs; only one file inside a granted folder differs; only the tool's description differs. (checked by: `tests/wasm_tools.rs::diff_names_tools_changed`, one case per change, with `--features wasm-tools`; `tests/wasm_tools.rs::tool_less_lines_have_no_tools_hash`) — **Proven by:** `tests/wasm_tools.rs`: `diff_names_tools_changed`, `tool_less_lines_have_no_tools_hash`
- [x] AC9b — `--diff` output does not depend on build features: a build without `wasm-tools` gives byte-identical stdout, stderr and exit code to a build with it for the same two cache files, and names `tools changed` when `tools_hash` differs or only one side has it (Decision 07.14). The comparison of `tools_hash` is compiled in every build. (checked by: `tests/wasm_tools.rs::diff_names_tools_changed_in_every_build`, not gated on the feature, run by plain `cargo test` and again by `cargo test --features wasm-tools`; two cases with hand-written version-1 lines, one where `tools_hash` differs and one where only one side has it; each run asserts the same literal expected stdout naming `tools changed`, empty stderr and exit code 1) — **Proven by:** `tests/wasm_tools.rs`: `diff_names_tools_changed_in_every_build`, in both builds.
- [x] AC10 — More tool calls than `budget.max_tool_calls` fail the node with `NodeError::BudgetExhausted`. (checked by: `tests/wasm_tools.rs::tool_call_limit_is_enforced`) — **Proven by:** `tests/wasm_tools.rs`: `tool_call_limit_is_enforced`
- [x] AC11 — A pipeline that declares a tool, run on a build without `wasm-tools`, fails with an error naming the tool and the `wasm-tools` feature. (checked by: `cargo test --test wasm_tools -- tools_need_the_feature`, without `--features`; the test is compiled only when `wasm-tools` is off) — **Proven by:** `tests/wasm_tools.rs`: `tools_need_the_feature`, in the default build.
- [x] AC12 — A granted folder whose files total more than 52,428,800 bytes (50 MiB) fails at load time (`--validate` exits non-zero) with an error naming the folder and the limit; one of exactly 50 MiB loads. (checked by: `tests/wasm_tools.rs::oversized_folder_is_rejected`, `tests/wasm_tools.rs::folder_at_limit_loads`) — **Proven by:** `tests/wasm_tools.rs`: `oversized_folder_is_rejected`, `folder_at_limit_loads`
- [x] AC13 — The README's "Optional features" section (created by item 06) lists `wasm-tools`, off by default, marked experimental. (checked by: `grep -n 'wasm-tools' README.md` prints a line inside that section containing "experimental") — **Proven by:** `README.md`, "Optional features": the `wasm-tools` row says off and "Experimental".

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: a tool-using node is still one executor call wrapped by `CachedExecutor` (`src/replay/mod.rs:570-594`). On a hit nothing runs: neither the model nor any tool.
- Same inputs + same cache → same outputs: the key covers the module hash, the declaration and the contents of granted folders (AC9), so a changed tool or input file does not replay a stale answer. Modification times are excluded, so the same files give the same key on every machine, including CI. Without clock, randomness or network, a tool is a deterministic function of its input, its module and the files it is granted.
- Cache format: the recorded tool calls are an optional field on read, and lines stay at cache format version 1 (Decision 01.11), so `ci/baseline.jsonl` keeps replaying and binaries built before this item still read its caches; keys of tool-less nodes stay byte-identical.
- Adding tool data to the key (AC9) is not a change in the meaning of an existing field under Decision 01.11: no earlier binary can have cached a response for a node with tools, since it rejects such a node before any call (`src/nodes/llm.rs:178-183`), so every existing key keeps its meaning.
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
- Tool calls happen inside rig's agent loop (`src/nodes/llm.rs:191-224`); the sandbox has to plug in as rig tools, and the turn limit is already derived from `max_tool_calls` (`src/nodes/llm.rs:188-190`). Two limits on the same thing must agree (AC10).
- The TUI computes cache keys separately today (`src/ui/runner.rs:151`); item 01 replaces both call sites with `ResponseCache::key_for` (its Decision 01.10), so the AC9 fields are added there once and hold for the TUI too. (resolved by item 01; checked 2026-12-21)
- `ToolSpec` uses `deny_unknown_fields` (`src/config/mod.rs:199`); adding a module path, limits and granted folders is a config format change that older binaries reject.
- Compiling a component on every call is slow; caching compiled components adds state that must not affect outputs. AC7's cold case bounds the first call.
- The fuel default is not set yet: Decision 07.4 leaves it to the plan, which must calibrate it on the reference machine and state the number before AC4 can be checked against it.
- The planner's prompt forbids tools (`src/planner/mod.rs:67`) and `Planner::validate` does not check them (`src/planner/mod.rs:355-371`); a hand-written TOML with tools on a build without the feature must fail with an error that names the `wasm-tools` feature (AC11); today's error (`src/nodes/llm.rs:178-183`) is raised when the node runs and does not name a feature.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **07.1 Runtime:** wasmtime, behind the Cargo feature.
- **07.2 Interface:** a WIT interface with one function: `run(input: string) -> result<string, string>`.
- **07.3 Recording:** every tool call is recorded in the cache file; replay needs it for determinism.
- **07.4 Limits:** defaults per call: 64 MiB memory, 2 s wall-clock time, and a fuel limit calibrated in the plan. Each tool can override them in the pipeline TOML.
- **07.5 File access:** none by default. A tool may be given read-only access to folders listed explicitly in the TOML. Never write access.
- **07.6 Feature name:** `wasm-tools`, off by default.
- **07.7 Module identity:** the SHA-256 of the `.wasm` file, computed when the pipeline loads. Not a hash declared in the TOML.
- **07.8 Overhead:** per tool call, excluding the tool's own work: under 5 ms once warm, under 50 ms for the first call (cold instantiation). (first-call limit raised to 150 ms by Decision 07.15, 2026-12-21)
- **07.9 Documentation (answered 2026-12-18):** document `wasm-tools` in the README under "Optional features", marked experimental.
- **07.10 Granted folders in the key (answered 2026-12-18):** add the SHA-256 of each granted folder's contents (sorted relative paths plus file bytes) to the key. A granted folder is capped at 50 MiB in total; a bigger folder is a load-time error. Modification times are not used: they differ between machines and would break CI replays.
- **07.11 Dependency on item 06 (accepted 2026-12-18):** this item depends on 06, which creates the README "Optional features" section that AC13 adds `wasm-tools` to.
- **07.12 Cache format version (answered 2026-12-18, Decision 01.11):** this item adds only optional fields to cache lines and stays at format version 1.
- **07.13 `--diff` reason for tools (answered 2026-12-18, revised the same day):** add an optional `tools_hash` field to cache lines; the cache stays at version 1 (Decision 01.11). `--diff` reports `tools changed` when `tools_hash` differs. Item 01's five recorded components are unchanged; its general `changed (reason unknown)` rule (Decision 01.13) covers any key change no recorded component explains.
- **07.14 `tools changed` in every build (answered 2026-12-18):** every build names `tools changed` when `tools_hash` differs, with or without the `wasm-tools` feature. The comparison needs no WebAssembly runtime, and `--diff` output must not depend on build features.
- **07.15 First-call limit (answered 2026-12-21):** the person approved raising AC7's first-call limit from 50 ms to 150 ms, because the 441-byte hand-written tool it would have been measured with did not represent real tools. Both limits are measured with a small Rust tool committed as a fixture. *Rejected alternative:* caching compiled modules on disk. Loading serialized native code needs `unsafe`, and a tampered cache file would run outside the sandbox.
- **07.16 Where AC7's first-call limit applies (answered 2026-12-21):** the 150 ms limit applies on the reference CI runner (`ubuntu-latest`, 2 cores). If the CI measurement exceeds 150 ms, the limit is not raised and the job is not re-run until it passes: work stops and the numbers, laptop and CI, are reported to the person, who decides.

## Open questions

1. (plan stage) The default fuel limit per call (Decision 07.4).
2. (plan stage) How folder hashing treats symlinks and empty directories, and the exact relative-path form of granted folders in the key (Risks).

## How

### What a prototype showed (2026-12-21)

A throwaway prototype outside the repository (discarded; nothing committed) ran two real Rust tools, built for `wasm32-wasip2`, and one hand-written component on wasmtime 48.0.12 and 51.0.2, and drove rig 0.47.2's agent loop against a local mock server. Machine: Intel i5-10300H, 8 threads, WSL2; host code built on Rust 1.97.1 with this repository's release profile. Findings this plan relies on:

- **Sandbox.** Reads outside a granted folder (`..`, a symlink out of it, an absolute symlink) and every write, create and delete inside it return "Operation not permitted" to the tool. A symlink to a file inside the folder can be read.
- **WASI shows tools things no key covers**, unless the host changes them: file times (`stat`), inode-derived numbers (`metadata-hash`, link count) and the order of `read-directory`, which depends on the filesystem. Overriding six functions of `wasi:filesystem/types` hid these in the prototype. Two more were found in review, from wasmtime-wasi's source, and were not prototyped: `stat` gives a directory's size, which also depends on the filesystem, and `is-same-object` tells hard links from copies (Design 3 and 5).
- **Denied imports.** wasmtime 48's `Linker::define_unknown_imports_as_traps` refuses real Rust components ("instance export `pollable` has the wrong type"). Defining the denial stubs ourselves works on 48 (Design 5).
- **Rust's `HashMap::new()` asks for random bytes**, so a tool that uses it is stopped. Tools must use `BTreeMap` or a fixed-seed hasher. The README says so (Design 9).
- **Cold start is compile time.** Engine, linking, instantiation and the call itself take under 0.5 ms together; compiling takes the rest and grows with the tool's code:

  | Component | Size | Cold (fresh engine, compile, call) | Warm call |
  |---|---|---|---|
  | add, hand-written | 441 bytes | 1.9 ms | not measured |
  | add, Rust `std` | 51.6 kB | 37 ms | 0.05 ms |
  | file/limit probe, Rust `std` | 198 kB | 127 ms | 0.08 ms |

  These need wasmtime's `parallel-compilation` feature: on 51.0.2, the Rust add took 110 ms without it and 46 ms with it. Fewer cores than 8 will be slower.
- **Fuel per second** on this machine: 15.0 G for an empty loop, 9.9 G for bulk copies, 3.1 G for divisions, 0.4 G for cache-missing memory reads. Counting the words of a 1 MiB text into a `BTreeMap` took 174 M fuel.
- **rig.** Calls of one reply run one after the other, in order (`tool_concurrency` defaults to 1). A tool's `Err` reaches the model as the tool result. An `on_outcome` hook returning `OutcomeAction::stop` ends the run before another model request. A call to an undeclared tool fails the run; arguments that are not a JSON object are answered by rig without reaching the tool.
- **Dependencies.** The default build's dependency tree is unchanged (242 crates, 0 lines naming wasmtime); with the feature it has 315. `Cargo.lock` only gains entries (801 to 860). The packaged crate grew from 161,430 to 165,495 bytes, before this item's own source, against item 06's limit of 204,800.

### Design

**1. Dependencies and feature (`Cargo.toml`).** `wasm-tools = ["dep:wasmtime", "dep:wasmtime-wasi"]`, not in `default`. Both optional, `default-features = false`:
- `wasmtime = "48.0"` with `std`, `runtime`, `cranelift`, `component-model`, `parallel-compilation`.
- `wasmtime-wasi = "48.0"` with `p2`.

48 and not the newest (52): every 12th wasmtime release gets security fixes for 24 months, the others for 2 (`docs/stability-release.md` in wasmtime's repository), and this crate is a security boundary. 52 also needs Rust 1.98, above our 1.97.1; 48 needs 1.95. Patches arrive with `cargo update -p wasmtime -p wasmtime-wasi`.

**2. Config (`src/config/tools.rs`, new; `ToolSpec` moves there and stays exported from `config`).**

```toml
[[nodes.tools]]
name = "add"
description = "Adds two integers given as text, e.g. \"2 3\"."
module = "tools/add.wasm"        # relative to the pipeline file, or absolute
folders = ["data/prices"]        # optional, read-only
limits = { fuel = 5_000_000_000, memory_mib = 64, timeout_ms = 2000 }  # optional; these are the defaults
```

- `ToolSpec` gains `module: PathBuf`, `folders: Vec<String>`, `limits: ToolLimits`, and a private `loaded: Option<LoadedTool>` that serde skips. `ToolSpec::new(name, description, module)` builds one in code. `ToolLimits { fuel: u64, memory_mib: u32, timeout_ms: u64 }` has `deny_unknown_fields` and the defaults above.
- `Dag::validate` also checks, without touching the disk: tool names are unique in a node and match `[A-Za-z0-9_-]{1,64}` (the form OpenAI-compatible endpoints accept); limits are at least 1, `memory_mib` at most 4096, `timeout_ms` at most 3,600,000; each folder is a relative path with `/` separators, and no folder is listed twice in a tool.
- **Folder paths in the key (Open question 2).** The path as declared, with `.` components, repeated `/` and a trailing `/` removed; `..` is kept as written, and a path with nothing left (`.`) stays `.`. The duplicate check compares cleaned paths. It is relative to the pipeline file, so the key is the same on every machine. An absolute path or a `\` is a load-time error. The tool sees the folder under this same path.
- New `Dag::load_tools(&mut self, base: &Path)`, called by `Dag::from_toml` with the pipeline file's directory. For each tool it hashes the `.wasm` file and each granted folder and stores `LoadedTool` (crate-private, read by `replay` and `nodes` through a `pub(crate)` accessor) `{ module path, module hash, folders: [host path, declared path, hash] }`. It does not keep the module's bytes. Each distinct folder is hashed once. `Dag::parse` still reads nothing, so `plan --refine` needs neither the files nor the feature.
- In a build without the feature, `load_tools` fails on the first tool: ``node `a`: tool `add` needs the `wasm-tools` feature; rebuild with `--features wasm-tools` `` (AC11). It tests `cfg!(feature = "wasm-tools")`, so the code after it is compiled and linted in every build and removed as unreachable from the default one.

**3. Folder hash (Open question 2; `src/config/tools.rs`).** Walk the folder without following symlinks and collect one entry per file, symlink and empty directory. Sort by relative path (`/`-separated UTF-8, compared as bytes). The digest is the SHA-256 of, per entry: a kind byte (`F`, `L`, `D`), the path's length (u64, little-endian), the path, and 32 bytes: the SHA-256 of the file's bytes, of the link's target text, or of nothing.
- *Symlinks* are recorded by target and never followed. A target inside the folder is hashed as its own file; one outside is refused by the sandbox. Either way the tool's view is covered.
- *Empty directories* are included because a tool can list them. Git does not store them, so a checkout without one misses the cache: a visible miss instead of a stale answer.
- *Hard links:* two files of a tool's granted folders that are the same file on disk are a load-time error naming both, since a tool can tell them from copies and the hash cannot. A folder inside another granted folder of the same tool is refused first, with its own message ("folder `data/prices` is inside `data`"). The hard-link check exists on Unix only; on Windows it is a known limit.
- A granted folder that is itself a symlink is followed; its own target is not part of the key, only its contents are.
- A name or link target that is not UTF-8, any other file type, or an unreadable file is a load-time error naming the path.
- The files' sizes are summed during the walk, before any content is read, and counted again while hashing: above 52,428,800 bytes is `ConfigError::FolderTooLarge` (AC12).

**4. Key and cache (`src/replay/mod.rs`).**
- `tools_hash` is the SHA-256 of `dag-agent-tools-v1`, then for each tool in declared order: name, description, module hash, the three effective limits, and the number of folders with each path and hash. Each field is preceded by its length, so no two declarations share an encoding. A limit written out with its default value gives the same hash as leaving it out.
- `ResponseCache::key` does not change. `ResponseCache::key_for` returns `key(…)` for a node without tools, and otherwise the hex SHA-256 of that key, `|tools|` and `tools_hash`. The TUI builds its keys there too (`src/ui/runner.rs:151`). Tools that were never loaded are a `NodeError::ValidationError`, which names the feature in a build without it.
- `CacheKey` and `CacheEntry` gain `tools_hash: Option<String>`; `CacheEntry` and `NodeResponse` gain `tool_calls: Vec<ToolCall>`. Both are left out of a line when absent or empty, and default on read. `ToolCall { name, input, result }` lives in `src/engine/mod.rs` next to `ServedBy`, and `ToolResult` is written as `{"ok": "…"}` or `{"err": "…"}`.
- The hex and SHA-256 helpers move from `src/replay/mod.rs` to a private `src/hash.rs`, since `config` needs them too.

**5. Sandbox (`src/nodes/wasm/mod.rs` and `host.rs`, new, compiled only with the feature).** `WasmTools` is a cheap-to-clone handle holding one `Engine` (created on first use), the compiled components by module hash, and a count of started calls, read with `WasmTools::calls()` (AC8's instrumented host).
- **Engine settings:** fuel and epoch interruption on; NaN bits canonical; relaxed SIMD off; wasm threads not compiled in. The same call then gives the same result on every machine.
- **`prepare(tools)`** runs before the node's first model request, in `spawn_blocking`. It reads each `.wasm` file, checks it against the loaded hash, compiles those exact bytes and checks that `run` has the WIT signature. A bad or changed module therefore fails the node before any tokens are spent.
- **Linked imports:** `wasi:io`, `wasi:cli` (no arguments or environment, closed stdin, output discarded) and `wasi:filesystem`. `stat` and `stat-at` return no times, a link count of 1, and size 0 for a directory. `metadata-hash` and `metadata-hash-at` return 1, 2, 3… in the order the tool first sees each file. `read-directory` and `read-directory-entry` return entries sorted by name.
- **Everything else is denied by default.** For each other `wasi:` interface the component imports, every function becomes a stub that stops the tool, and so fails the node, with `access denied: wasi:clocks/wall-clock@…#now`, and shared resource types map to wasmtime's own so linking succeeds. An import outside `wasi:` fails in `prepare`. A component can therefore import a clock and run, as Rust's `std` does, as long as it never calls it.
- **`call(tool, input)`** starts a fresh store and instance per call, so no state passes between calls. It runs in `spawn_blocking`, not on an async worker thread. Granted folders are preopened with `FsPerms::ReadOnly`.
- **Fuel (Open question 1): 5,000,000,000 per call.** That is 0.33 s of an empty loop on the machine above, so fuel, which is reproducible, stops a runaway loop before the 2 s clock even on a machine 5 times slower. It is about 28 MiB of the word count above. Loops dominated by memory misses reach 2 s first. Decision 07.4 asks for the reference machine (an `ubuntu-latest` runner, Decision 00.3), which I cannot run: AC4's test in the new CI job confirms the number there. If fuel does not stop the loop first on that runner, I lower the default and record the new number here. CI runs only after the person pushes, so AC4 stays unticked at `Ready to merge` until they share that run, as in item 00 (Decision 00.9).
- **Memory:** a `ResourceLimiter` adds up all memories and tables of the call and stops it above the limit, instead of letting `memory.grow` return -1.
- **Wall clock:** the timer starts when the call starts running, not when it is queued. On expiry the async side sets that call's stop flag and increments the engine's epoch; every running call's epoch callback checks its own flag, so only the expired call stops. A call reads its flag once more after setting its epoch deadline and before entering the component, so a stop that arrives during start-up is not lost. A guard does the same when the node's future is dropped, so a cancelled node does not leave a tool running. No ticker thread is needed.

| What happened | Result |
|---|---|
| `run` returned `err(text)` | the model gets `text` as the tool result; the node goes on |
| fuel or memory limit | `NodeError::BudgetExhausted`: ``tool `x` exceeded its fuel limit of 5000000000`` / ``… its memory limit of 64 MiB`` |
| wall-clock limit | `NodeError::Timeout`: ``tool `x` exceeded its time limit of 2000 ms`` |
| denied import, panic, `exit`, other trap | `NodeError::ValidationError`: ``tool `x` failed: …`` with the cause |

No new `NodeError` variant is needed.

**6. The agent loop (`src/nodes/llm.rs`).**
- Each tool becomes a rig `DynamicTool` whose arguments are `{"input": string}`. A missing or non-string `input` is answered with an error the model can correct, without running the tool.
- Each *attempt* gets its own agent and call log. A retry or a fallback provider starts the conversation again, so only the calls of the attempt that produced the response are recorded. A call with a bad `input` is recorded with the arguments' JSON text as its input and the error as its result; a call rig answers itself (arguments that are not a JSON object) never reaches the log and is not recorded.
- **`max_tool_calls` (AC10):** the log counts calls, those with a bad `input` included. The call after the last allowed one does not run and fails the node with `BudgetExhausted`. rig's turn limit stays at `max_tool_calls + 1`: one reply can hold several calls, so the turn limit alone would let too many through. The turn limit trips first only when the model keeps sending calls that rig answers itself; that is `BudgetExhausted` too (`src/nodes/llm.rs:364`).
- A fatal tool error is stored in the log and an `on_outcome` hook stops the run. The attempt returns it as its value, not as a rig error, so `src/nodes/retry.rs` and `src/nodes/failover.rs` do not change and it is never retried.
- **Files that change during a run:** if the attempt made at least one tool call, the granted folders are hashed again, in `spawn_blocking`, before the response is returned. This costs a live node with tool calls up to 50 MiB of hashing per granted folder; replays do not pay it. A difference fails the node ("folder `data/prices` changed since the pipeline was loaded; load it again"), so a response made from new files is never stored under the old key.
- `RigNodeExecutor` holds a `WasmTools`; `with_wasm_tools` replaces it. `src/main.rs` and `src/ui/` need no change. Nodes without tools take the same path as today.

**7. `--diff` (`src/diff.rs`, every build).** `reasons` adds `tools changed` last when `tools_hash` differs or only one side has it, and `write_diff` also reports a node when only `tools_hash` differs. No feature check. As for every other reason, a line of version 0 or without `components` gets none (`src/diff.rs:144-148`): the node is then reported as `~ changed` only.

**8. Planner (`src/planner/mod.rs`).** A generated pipeline could now name a module and grant itself folders. `Planner::validate` rejects any tool (`ConfigError::GeneratedTool`), and `validate_refinement` rejects a tool that is not identical to one the same node has in the input file. This enforces the prompt's existing rule (`src/planner/mod.rs:67`) the way `GeneratedProvider` does for providers. A refined pipeline saved to another directory (the default is `generated.toml` in the current one) still has its tools' relative paths, which then point elsewhere; loading it fails on the missing file, and the README says to save it next to the original.

**9. README.** `wasm-tools` in the "Optional features" table (off, experimental), and a subsection with the TOML above, the first-call cost (compiling, once per tool and run, longer for larger tools), and the folder rules (relative paths, symlinks, empty directories, 50 MiB; a folder must not hold the run's own cache file). The cache-key row, the `--diff` paragraph (`README.md:147`), project structure and roadmap are updated.

A separate section, `## Writing a tool`, has the WIT text below, how to build a tool in Rust, and what a tool may use (P8). It states that tools get no clock, randomness or network by default, that no setting in this version grants them, and that a call to one fails the node. It then says that Rust's default `HashMap` therefore fails, because it seeds its hasher with random bytes, and shows the fixed-seed form:

```rust
use std::collections::{hash_map::DefaultHasher, HashMap};
use std::hash::BuildHasherDefault;

type FixedMap<K, V> = HashMap<K, V, BuildHasherDefault<DefaultHasher>>;

fn run(input: String) -> Result<String, String> {
    let mut counts: FixedMap<&str, u64> = FixedMap::default();
    for word in input.split_whitespace() {
        *counts.entry(word).or_insert(0) += 1;
    }
    Ok(counts.len().to_string())
}
```

`FixedMap::new()` does not compile, because `new` exists only for the default hasher; the README says to use `default()`. `HashSet` takes the same hasher, and `BTreeMap` needs none. The prototype showed the default map failing; the fixed-seed form was not run there, so the build tests it (`fixed_seed_hashmap_works`).

The WIT text:

```wit
package dag-agent:tool@0.1.0;

world tool {
  export run: func(input: string) -> result<string, string>;
}
```

**10. CI (`.github/workflows/dag-agent.yml`).** A new job `wasm-tools` on Rust 1.97.1 runs `cargo clippy --locked --features wasm-tools --all-targets -- -D warnings`, `cargo test --locked --features wasm-tools --quiet`, and both halves of AC1. `/verify` does not change, so contributors who never touch tools do not compile wasmtime.

### Files touched

- **New:** `src/config/tools.rs`, `src/hash.rs`, `src/nodes/wasm/mod.rs`, `src/nodes/wasm/host.rs`, `tests/wasm_tools.rs`, `benches/wasm_tool_call.rs`, `tests/fixtures/tools/` (below).
- **Changed:** `Cargo.toml`, `Cargo.lock`, `src/lib.rs` (private `mod hash`), `src/config/mod.rs`, `src/config/error.rs`, `src/engine/mod.rs`, `src/nodes/mod.rs`, `src/nodes/llm.rs`, `src/replay/mod.rs`, `src/diff.rs`, `src/planner/mod.rs`, `src/planner/planner_tests.rs`, `src/planner/refinement_tests.rs`, `tests/common/mod.rs` (a `MockServer` reply that asks for tool calls), `tests/nodes.rs`, `README.md`, `.github/workflows/dag-agent.yml`, this spec, `docs/specs/README.md`.
- **Not touched:** `ci/baseline.jsonl`, `ci/expected.txt`, `src/nodes/retry.rs`, `src/nodes/failover.rs`, `src/ui/`.
- **Existing tests that change:** `tests/nodes.rs::rig_rejects_tools_without_implementation` (the error now names the feature, or says the tool was not loaded) and the `src/config/mod.rs` unit test that parses a tool without a module (`:582-618`).

**Test fixtures.** In `tests/fixtures/tools/`, two Rust tools with their sources: `add.wasm` (51.6 kB in the prototype; source in `add/`), the small tool that AC3 and AC7 use, and `probe.wasm` (198 kB; source in `probe/`). The probe is a real `std` program, so AC5 exercises the WASI calls a real tool makes. The compiled files are committed so that tests need no wasm toolchain; each tool's `Cargo.lock` is committed too, and a README there gives the build commands, the Rust version and the SHA-256 of each. Those commands pass a `--target-dir` outside the repository, so building leaves no untracked files. The crate's `include` list keeps them out of the package. The prototype itself was deleted, so the build recreates `add` from this body, the code that was measured, with `wit-bindgen = "0.57"` and the release settings `opt-level = "s"`, `lto = true`, `strip = true`:

```rust
fn run(input: String) -> Result<String, String> {
    let mut numbers = input
        .split_whitespace()
        .map(|x| x.parse::<i64>().map_err(|e| format!("{x}: {e}")));
    match (numbers.next(), numbers.next()) {
        (Some(a), Some(b)) => Ok((a? + b?).to_string()),
        _ => Err("give two integers".into()),
    }
}
```

**Public API changes** (0.x; the first breaks code that builds a `ToolSpec`, and the new `ConfigError` variants break exhaustive matches)
- `config::ToolSpec`: new fields, one of them private, so it is built with `ToolSpec::new` and no longer with a struct literal. In TOML, `module` is now required; no pipeline with a tool could run before.
- New: `config::ToolLimits`, `Dag::load_tools`, five `ConfigError` variants (`ToolsUnavailable`, `InvalidTool`, `ToolFile`, `FolderTooLarge`, `GeneratedTool`), `engine::{ToolCall, ToolResult}`, the fields on `NodeResponse`, `CacheEntry` and `CacheKey`.
- With the feature only: `nodes::WasmTools` (`new`, `call`, `calls`) and `RigNodeExecutor::with_wasm_tools`.

### Test plan

Tests are in `tests/wasm_tools.rs` unless named otherwise. Async tests use `#[tokio::test]` and `common::MockServer`, extended with a reply that asks for tool calls.

| AC | Checked by |
|---|---|
| AC1 | the two `cargo tree` commands; also in the CI job |
| AC2 | `stat -c %s target/release/dag-agent` on `master` and on the branch |
| AC3 | `tool_call_round_trip` (`add.wasm`; the second request carries the result), `tool_error_is_returned_to_model` |
| AC4 | `runaway_tool_is_stopped`, `memory_limit_is_enforced`, `wall_clock_limit_is_enforced`, `limits_can_be_overridden_per_tool` |
| AC5 | `sandbox_denies_host_access`, `granted_folder_is_read_only`, `granted_folder_does_not_leak` |
| AC6 | `tool_calls_are_recorded`: two calls in one reply, one ok and one err, in order |
| AC7 | `cargo bench --features wasm-tools --bench wasm_tool_call`: `warm`, and `cold` with a new `WasmTools` per iteration, compile included; both use the Rust-built `add.wasm`, medians at most 5 ms and 150 ms. Criterion does not fail on a limit, so the build compares the medians and records them, with the machine, in this spec. Its `[[bench]]` entry has `harness = false` and `required-features = ["wasm-tools"]`, so default builds skip it |
| AC8 | `tool_run_replays_offline`: the server is stopped, output is equal, `WasmTools::calls()` is 0 |
| AC9 | `tool_change_changes_key`, `folder_content_changes_key`, `mtime_does_not_change_key`, `missing_module_fails_at_load`; `src/replay/mod.rs::tests::key_is_sha256_of_all_fields`, unchanged; the CI replay |
| AC9a | `diff_names_tools_changed`, `tool_less_lines_have_no_tools_hash` |
| AC9b | `diff_names_tools_changed_in_every_build`, not gated on the feature; its hand-written lines include `components`, without which no reason is printed |
| AC10 | `tool_call_limit_is_enforced`: over the limit within one reply and across replies; exactly at the limit passes |
| AC11 | `tools_need_the_feature`, compiled only without the feature; also with `--validate` |
| AC12 | `oversized_folder_is_rejected`, `folder_at_limit_loads` (sparse files) |
| AC13 | `grep -n 'wasm-tools' README.md`; for the section P8 adds, `grep -n '^## Writing a tool' README.md` prints one line |

Tests for this plan's own decisions:
- `file_times_and_order_are_hidden`: `stat` shows no time, a directory's size is 0, and a listing is sorted.
- `fixed_seed_hashmap_works`: the probe uses the `HashMap` form the README recommends, and its default form fails the node.
- `changed_folder_fails_the_node`: a file edited between load and the tool call.
- `retry_records_only_the_last_attempt`: a 503 after the first tool call.
- `invalid_module_fails_before_any_request`: the server sees 0 requests.
- `cancelled_node_stops_its_tool`: the node's own timeout ends a tool that has a longer limit.
- Unit tests in `src/config/tools.rs` for each load-time error, symlinks, hard links, nested grants and empty directories; in `planner_tests.rs` and `refinement_tests.rs` for Design 8.
- Proptests in `src/config/tools.rs`: the folder hash does not depend on the order files are created in; changing any one path, byte or kind changes it; cleaning a path twice equals cleaning it once.

### Cache format and determinism

- `ci/baseline.jsonl` has no tool-using nodes, so its keys are computed exactly as today and it replays to `ci/expected.txt`. No new baseline is needed.
- Lines stay at format version 1. Older binaries ignore `tools_hash` and `tool_calls` (item 01, AC10). `tests/per_node_hashing.rs::diff_ignores_unknown_fields` already gives both sides the same `tools_hash` and keeps passing.
- On a hit neither a model nor a tool runs, and nothing is compiled: `CachedExecutor` answers before `RigNodeExecutor` is reached.
- The wasmtime version is not in the key, as rig's is not. An upgrade can change how much fuel a call uses, which affects live runs near a limit, never replays.

### Binary size and build time

The build records the stripped release binary before (`master`) and after, for default features and for `--features wasm-tools`, under "Measurements" in this spec, with the wall time of a clean `cargo build --release` for each. AC2 applies to the default build. CI's 10 MiB limit (item 05, AC4) also applies to the default build only.

### Ordered steps

Each step: the failing test first, then the code, `cargo check` with and without `--features wasm-tools`, one Conventional Commit.

1. `git switch -c feat/07-wasm-tool-sandbox`; Status `In progress`; record the "before" sizes and build time on `master`. `docs(specs): start item 07`.
2. Move the hash helpers to `src/hash.rs`; no behaviour change. `refactor(replay): share the SHA-256 helpers`.
3. Dependencies, the feature and AC1's commands. `build: add the optional wasm-tools feature`.
4. `src/config/tools.rs`: TOML fields, validation, folder hash, `load_tools`, errors (AC11, AC12, missing module, proptests). `feat(config): declare and hash WASM tools`.
5. `tools_hash` and `tool_calls` in the key and the cache line (AC9, the "no field" half of AC9a). `feat(replay): key and record tool use`.
6. `--diff` (AC9a, AC9b). `feat(diff): name changed tools`.
7. Planner rejections. `feat(planner): refuse generated tools`.
8. Fixtures (the probe has a default-`HashMap` and a fixed-seed mode), then `WasmTools` with imports, denials and filesystem overrides (AC5, `file_times_and_order_are_hidden`). `feat(nodes): run WASM tools in a sandbox`.
9. Fuel, memory, wall clock and cancellation, tested through `WasmTools::call`. `feat(nodes): limit each tool call`.
10. The `MockServer` tool-call reply, then the agent loop (AC3, AC4 through a node, AC6, AC8, AC10, retries, changed folders, `cancelled_node_stops_its_tool`, `fixed_seed_hashmap_works`, `invalid_module_fails_before_any_request`). `feat(nodes): let models call WASM tools`.
11. Benchmark (AC7). `bench: time a WASM tool call`.
12. README: "Optional features" (AC13), `--diff`, cache key, project structure, roadmap. `docs(readme): document wasm-tools`.
13. README: the "Writing a tool" section (P8). `docs(readme): explain how to write a tool`.
14. CI job. `ci: lint and test the wasm-tools feature`.
15. `/verify`, plus clippy and tests with the feature; "after" sizes; the package size against 204,800 bytes; rust-reviewer; tick the criteria; Status `Ready to merge`. `docs(specs): item 07 ready to merge`.

### Decisions on the plan (2026-12-21)

Recorded from the person's answers.

- **P1 — First-call limit (changed).** AC7 is measured with the small Rust tool, for both the warm and the first call, with limits of 5 ms and 150 ms (Decision 07.15). That tool took 37 ms on 8 threads here, and 110 ms when compiled on one thread (measured on wasmtime 51.0.2). Larger tools take longer (127 ms for the 198 kB probe). The cost is paid once per tool and run, before the first model request, and never on replay. Compiled modules are not cached on disk: that alternative is rejected, for the reasons in Decision 07.15.
- **P2 — wasmtime 48, not the newest,** for its 24 months of security fixes.
- **P3 — Absolute folder paths are rejected,** so that caches replay on other machines.
- **P4 — Empty directories count in the folder hash, and hard links are refused** (Design 3). The price is a cache miss after a git checkout that drops an empty directory.
- **P5 — `max_tool_calls` counts per attempt.** A retry after a 503 starts from zero; otherwise a provider error could use up the tool budget.
- **P6 — The planner refuses tools it was not given** (Design 8). This is the one change outside the acceptance criteria.
- **P7 — A 198 kB compiled test tool is committed,** with its source, so that tests need no wasm toolchain.
- **P8 — A denied clock, random, or socket call fails the node.** The tool cannot catch it and go on, so a tool that uses Rust's default `HashMap` never works. Accepted, with one addition: the README gets a "Writing a tool" section that says so and shows a fixed-seed hasher (Design 9, step 13).
- **P9 — The fuel default was calibrated on a laptop,** not on the reference machine; CI confirms it (Design 5).

P2 to P7 and P9 were accepted as written.

### Measurements

Machine: Intel i5-10300H, 8 threads, WSL2; rustc 1.100.1 (20ddd0171 2026-11-25). Clean `cargo build --release --locked`, one build at a time, 2026-12-21.

| Build | Stripped binary | Clean build |
|---|---|---|
| `master` (`abc7da5`), default | 7,837,960 bytes | 180 s |
| `f8f5bb8`, default | 7,877,704 bytes (+0.51 %) | 155 s |
| `f8f5bb8`, `--features wasm-tools` | 16,215,264 bytes | 371 s |

The default build compiles no new crate, so its shorter time is noise. Packaged crate: 191,128 bytes at `f8f5bb8`, about 191,180 with the README's size note added; limit 204,800. `cargo package --list` shows no file from `tests/`, so no fixture needed excluding.

AC7, medians, with `add.wasm` (51.6 kB):

| Run | Warm (limit 5 ms) | First call (limit 150 ms) |
|---|---|---|
| Laptop, 8 threads, at `c7fb998` | 0.13 ms | 30.2 ms |
| Laptop, 8 threads, at `f8f5bb8` | 0.20 ms | 44.2 ms |
| Laptop, held to 2 threads, at `c7fb998` | not measured | 53.0 ms |
| CI runner (`ubuntu-latest`, 2 cores), rustc 1.97.1, at `dd0ba23` | 0.08 ms | 48.2 ms |
| The same, at `8cd5c2a` ([CI run 50752664581](https://github.com/DKDVE/dag-agent/actions/runs/50752664581)) | 0.0943 ms | 82.59 ms |

The two laptop runs differ by about half; the cause was not investigated. The CI numbers decide the first-call limit (Decision 07.16): 48.2 ms and 82.59 ms are within 150 ms. They are from the summaries of the `wasm-tools` job. The two commits differ only in `docs/specs/`, so the gap is not from the code; its cause was not investigated.

### Notes from the build (2026-12-21)

- **Departure from the plan: stopping a call uses a helper thread.** Design 5 says "No ticker thread is needed". Without one there was a race: a call checking its flag because another call was stopped could miss its own stop and run on to its fuel limit. A stopped call that has not ended yet now gets a short-lived thread that advances the epoch every 10 ms until it has. Calls that end by themselves start no thread. `src/nodes/wasm/mod.rs::tests::calls_stopped_together_all_stop` widens the race with a `#[cfg(test)]` pause: it failed 5 of 5 runs without the fix and passed 5 of 5 with it.
- **Open files are limited.** A call with more than 256 files, folders and listings open at once fails the node (`src/nodes/wasm/host.rs::tests::open_files_are_limited`). Otherwise a tool could use up the process's descriptors, and would see an error that depends on the machine.
- **CI also runs the AC7 benchmark,** report only, because Decision 07.16 needs that number. Only `runaway_tool_is_stopped` and `wall_clock_limit_is_enforced` run one at a time there; on the laptop held to 2 cores, the test step took about 45 s without compiling. On the CI runner the tests took about 46 s, and the whole step about 4.5 minutes with compiling.
- **Changes from the plan's details:** `wasmtime-wasi-io` is a third direct optional dependency (it was already compiled as a dependency of the others). The filesystem overrides are one typed wrapper. The agent loop is in a file of its own, `src/nodes/wasm/agent.rs`. Steps 8 and 9 are one commit, as are 12 and 13. Every node now builds its agent once per attempt. `probe.wasm` is 213 kB. `cancelled_node_stops_its_tool` drops the node's future instead of waiting for its timeout.
- **Review:** the rust-reviewer found nothing blocking. Six of its seven findings were fixed in `f8f5bb8`; the seventh, that tool time counts towards an attempt's time, is documented in the README. One of the fixes, linking a tool that imports `wasi:http`, is covered by `tests/wasm_tools.rs::http_request_is_denied` with a third committed fixture, `http.wasm`: the tool runs, and its request fails the node with `access denied: wasi:http/types@…`. CI needs no WebAssembly toolchain for it; only rebuilding a fixture does.
