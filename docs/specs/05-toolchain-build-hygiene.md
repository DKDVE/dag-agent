# 05 — Toolchain and build hygiene

**Status:** Ready to merge
**Backlog item:** 05 · **Depends on:** 00's criterion benchmarks, for AC9 only — met: item 00 is `Done` and `benches/core.rs` exists (Decision 05.13) (00's README numbers in turn wait for this item, Decision 00.5)

## What

A new contributor clones the repo and `cargo build` works the first time on Rust 1.97.1 or later, with a clear message naming dag-agent otherwise. The stripped release binary for x86_64 Linux is at most 10 MiB. The TUI becomes a default-on Cargo feature, `tui`, so a build without it pulls in no terminal UI crates. CI runs the same quality gate as a contributor's `/verify` (formatting, clippy, tests and the replay diff) on both the minimum supported Rust and the latest stable.

## Why

- **Problem:**
  - Minimum Rust version: `rig` 0.47.2 (`Cargo.lock:6170-6171`) declares `rust-version = "1.97.1"` (`~/.cargo/registry/src/index.crates.io-*/rig-0.47.2/Cargo.toml:14`). This is the highest `rust-version` of any package in the dependency graph: `cargo metadata --format-version 1 | jq -r '.packages[] | select(.rust_version != null) | .rust_version' | sort -V | tail -1` printed `1.97.1` on 2026-12-18, shared only by `rig-*` crates. It is a *minimum*, not an exact version, so the backlog's "requires 1.97.1 exactly" is wrong: `rustc --version` printed `rustc 1.100.1` on this machine on 2026-12-18, a version newer than 1.97.1 that cargo accepts. (A fresh build on that version was not run for this spec.) On anything older than 1.97.1 cargo refuses to build without `--ignore-rust-version`. dag-agent itself declares no `rust-version` (`Cargo.toml:1-7`) and there is no `rust-toolchain.toml` (checked with `ls` on 2026-12-18), so the error names `rig`, not dag-agent.
  - Dependencies are pinned to major versions, against the CLAUDE.md rule "Pin deps to minor version": `tokio = "1"` (`Cargo.toml:11`), `serde = "1"` (`Cargo.toml:12`), `serde_json = "1"` (`Cargo.toml:13`), `anyhow = "1"` (`Cargo.toml:15`), `thiserror = "2"` (`Cargo.toml:16`), `clap = "4"` (`Cargo.toml:21`), `similar = "2"` (`Cargo.toml:25`), `proptest = "1"` (`Cargo.toml:34`).
  - There is no `[profile.release]` in `Cargo.toml` (lines 1–42). The release binary in `target/release/dag-agent` is 17,743,272 bytes; a copy after `strip` with default flags is 13,700,080 bytes (both by `stat -c %s` / `ls -l`, measured 2026-12-18 on a build dated 2026-12-16, which may predate the latest commit).
  - The TUI crates `ratatui` and `crossterm` are unconditional dependencies (`Cargo.toml:22-23`), so every build and every future library user compiles them.
  - CI only replays the baseline: it installs an unpinned `stable` toolchain (`.github/workflows/dag-agent.yml:13`) and runs the replay and diff (`.github/workflows/dag-agent.yml:15-16`). It does not run `cargo fmt --check`, `cargo clippy` or `cargo test`, and never builds on the minimum Rust version.
- **Who hits it:** first-time contributors; CI; anyone installing the binary; library users who do not want a TUI.
- **Cost of not doing it:** confusing build failures; a binary larger than it needs to be (against the "lightweight" goal); regressions in formatting, lints or tests can merge because CI does not check them; a build on 1.97.1 can break unnoticed.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | Runtime is not the target. `opt-level = "s"` optimises for size and may slow CPU-bound code; measured on 2026-12-18, the replay median was unchanged (3.1 ms over 30 runs), and AC9 records item 00's criterion benchmarks on this profile so any cost on CPU-bound paths is visible. Release *build* time increases with fat LTO and one codegen unit; that is a build cost, not a runtime cost. CI contains it by using the dev profile for tests and clippy and building release only once, for the size check (Decision 05.4). |
| Reliable | + | A declared minimum toolchain, tested in CI alongside latest stable; CI checks fmt, clippy and tests on every pull request; panics in spawned tasks stay recoverable (no `panic = "abort"`, Decision 05.3). |
| Lightweight | + | Stripped release binary at most 10 MiB (7,601,768 bytes measured with the Decision 05.7 profile), down from 13,700,080 bytes stripped today; `--no-default-features` builds without `ratatui` and `crossterm`. |

## Why Rust helps here

Specific and measurable: release-profile settings (LTO, `strip`, `codegen-units`, `opt-level`) shrink the binary with no change to source code or runtime dependencies, and Cargo features remove the TUI crates from the build entirely; both effects are measured in bytes and in `cargo tree` output (AC4, AC7). No comparison with Python is claimed here: Python has `requires-python` for the version check, extras for optional dependencies, and tools such as PyInstaller for single-file builds. Item 00 measures installed size against a Python equivalent.

