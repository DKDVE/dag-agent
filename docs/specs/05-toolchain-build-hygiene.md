# 05 — Toolchain and build hygiene

**Status:** In review
**Backlog item:** 05 · **Depends on:** 00's criterion benchmarks, for AC9 only (00's README numbers in turn wait for this item, Decision 00.5)

## What

A new contributor clones the repo and `cargo build` works the first time on Rust 1.97.1 or later, with a clear message naming dag-agent otherwise. The stripped release binary for x86_64 Linux is at most 10 MiB. The TUI becomes a default-on Cargo feature, `tui`, so a build without it pulls in no terminal UI crates. CI runs the same quality gate as a contributor's `/verify` (formatting, clippy, tests and the replay diff) on both the minimum supported Rust and the latest stable.

## Why

- **Problem:**
  - Minimum Rust version: `rig` 0.47.2 (`Cargo.lock:6167-6168`) declares `rust-version = "1.97.1"` (`~/.cargo/registry/src/index.crates.io-*/rig-0.47.2/Cargo.toml:14`). This is the highest `rust-version` of any package in the dependency graph: `cargo metadata --format-version 1 | jq -r '.packages[] | select(.rust_version != null) | .rust_version' | sort -V | tail -1` printed `1.97.1` on 2026-12-18, shared only by `rig-*` crates. It is a *minimum*, not an exact version, so the backlog's "requires 1.97.1 exactly" is wrong: `rustc --version` printed `rustc 1.100.1` on this machine on 2026-12-18, a version newer than 1.97.1 that cargo accepts. (A fresh build on that version was not run for this spec.) On anything older than 1.97.1 cargo refuses to build without `--ignore-rust-version`. dag-agent itself declares no `rust-version` (`Cargo.toml:1-5`) and there is no `rust-toolchain.toml` (checked with `ls` on 2026-12-18), so the error names `rig`, not dag-agent.
  - Dependencies are pinned to major versions, against the CLAUDE.md rule "Pin deps to minor version": `tokio = "1"` (`Cargo.toml:9`), `serde = "1"` (`Cargo.toml:10`), `serde_json = "1"` (`Cargo.toml:11`), `anyhow = "1"` (`Cargo.toml:13`), `thiserror = "2"` (`Cargo.toml:14`), `clap = "4"` (`Cargo.toml:19`), `similar = "2"` (`Cargo.toml:23`), `proptest = "1"` (`Cargo.toml:26`).
  - There is no `[profile.release]` in `Cargo.toml` (lines 1–28). The release binary in `target/release/dag-agent` is 17,743,272 bytes; a copy after `strip` with default flags is 13,700,080 bytes (both by `stat -c %s` / `ls -l`, measured 2026-12-18 on a build dated 2026-12-16, which may predate the latest commit).
  - The TUI crates `ratatui` and `crossterm` are unconditional dependencies (`Cargo.toml:20-21`), so every build and every future library user compiles them.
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