## Non-goals

- Pinning an exact toolchain with `rust-toolchain.toml` (Decision 05.2).
- `panic = "abort"` in any profile (Decision 05.3).
- Changing the CI baseline or `ci/expected.txt` (a person re-records them).
- Upgrading dependencies to new major versions.
- Cross-compilation or release artefacts for other platforms; the size target is for x86_64 Linux only.

## Acceptance criteria

- [x] AC1 — `Cargo.toml` declares `rust-version = "1.97.1"`, equal to the highest `rust-version` in the dependency graph, and the repo has no `rust-toolchain.toml`. (checked by: `cargo metadata --format-version 1 --no-deps | jq -r '.packages[0].rust_version'` prints `1.97.1`, the same value as the dependency-graph command in Why; `test ! -e rust-toolchain.toml && test ! -e rust-toolchain`) — **Proven by:** `cargo metadata … '.packages[0].rust_version'` prints `1.97.1`; no `rust-toolchain(.toml)`; the full gate passes on Rust 1.97.1 (Measurements, step 6). Commit `0046678`.
- [x] AC2 — Every entry under `[dependencies]` and `[dev-dependencies]` names at least major.minor (no bare `"1"`), and the build resolves the same versions as the current `Cargo.lock`. (checked by: `cargo metadata --format-version 1 --no-deps | jq -r '.packages[0].dependencies[].req' | grep -E '^\^?[0-9]+$'` prints nothing (today it prints 8 lines); `cargo build --locked` exits 0) — **Proven by:** the `jq … | grep -E '^\^?[0-9]+$'` command prints nothing; `cargo build --locked` exits 0 and `git diff master -- Cargo.lock` is empty. Commit `0046678`.
- [x] AC3 — The full gate passes locally: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and the CI replay diff. (checked by: `/verify`, i.e. `.claude/scripts/verify.sh`, exit code 0) — **Proven by:** `bash .claude/scripts/verify.sh` exits 0 on `5f4cae5` and later (fmt, clippy, check without default features, tests, CI replay).
- [x] AC4 — The stripped release binary for x86_64 Linux, built from a clean checkout of the same commit, is at most 10,485,760 bytes (10 MiB), down from 13,700,080 bytes stripped today. (checked by: `cargo build --release && strip -o "$T" target/release/dag-agent && stat -c %s "$T"` with `T=$(mktemp)`, on an x86_64 Linux machine, prints a number ≤ 10485760; the same check runs in CI as the size step) — **Proven by:** 7,824,968 bytes stripped (≤ 10,485,760), from a clean `CARGO_TARGET_DIR` at `cca2233`, and the same size at `ff9dc23` with the `tui` gate (Measurements). CI's `release` job repeats the check.
- [x] AC5 — The release binary still behaves the same: a `--replay` of `ci/baseline.jsonl` prints `ci/expected.txt` byte for byte. (checked by: `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl | diff ci/expected.txt -`) — **Proven by:** step 3's and step 4's release binaries replay `ci/baseline.jsonl` to `ci/expected.txt` with an empty `diff`.
- [x] AC6 — CI runs on every pull request, on two toolchains: exactly 1.97.1 and the latest stable. On each, it runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` in the dev profile, plus the replay diff. The release profile is built in exactly one job, which checks AC4's size limit and runs the replay diff with that release binary. (checked by: the CI log of a pull request shows each step passing on both toolchains and exactly one job compiling with `--release`; manually, a pull request with a deliberate fmt error fails CI) — **Proven by:** pull request [DKDVE/dag-agent#11](https://github.com/DKDVE/dag-agent/pull/11) at `b4b1d67` passed `check (1.97.1)`, `check (stable)` and `release` ([run 50608095983](https://github.com/DKDVE/dag-agent/actions/runs/50608095983)); only `release` builds with `--release`. The deliberate-failure pull request [DKDVE/dag-agent#12](https://github.com/DKDVE/dag-agent/pull/12) failed both `check` jobs at "cargo fmt --check" ([run 50610038510](https://github.com/DKDVE/dag-agent/actions/runs/50610038510)). Decision 05.9.
- [x] AC7 — The `tui` feature exists and is on by default. `cargo build --no-default-features` succeeds and pulls in neither `ratatui` nor `crossterm`; the default build keeps `--ui` working. Without the feature, `--ui` is a usage error with exit code 2. (checked by: `cargo tree -e normal --no-default-features | grep -cE '(ratatui|crossterm) v'` prints `0`; `cargo build --no-default-features` exits 0; existing TUI tests pass with default features; `tests/cli.rs::ui_without_tui_feature_is_rejected` run with `--no-default-features`) — **Proven by:** `tests/cli.rs::ui_without_tui_feature_is_rejected` passes under `cargo test --no-default-features` (exit 2, stderr names `tui`); `cargo tree -e normal --no-default-features` counts 0 with the AC's grep and 0 with the stricter `(ratatui|crossterm|ascii-dag) v` grep CI uses (5 with default features); `cargo build --no-default-features` exits 0; `tests/ui.rs` and `per_node_hashing::tui::*` pass with default features. Commit `ff9dc23`.
- [x] AC8 — The release profile does not set `panic = "abort"`. (checked by: `grep -n 'panic *= *"abort"' Cargo.toml` prints nothing) — **Proven by:** `grep -n 'panic *= *"abort"' Cargo.toml` prints nothing. Commit `cca2233`.
- [x] AC9 — `Cargo.toml` has a `[profile.release]` with `lto = "fat"`, `codegen-units = 1`, `strip = true` and `opt-level = "s"` (Decision 05.7). Item 00's criterion benchmarks (AC1 of item 00) run on this release profile, and their results (median per benchmark, machine, commit and `rustc --version`) are recorded in this spec's "Release-profile benchmarks" section, committed with the item, so the cost of `opt-level = "s"` on CPU-bound paths is visible. (checked by: `grep -A5 '^\[profile.release\]' Cargo.toml` shows the four settings; `cargo bench` exits 0; `grep` in this spec's "Release-profile benchmarks" section finds each benchmark ID that item 00's How defines for its AC1 benchmarks) — **Proven by:** `grep -A5 '^\[profile.release\]' Cargo.toml` shows the four settings; `cargo bench --locked --bench core` exits 0; every benchmark ID is in "Release-profile benchmarks" with before and after medians.

## Constraints from CLAUDE.md

- Determinism and caching: no code path changes. AC5 confirms the release profile changes nothing observable.
- "Pin deps to minor version": this item makes the repo comply.
- Never edit `ci/baseline.jsonl` or `ci/expected.txt`: only the workflow file in `.github/` changes, not `ci/`.
- `panic = "abort"` is excluded (Decision 05.3): a panic in a `spawn_blocking` task (used by `ResponseCache::put`, `src/replay/mod.rs:324-360`) or a spawned task must keep returning a `JoinError` instead of ending the process.

## Risks and catches

- LTO and `codegen-units = 1` slow down release builds. Containment (Decision 05.4): tests and clippy use the dev profile, and CI builds release only once, for the size check, reusing that binary for the release replay diff.
- CI's replay diff today uses `cargo run --release` (`.github/workflows/dag-agent.yml:15`), and items 01, 02, 03 and 07 cite that command in their acceptance criteria. Their command still works; only where CI runs it changes.
- The 17,743,272 and 13,700,080 byte figures in Why were taken from an existing build, not a fresh one; the How must re-measure from a clean build before claiming AC4. Decision 05.7's figures were measured from master `f00bb00`. The 3.1 ms replay median mostly measures start-up (item 00, Risks), which is why AC9 adds the CPU-bound benchmarks. Intended order: item 00's benchmarks land, then this item, then item 00's README numbers (Decision 00.5). The 10 MiB target needs about 23 % off today's stripped size. Measured on 2026-12-18 (Decision 05.7): fat LTO, one codegen unit and `strip` alone gave 10,811,168 bytes, over the limit; adding `opt-level = "s"` gave 7,601,768 bytes. AC9's benchmarks guard against `opt-level = "s"` costing CPU-bound speed unnoticed. Item 00's benchmarks must exist before AC9 can be checked (met: item 00 is `Done`, Decision 05.13).
- New clippy lints on the latest stable can fail CI with `-D warnings` without any change to the code. That is the intended signal, but it can arrive on an unrelated pull request.
- Minor-version pins that are *lower* than what `Cargo.lock` resolves are harmless; pins that are *higher* would force upgrades. AC2 guards this.
- Making the TUI optional touches `src/lib.rs:9` (`pub mod ui`) and `src/main.rs:29` (`use dag_agent::ui`), so both need `#[cfg(feature = "tui")]`. Item 06 later moves `ui` into the binary crate (its Decision R3); the `tui` feature gate moves with it.
- CLAUDE.md says "Rust 1.97.1+" and the README badge says "1.97+" (`README.md:7`) while the text says 1.97.1 (`README.md:33`); the declared `rust-version` makes these agree.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **05.1 Size target:** at most 10 MiB for the stripped release binary on x86_64 Linux.
- **05.2 Toolchain:** no exact pin. `rust-version = "1.97.1"` in `Cargo.toml` is the minimum. CI tests both that minimum and the latest stable.
- **05.3 Panic strategy:** no `panic = "abort"`. It would kill the whole process when one spawned task panics, which a future server mode cannot afford.
- **05.4 CI profile:** CI uses the dev profile for tests and clippy, and builds release only for the size check.
- **05.5 TUI feature:** the TUI becomes a Cargo feature named `tui`, on by default, in this item.
- **05.6 One release build in CI (accepted reading, 2026-12-18):** CI builds the release profile once, in the size-check job, and runs the release replay diff with that same binary (AC6).
- **05.7 Release profile (measured 2026-12-18 on x86_64 Linux from master `f00bb00`):** `[profile.release]` sets `lto = "fat"`, `codegen-units = 1`, `strip = true` and `opt-level = "s"`. The first three alone gave 10,811,168 bytes, over AC4's 10,485,760; adding `opt-level = "s"` gave 7,601,768 bytes, with the replay median unchanged (3.1 ms over 30 runs) and byte-identical output. The AC4 limit stays at 10 MiB. Item 00's criterion benchmarks run on this profile and their results are recorded (AC9).

- **05.8 Benchmarks in CI (answered 2026-12-20, Open question 1):** item 00's comparison runs in the `release` job on that job's own binary. `cargo bench` does not run in CI; AC9's numbers are measured during the build and recorded in this spec.
- **05.9 AC6 (2026-12-20):** AC6 is ticked after the pull request's CI run, as with item 00.
- **05.10 Build without the TUI in `/verify` (2026-12-20):** `.claude/scripts/verify.sh` gets `cargo check --no-default-features --all-targets` as its own step. Clippy and tests without default features stay in CI only. The README note says so.
- **05.11 CI cache (2026-12-20):** the workflow does not cache cargo builds today (`.github/workflows/dag-agent.yml:11-27` has no cache step), so each job gets `Swatinem/rust-cache`.
- **05.12 Strict shell in check steps (approved 2026-12-20, for the build):** every workflow step that checks size or greps output starts with `set -euo pipefail`, so a failing command can never let the check pass. The `! grep` form is replaced, because `set -e` ignores a command negated with `!` and `!` also turns a grep error (exit 2) into success: the step accepts only grep's "no match" exit 1 (`rc=0; grep -qE '…' tree.txt || rc=$?; test "$rc" -eq 1`).
- **05.13 Item 00 dependency (2026-12-20):** item 00 is `Done`, so the AC9 dependency on its benchmarks is met.
- **05.14 Actions pinned by commit SHA (approved 2026-12-20, after the build):** every `uses:` in `.github/workflows/` names a full 40-character commit SHA, with the version as a trailing comment, and `.github/dependabot.yml` has a weekly `github-actions` update so the SHAs get proposed updates. Each action stays on its current major version: the pinned SHA is the latest release of that major, which is also the commit the moving major tag pointed at on 2026-12-20 (`git ls-remote`), so CI runs the same code as before. `actions/checkout` `11d5960a326750d5838078e36cf38b85af677262` (v4.4.0); `dtolnay/rust-toolchain` `d915a31d3cb64096b97269d1c7dd6373c82e7d31` (v1, the same commit as its `master` branch; the repo has no other tags); `Swatinem/rust-cache` `d1527c8f67ef9af357290475d4af4b0fab8f12e0` (v2.9.3); `actions/setup-python` `a26af69be951a213d495a4c3e4e4022e16d87065` (v5.6.0). Newer majors (checkout v7, setup-python v7) are left for Dependabot to propose. Since a SHA pin no longer picks the toolchain by branch name (`@stable`), the `release` job passes `toolchain: stable` as an input.