- [ ] AC1 — `Cargo.toml` declares `rust-version = "1.97.1"`, equal to the highest `rust-version` in the dependency graph, and the repo has no `rust-toolchain.toml`. (checked by: `cargo metadata --format-version 1 --no-deps | jq -r '.packages[0].rust_version'` prints `1.97.1`, the same value as the dependency-graph command in Why; `test ! -e rust-toolchain.toml && test ! -e rust-toolchain`)
- [ ] AC2 — Every entry under `[dependencies]` and `[dev-dependencies]` names at least major.minor (no bare `"1"`), and the build resolves the same versions as the current `Cargo.lock`. (checked by: `cargo metadata --format-version 1 --no-deps | jq -r '.packages[0].dependencies[].req' | grep -E '^\^?[0-9]+$'` prints nothing (today it prints 8 lines); `cargo build --locked` exits 0)
- [ ] AC3 — The full gate passes locally: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and the CI replay diff. (checked by: `/verify`, i.e. `.claude/scripts/verify.sh`, exit code 0)
- [ ] AC4 — The stripped release binary for x86_64 Linux, built from a clean checkout of the same commit, is at most 10,485,760 bytes (10 MiB), down from 13,700,080 bytes stripped today. (checked by: `cargo build --release && strip -o "$T" target/release/dag-agent && stat -c %s "$T"` with `T=$(mktemp)`, on an x86_64 Linux machine, prints a number ≤ 10485760; the same check runs in CI as the size step)
- [ ] AC5 — The release binary still behaves the same: a `--replay` of `ci/baseline.jsonl` prints `ci/expected.txt` byte for byte. (checked by: `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl | diff ci/expected.txt -`)
- [ ] AC6 — CI runs on every pull request, on two toolchains: exactly 1.97.1 and the latest stable. On each, it runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` in the dev profile, plus the replay diff. The release profile is built in exactly one job, which checks AC4's size limit and runs the replay diff with that release binary. (checked by: the CI log of a pull request shows each step passing on both toolchains and exactly one job compiling with `--release`; manually, a pull request with a deliberate fmt error fails CI)
- [ ] AC7 — The `tui` feature exists and is on by default. `cargo build --no-default-features` succeeds and pulls in neither `ratatui` nor `crossterm`; the default build keeps `--ui` working. Without the feature, `--ui` is a usage error with exit code 2. (checked by: `cargo tree -e normal --no-default-features | grep -cE '(ratatui|crossterm) v'` prints `0`; `cargo build --no-default-features` exits 0; existing TUI tests pass with default features; `tests/cli.rs::ui_without_tui_feature_is_rejected` run with `--no-default-features`)
- [ ] AC8 — The release profile does not set `panic = "abort"`. (checked by: `grep -n 'panic *= *"abort"' Cargo.toml` prints nothing)
- [ ] AC9 — `Cargo.toml` has a `[profile.release]` with `lto = "fat"`, `codegen-units = 1`, `strip = true` and `opt-level = "s"` (Decision 05.7). Item 00's criterion benchmarks (AC1 of item 00) run on this release profile, and their results (median per benchmark, machine, commit and `rustc --version`) are recorded in this spec's "Release-profile benchmarks" section, committed with the item, so the cost of `opt-level = "s"` on CPU-bound paths is visible. (checked by: `grep -A5 '^\[profile.release\]' Cargo.toml` shows the four settings; `cargo bench` exits 0; `grep` in this spec's "Release-profile benchmarks" section finds each benchmark ID that item 00's How defines for its AC1 benchmarks)

## Constraints from CLAUDE.md

- Determinism and caching: no code path changes. AC5 confirms the release profile changes nothing observable.
- "Pin deps to minor version": this item makes the repo comply.
- Never edit `ci/baseline.jsonl` or `ci/expected.txt`: only the workflow file in `.github/` changes, not `ci/`.
- `panic = "abort"` is excluded (Decision 05.3): a panic in a `spawn_blocking` task (used by `ResponseCache::put`, `src/replay/mod.rs:120-131`) or a spawned task must keep returning a `JoinError` instead of ending the process.

## Risks and catches

- LTO and `codegen-units = 1` slow down release builds. Containment (Decision 05.4): tests and clippy use the dev profile, and CI builds release only once, for the size check, reusing that binary for the release replay diff.
- CI's replay diff today uses `cargo run --release` (`.github/workflows/dag-agent.yml:15`), and items 01, 02, 03 and 07 cite that command in their acceptance criteria. Their command still works; only where CI runs it changes.
- The 17,743,272 and 13,700,080 byte figures in Why were taken from an existing build, not a fresh one; the How must re-measure from a clean build before claiming AC4. Decision 05.7's figures were measured from master `f00bb00`. The 3.1 ms replay median mostly measures start-up (item 00, Risks), which is why AC9 adds the CPU-bound benchmarks. Intended order: item 00's benchmarks land, then this item, then item 00's README numbers (Decision 00.5). The 10 MiB target needs about 23 % off today's stripped size. Measured on 2026-12-18 (Decision 05.7): fat LTO, one codegen unit and `strip` alone gave 10,811,168 bytes, over the limit; adding `opt-level = "s"` gave 7,601,768 bytes. AC9's benchmarks guard against `opt-level = "s"` costing CPU-bound speed unnoticed. Item 00's benchmarks must exist before AC9 can be checked.
- New clippy lints on the latest stable can fail CI with `-D warnings` without any change to the code. That is the intended signal, but it can arrive on an unrelated pull request.
- Minor-version pins that are *lower* than what `Cargo.lock` resolves are harmless; pins that are *higher* would force upgrades. AC2 guards this.
- Making the TUI optional touches `src/lib.rs:9` (`pub mod ui`) and `src/main.rs:22` (`use dag_agent::ui`), so both need `#[cfg(feature = "tui")]`. Item 06 later moves `ui` into the binary crate (its Decision R3); the `tui` feature gate moves with it.
- CLAUDE.md says "Rust 1.97.1+" and the README badge says "1.97+" (`README.md:7`) while the text says 1.97.1 (`README.md:32`); the declared `rust-version` makes these agree.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **05.1 Size target:** at most 10 MiB for the stripped release binary on x86_64 Linux.
- **05.2 Toolchain:** no exact pin. `rust-version = "1.97.1"` in `Cargo.toml` is the minimum. CI tests both that minimum and the latest stable.
- **05.3 Panic strategy:** no `panic = "abort"`. It would kill the whole process when one spawned task panics, which a future server mode cannot afford.
- **05.4 CI profile:** CI uses the dev profile for tests and clippy, and builds release only for the size check.
- **05.5 TUI feature:** the TUI becomes a Cargo feature named `tui`, on by default, in this item.
- **05.6 One release build in CI (accepted reading, 2026-12-18):** CI builds the release profile once, in the size-check job, and runs the release replay diff with that same binary (AC6).
- **05.7 Release profile (measured 2026-12-18 on x86_64 Linux from master `f00bb00`):** `[profile.release]` sets `lto = "fat"`, `codegen-units = 1`, `strip = true` and `opt-level = "s"`. The first three alone gave 10,811,168 bytes, over AC4's 10,485,760; adding `opt-level = "s"` gave 7,601,768 bytes, with the replay median unchanged (3.1 ms over 30 runs) and byte-identical output. The AC4 limit stays at 10 MiB. Item 00's criterion benchmarks run on this profile and their results are recorded (AC9).

## Open questions

1. (plan stage) Decision 05.6 allows one release build in CI. If item 00's comparison job or AC9's benchmarks (the `bench` profile inherits `release`) run in CI, do they reuse the size-check job's binary, or does AC6's count say which jobs it covers?

## Release-profile benchmarks

Empty until this item is built (AC9).

## How

_Left empty until Status is `Approved`._