## Open questions

1. (plan stage, answered: Decision 05.8) Decision 05.6 allows one release build in CI. If item 00's comparison job or AC9's benchmarks (the `bench` profile inherits `release`) run in CI, do they reuse the size-check job's binary, or does AC6's count say which jobs it covers?

## Release-profile benchmarks

`env -u FREELLMAPI_API_KEY -u DAG_AGENT_API_KEY cargo bench --locked --bench core`, criterion's median point estimate (`target/criterion/<id>/new/estimates.json`, `median.point_estimate`). Machine: Intel Core i5-10300H, 8 threads, 7 GiB RAM, WSL2 Linux 6.6.87.2, x86_64. `rustc 1.100.1 (20ddd0171 2026-11-25)`.

| Benchmark | Before: default release profile, commit `82498a7` | After: Decision 05.7 profile, commit `5f4cae5` |
|---|---|---|
| `topological_sort` | 525.1 ns | 445.5 ns |
| `cache_key` | 2,630.9 ns | 2,673.5 ns |
| `replay_pipeline` | 352.9 µs | 210.7 µs |
| `cache_lookup_1000/last` | 584.1 µs | 588.9 µs |
| `cache_lookup_1000/first` | 890.9 µs | 707.0 µs |
| `cache_lookup_1000_v1/last` | 1,140.6 µs | 941.9 µs |
| `cache_lookup_1000_v1/first` | 1,704.2 µs | 1,544.0 µs |

One criterion run per profile on a WSL2 laptop, so differences of a few per cent are within noise. No benchmark got measurably slower with `opt-level = "s"`: `cache_key` is within 2 %, and `replay_pipeline` and the cache lookups were faster, which fat LTO across crates can explain but this run does not prove.

## How

### Design

No source logic changes except the `tui` gate. Each change, and why:

**1. `Cargo.toml` `[package]`: `rust-version = "1.97.1"` (AC1).** Equal to `rig` 0.47.2's declared minimum, the highest in the graph. Cargo then refuses an older toolchain naming dag-agent, not `rig`. No `rust-toolchain.toml` (Decision 05.2).

**2. Minor-version pins (AC2).** Each bare major requirement becomes the major.minor that `Cargo.lock` resolves today, so the floor states what is really built and `--locked` still resolves the same versions:

| Entry | Today | After | Locked version |
|---|---|---|---|
| `tokio` (deps) | `"1"` | `"1.54"` | 1.54.2 |
| `serde` | `"1"` | `"1.0"` | 1.0.230 |
| `serde_json` | `"1"` | `"1.0"` | 1.0.157 |
| `anyhow` | `"1"` | `"1.0"` | 1.0.105 |
| `thiserror` | `"2"` | `"2.0"` | 2.0.21 |
| `clap` | `"4"` | `"4.6"` | 4.6.10 |
| `similar` | `"2"` | `"2.7"` | 2.7.0 |
| `proptest` (dev) | `"1"` | `"1.12"` | 1.12.0 |

No pin is higher than the locked version, so nothing upgrades (Risks). The dev-dependency `tokio = "1.54"` already matches.

**3. `[profile.release]` (AC8, AC9; Decision 05.7):**

```toml
[profile.release]
lto = "fat"
codegen-units = 1
strip = true
opt-level = "s"
```

No `panic` key, so the default `unwind` stays (Decision 05.3). `[profile.bench]` inherits `release`, so `cargo bench` measures this profile with no extra setting (AC9). The dev and test profiles are unchanged (Decision 05.4).

**4. The `tui` feature (AC7; Decision 05.5).**

- `Cargo.toml`: `ratatui`, `crossterm` and `ascii-dag` become `optional = true`; `[features] default = ["tui"]`, `tui = ["dep:ratatui", "dep:crossterm", "dep:ascii-dag"]`. `ascii-dag` is used only by the TUI (`src/ui/widgets.rs:5`; `grep -rn ascii_dag src tests benches` finds nothing outside `src/ui/`), so the What's "pulls in no terminal UI crates" includes it. The `dep:` form keeps the crate names from becoming features of their own, so `tui` is the only public feature.
- `src/lib.rs`: `#[cfg(feature = "tui")] pub mod ui;`. Nothing outside `src/ui/` uses `ui` except `src/main.rs`; `src/ui/` only imports from other modules, never the reverse (checked with `grep -rn 'crate::ui\|ui::' src`, 2026-12-20). The only crate-private item it uses is `nodes::user_message`. The function itself stays used without the feature (`src/nodes/llm.rs:184` calls it), but its re-export `pub(crate) use llm::{format_inputs, user_message};` (`src/nodes/mod.rs:9`) is used only by `src/ui/runner.rs:13`, and `unused_imports` applies to `pub(crate) use`. So the re-export is split: `pub(crate) use llm::format_inputs;` (still used by `src/replay/mod.rs:17`) and `#[cfg(feature = "tui")] pub(crate) use llm::user_message;`. Clippy with `--no-default-features` confirms nothing else is left unused (step 4).
- `src/main.rs`: the `use dag_agent::ui::{self, UiOptions}` line and the `if cli.ui { … ui::run(…) }` block (`src/main.rs:29`, `161-173`) get `#[cfg(feature = "tui")]`. The `--ui` argument stays defined in both builds, so the `conflicts_with_all = [..., "ui", ...]` lists on `--validate`, `--diff` and `--strict` keep naming a real argument; without the feature it is hidden from `--help` with `#[cfg_attr(not(feature = "tui"), arg(hide = true))]`. A new function `reject_ui_without_tui(cli: &Cli)`, `#[cfg(not(feature = "tui"))]`, runs right after `Cli::parse()`: if `cli.ui` is set it calls `Cli::command().error(ErrorKind::InvalidValue, "--ui needs the `tui` feature; this binary was built without it (rebuild with default features)").exit()`. clap's `Error::exit` prints to stderr and exits with code 2 for every non-help error kind, the same code clap uses for other usage errors (`tests/cli.rs:201-210` checks 2 for conflicting flags). It runs before the pipeline is loaded, so a bad `--config` cannot hide it. The imports it needs, `use clap::CommandFactory;` and `use clap::error::ErrorKind;`, carry the same `#[cfg(not(feature = "tui"))]`, so the default build gets no unused-import warning.
- Tests that drive the TUI: `tests/ui.rs` gets a `[[test]] name = "ui"`, `required-features = ["tui"]` entry in `Cargo.toml` (path inferred), so cargo skips it without the feature. This relies on cargo's default `autotests = true`, which keeps discovering the other test files; the plan does not set `autotests`. `tests/per_node_hashing.rs` mixes TUI and non-TUI tests. Moving into one `#[cfg(feature = "tui")] mod tui { use super::*; … }` at the bottom of the file: `CountingExecutor` (lines 129-146, used only by the harness), the `Ui` harness holding `Terminal<TestBackend>` (from line 150), the three TUI tests (`cli_and_tui_write_same_components`, `newer_version_is_refused_by_tui_replay`, `newer_version_blocks_tui_live_run`), and every import only they use: `crossterm` (13), `dag_agent::ui` (19), `ratatui` (20-21), and (no non-TUI test uses them, checked 2026-12-20) `HashMap` (4), `AtomicUsize`/`Ordering` (8), `Arc` (9), `Duration` (10), `async_trait` (12), `NodeSpec` (14) and `NodeError`/`NodeExecutor`/`NodeResponse` (15). Where a `use` line serves both, it is split between the file and the module: line 14 keeps `Dag` (used by `record`, line 80) and `NodeBudget` (used by `new_lines_carry_version_and_components`, line 253) at file level and moves `NodeSpec`; line 15 keeps `engine` at file level (used by `record`, lines 81 and 91) and moves `NodeError`, `NodeExecutor` and `NodeResponse`. The module's `use super::*;` also brings in the file's private `use` items. `cargo clippy --no-default-features --all-targets -- -D warnings` (step 4) proves nothing is left unused. The other tests still run without the feature. Test names change only by the `tui::` prefix.

**5. CI (AC4, AC6; Decisions 05.4, 05.6).** `.github/workflows/dag-agent.yml` keeps `on: pull_request` and `permissions: contents: read`, and gets two jobs:

- `check`, a matrix over `toolchain: ["1.97.1", stable]`, `fail-fast: false`. Steps: checkout; `dtolnay/rust-toolchain` (pinned by SHA, Decision 05.14) with `toolchain: ${{ matrix.toolchain }}` and `components: rustfmt, clippy`; `Swatinem/rust-cache` v2 (keyed per toolchain by default) to contain build time (Decision 05.11); then
  1. `VERIFY_CARGO_FLAGS=--locked bash .claude/scripts/verify.sh`. This is the contributor's `/verify` itself (fmt, clippy, tests, the new `cargo check --no-default-features --all-targets` step, replay diff on the dev build), so the common gate cannot drift apart, and `--locked` fails on lockfile drift (AC2). CI also runs clippy and tests without default features (below), which `/verify` does not (Decision 05.10).
  2. `cargo clippy --locked --no-default-features --all-targets -- -D warnings` and `cargo test --locked --no-default-features --quiet` (AC7: the build without the TUI compiles, lints and runs `ui_without_tui_feature_is_rejected`).
  3. `cargo tree --locked -e normal --no-default-features > tree.txt` as its own step, then a step starting with `set -euo pipefail` that passes only on grep's "no match" exit code: `rc=0; grep -qE '(ratatui|crossterm|ascii-dag) v' tree.txt || rc=$?; test "$rc" -eq 1` (AC7; Decision 05.12). Two steps, so a failing `cargo tree` fails the job, and neither a match nor a grep error can pass.
- `release`, stable only, the one job that compiles with `--release` (Decision 05.6). Steps: checkout; `dtolnay/rust-toolchain` with `toolchain: stable`; `Swatinem/rust-cache` v2; `cargo build --release --locked`; the size step `set -euo pipefail; T=$(mktemp) && strip -o "$T" target/release/dag-agent && size=$(stat -c %s "$T") && echo "stripped release binary: $size bytes" >> "$GITHUB_STEP_SUMMARY" && test "$size" -le 10485760` (AC4); the replay and diff, running the binary just built directly (`target/release/dag-agent --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt`, then `diff ci/expected.txt actual.txt`), so no second build can happen (AC5; the `cargo run --release` form other specs cite gives the same output); then all of item 00's steps (`actions/setup-python`, the `/usr/bin/time` install, the three `bench/compare.py` runs and the `if: always()` summary step, `.github/workflows/dag-agent.yml:17-27`), moved here unchanged, which already read `target/release/dag-agent` and never call cargo (`bench/compare.py:121-127`).

  This answers Open question 1: item 00's comparison steps run in the `release` job and reuse its binary, and `cargo bench` does not run in CI (AC9's numbers are recorded in this spec from a local run), so exactly one job compiles the release profile. The `check` job's `cargo test` does not build `benches/core.rs` (bench targets default to `test = false`), and its `clippy --all-targets` checks benches in the dev/test profile, not release.

**6. `/verify` (Decision 05.10).** `.claude/scripts/verify.sh` gets one step after `cargo clippy`: `step "cargo check --no-default-features" cargo check $flags --no-default-features --all-targets --quiet`, with the same `# shellcheck disable=SC2086` comment as its neighbours, and the final message names it. It catches a build without the TUI that fails to compile (a missing `cfg`, an import used only by the TUI) before CI does; lints and tests without default features stay in CI only. The script's header comment is unchanged.

**7. Docs.** `README.md:7` badge `1.97+` becomes `1.97.1+` to match `README.md:33` and `rust-version`. `README.md` gains two lines: `cargo build --no-default-features` builds without the TUI, and `/verify` checks that it compiles, while CI also lints and tests it (`cargo clippy --no-default-features --all-targets -- -D warnings`, `cargo test --no-default-features`). CLAUDE.md already says 1.97.1+; unchanged.

### Files touched

- `Cargo.toml`: `rust-version`, pins, `[features]`, optional TUI deps, `[profile.release]`, `[[test]] name = "ui"`.
- `src/lib.rs`, `src/main.rs`: `tui` gates and `reject_ui_without_tui`.
- `src/nodes/mod.rs`: the `user_message` re-export gated behind `tui`.
- `tests/cli.rs`: new test. `tests/per_node_hashing.rs`: TUI tests moved into a gated module.
- `.github/workflows/dag-agent.yml`: rewritten as above; every action pinned by commit SHA (Decision 05.14).
- `.github/dependabot.yml`: new, weekly `github-actions` updates (Decision 05.14).
- `.claude/scripts/verify.sh`: one new step.
- `README.md`: badge and two lines.
- This spec: measurements, benchmarks, ticks.

Public API changes: `dag_agent::ui` exists only with the `tui` feature (on by default, so default users see no change). New Cargo feature `tui`. No other public item changes. CLI: unchanged with default features; without them `--ui` is hidden and exits 2.

### Test plan

| AC | Proof |
|---|---|
| AC1 | `cargo metadata --format-version 1 --no-deps \| jq -r '.packages[0].rust_version'` prints `1.97.1`; `test ! -e rust-toolchain.toml && test ! -e rust-toolchain`. Locally, `RUSTUP_TOOLCHAIN=1.97.1 VERIFY_CARGO_FLAGS=--locked bash .claude/scripts/verify.sh` exits 0 (step 6), the same check CI's 1.97.1 job runs. |
| AC2 | The `jq … \| grep -E '^\^?[0-9]+$'` command prints nothing; `cargo build --locked` exits 0; `git diff master -- Cargo.lock` is empty. |
| AC3 | `/verify` exits 0. |
| AC4 | AC4's command on a clean `cargo build --release` prints ≤ 10485760; the number is recorded below. CI's size step repeats it. |
| AC5 | `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl \| diff ci/expected.txt -` prints nothing. |
| AC6 | Not provable locally: needs the CI log of a pull request, which only a person opens. Locally, the workflow is checked with `actionlint` if installed (it is not on this machine today), otherwise by review. Ticked after the pull request's CI run, as with item 00 (Decision 05.9). The AC's manual check, a pull request with a deliberate fmt error failing CI, is also the person's, on that pull request (for example a throwaway commit pushed and then reverted); Claude never pushes. When AC6 is ticked, the spec links or quotes that pull request's CI run. |
| AC7 | New `tests/cli.rs::ui_without_tui_feature_is_rejected`, `#[cfg(not(feature = "tui"))]`: runs the binary with `--config pipeline.toml --ui`, asserts exit code 2 and that stderr contains `tui`. Run by `cargo test --no-default-features --test cli`; `/verify`'s new `cargo check --no-default-features --all-targets` step compiles it. Plus AC7's `cargo tree` count, run as `grep -cE '(ratatui|crossterm|ascii-dag) v'`, a stricter form of the AC's grep that matches CI's step and is recorded as such when AC7 is ticked. It also matches `ratatui-crossterm v` (`Cargo.lock:5847`), a TUI crate that must be gone too, so the count on master today is non-zero by more than two lines; and `cargo build --no-default-features`; `tests/ui.rs` and the `per_node_hashing::tui::*` tests pass with default features. |
| AC8 | `grep -n 'panic *= *"abort"' Cargo.toml` prints nothing. |
| AC9 | `grep -A5 '^\[profile.release\]' Cargo.toml` shows the four keys; `env -u FREELLMAPI_API_KEY -u DAG_AGENT_API_KEY cargo bench --bench core` exits 0; the "Release-profile benchmarks" section lists `topological_sort`, `cache_key`, `replay_pipeline`, `cache_lookup_1000/last`, `cache_lookup_1000/first` (item 00's How, step 1) and also the `cache_lookup_1000_v1/*` pair the bench file has, each with its median. |

No proptest invariants: no algorithm changes. Existing proptests for the topological sort keep running in both CI jobs' `cargo test`.

### Cache format and determinism

Nothing in the cache format, key computation or engine changes. Old `ci/baseline.jsonl` files replay unchanged: AC5 checks it on the release build, and `/verify` on the dev build, on both toolchains in CI. Compiler settings (LTO, `opt-level`) do not change program semantics; the byte-identical replay is the check.

### Binary size and build time

No dependency is added; the build without `tui` removes three (`ratatui`, `crossterm`, `ascii-dag`) and the dependencies only they use. Per CLAUDE.md the plan does not estimate size: step 1 measures the stripped release binary and the clean `cargo build --release` wall time on master before any change, step 3 and step 4 measure them after, and all numbers go in the "Measurements" section below with the commit and `rustc --version`. Release build time is expected to rise with fat LTO and one codegen unit (Risks); it is measured, and contained by CI building release once (Decision 05.4).

### Ordered steps

Branch `feat/05-toolchain-build-hygiene` from `master`. Each step ends with `cargo check` and a commit.

1. **Measure the baseline.** On master, `cargo clean && time cargo build --release`; stripped size by AC4's command; `cargo bench --bench core` medians on the current (default) release profile. Record in "Measurements" and "Release-profile benchmarks" (as the "before" column). Commit `docs(specs): record item 05 baseline measurements`.
2. **Toolchain and pins (AC1, AC2).** `rust-version`, the pin table, README badge. Check: AC1 and AC2 commands, `cargo build --locked`, empty `Cargo.lock` diff. Commit `build: declare rust-version 1.97.1 and pin deps to minor versions`.
3. **Release profile (AC4, AC5, AC8, AC9 first half).** Add `[profile.release]`. Clean release build, time it, AC4 size, AC5 diff; record. Commit `build: size-optimised release profile`.
4. **`tui` feature (AC7).** First the failing test `ui_without_tui_feature_is_rejected`. Before the gate exists, `--ui` reaches `ui::run` (`src/main.rs:166`); with no terminal it fails with exit 1 and a terminal error, not 2. Run that outer `cargo test` as `setsid timeout 30 cargo test --no-default-features --test cli ui_without_tui_feature_is_rejected`: `setsid` removes the controlling terminal, so crossterm cannot fall back to `/dev/tty` and hang (the child's stdin is already null from `Command::output()`). Until `[features]` exists, `cfg(feature = "tui")` raises `unexpected_cfgs`; this is expected and gone by the step's commit. Then the Cargo features, `lib.rs`/`main.rs` gates, the split `src/nodes/mod.rs` re-export, `[[test]] name = "ui"` and the `per_node_hashing` module move. Check: `cargo test` (default), `cargo test --no-default-features`, `cargo clippy --all-targets --no-default-features -- -D warnings`, AC7's `cargo tree` count, `cargo build --no-default-features`. Re-measure the default release size (it should be unchanged by the gate) and record. Commit `feat(build): make the terminal UI a default-on tui feature`. Then add the `verify.sh` step (Design 6) and the two README lines (Design 7), run `/verify`, and commit `build(verify): check the build without default features`.
5. **CI (AC6).** Rewrite the workflow as in Design 5; `actionlint` if available. Commit `ci: run the full gate on Rust 1.97.1 and stable, release build once`.
6. **Minimum toolchain locally.** `rustup toolchain install 1.97.1 --profile minimal -c rustfmt,clippy`, then `RUSTUP_TOOLCHAIN=1.97.1 VERIFY_CARGO_FLAGS=--locked bash .claude/scripts/verify.sh` and the two `--no-default-features` commands. The likely failure is a lint name that exists only on newer toolchains, used in `#[allow]`/`#[expect]`, which raises `unknown_lints` on 1.97.1 and fails `-D warnings`. If the install needs network that is unavailable, say so in the hand-off and leave it to CI. Fix anything it finds in its own commit.
7. **Benchmarks on the new profile (AC9).** `cargo bench --bench core` with the API keys unset; record medians, machine, commit and `rustc --version` next to step 1's numbers. Commit `docs(specs): record release-profile benchmarks`.
8. `/verify`, rust-reviewer on `git diff master...HEAD`, tick proven ACs except AC6 (Decision 05.9), `Ready to merge`.

### Measurements

Same machine and `rustc` as the benchmarks. Clean build: a fresh `CARGO_TARGET_DIR`, `/usr/bin/time -f '%e s' cargo build --release --locked`. Stripped size: AC4's command.

| Commit | Profile | Clean release build | Release binary | Stripped (AC4) |
|---|---|---|---|---|
| `82498a7` (before) | default release | 261.0 s | 18,302,944 bytes | 14,120,640 bytes |
| `cca2233` (step 3) | Decision 05.7 | 198.6 s | 7,824,968 bytes | 7,824,968 bytes (`strip = true` already strips) |
| `ff9dc23` (step 4, default features) | Decision 05.7 | not timed (incremental) | 7,824,968 bytes | 7,824,968 bytes |

Step 6, on `rustc 1.97.1 (8bab26f4f 2026-07-14)` at `5f4cae5`: `RUSTUP_TOOLCHAIN=1.97.1 VERIFY_CARGO_FLAGS=--locked bash .claude/scripts/verify.sh` passed every step, `cargo clippy --locked --no-default-features --all-targets -- -D warnings` exited 0, and `cargo test --locked --no-default-features` passed 246 tests; nothing needed fixing.

Step 3's release binary replays `ci/baseline.jsonl` to `ci/expected.txt` byte for byte (AC5). The clean build was faster, not slower as Risks expected; one run each, so treat the build-time difference as unconfirmed.
