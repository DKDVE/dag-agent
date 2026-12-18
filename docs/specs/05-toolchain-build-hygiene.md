# 05 — Toolchain and build hygiene

**Status:** In review
**Backlog item:** 05 · **Depends on:** none

## What

A new contributor clones the repo and `cargo build` works the first time on the supported toolchain, with a clear message otherwise. The release binary is smaller. CI runs the same quality gate as a contributor's `/verify`: formatting, clippy, tests and the replay diff.

## Why

- **Problem:**
  - Minimum Rust version: `rig` 0.47.2 (`Cargo.lock:6167-6168`) declares `rust-version = "1.97.1"` (`~/.cargo/registry/src/index.crates.io-*/rig-0.47.2/Cargo.toml:14`). This is the highest `rust-version` of any package in the dependency graph: `cargo metadata --format-version 1 | jq -r '.packages[] | select(.rust_version != null) | .rust_version' | sort -V | tail -1` printed `1.97.1` on 2026-12-18, shared only by `rig-*` crates. It is a *minimum*, not an exact version, so the backlog's "requires 1.97.1 exactly" is wrong: `rustc --version` printed `rustc 1.100.1` on this machine on 2026-12-18, a version newer than 1.97.1 that cargo accepts. (A fresh build on that version was not run for this spec.) On anything older than 1.97.1 cargo refuses to build without `--ignore-rust-version`. dag-agent itself declares no `rust-version` (`Cargo.toml:1-5`) and there is no `rust-toolchain.toml` (checked with `ls` on 2026-12-18), so the error names `rig`, not dag-agent.
  - Dependencies are pinned to major versions, against the CLAUDE.md rule "Pin deps to minor version": `tokio = "1"` (`Cargo.toml:9`), `serde = "1"` (`Cargo.toml:10`), `serde_json = "1"` (`Cargo.toml:11`), `anyhow = "1"` (`Cargo.toml:13`), `thiserror = "2"` (`Cargo.toml:14`), `clap = "4"` (`Cargo.toml:19`), `similar = "2"` (`Cargo.toml:23`), `proptest = "1"` (`Cargo.toml:26`).
  - There is no `[profile.release]` in `Cargo.toml` (lines 1–28). The release binary in `target/release/dag-agent` is 17,743,272 bytes; a copy after `strip` with default flags is 13,700,080 bytes (both by `stat -c %s` / `ls -l`, measured 2026-12-18 on a build dated 2026-12-16, which may predate the latest commit).
  - CI only replays the baseline: it installs an unpinned `stable` toolchain (`.github/workflows/dag-agent.yml:13`) and runs the replay and diff (`.github/workflows/dag-agent.yml:15-16`). It does not run `cargo fmt --check`, `cargo clippy` or `cargo test`.
- **Who hits it:** first-time contributors; CI; anyone installing the binary.
- **Cost of not doing it:** confusing build failures; a binary larger than it needs to be (against the "lightweight" goal); regressions in formatting, lints or tests can merge because CI does not check them.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | Runtime is not the target. Release *build* time may increase with LTO or one codegen unit; that is a build cost, not a runtime cost (see Risks). |
| Reliable | + | One declared toolchain; CI checks fmt, clippy and tests on every pull request. |
| Lightweight | + | Smaller release binary via release-profile settings. |

## Why Rust helps here

Specific and measurable: release-profile settings (LTO, `strip`, `codegen-units`, `opt-level`, `panic` strategy) shrink the binary with no change to source code or runtime dependencies, and the effect is measured in bytes (AC4). No comparison with Python is claimed here: Python has `requires-python` for the version check and tools such as PyInstaller for single-file builds. Item 00 measures installed size against a Python equivalent.

## Non-goals

- Making the TUI (`ratatui`, `crossterm`, `Cargo.toml:20-21`) an optional Cargo feature (see Open questions).
- Changing the CI baseline or `ci/expected.txt` (a person re-records them).
- Upgrading dependencies to new major versions.
- Cross-compilation or release artefacts for other platforms.

## Acceptance criteria

- [ ] AC1 — `Cargo.toml` declares `rust-version`, equal to the highest `rust-version` in the dependency graph (1.97.1 on 2026-12-18). The toolchain used locally and in CI follows the answer to Open question 2 (exact pin, or minimum plus `stable`). (checked by: `cargo metadata --format-version 1 --no-deps | jq -r '.packages[0].rust_version'` prints the same value as the dependency-graph command in Why; the CI workflow's toolchain step matches the Open question 2 answer)
- [ ] AC2 — Every entry under `[dependencies]` and `[dev-dependencies]` names at least major.minor (no bare `"1"`), and the build resolves the same versions as the current `Cargo.lock`. (checked by: `cargo metadata --format-version 1 --no-deps | jq -r '.packages[0].dependencies[].req' | grep -E '^\^?[0-9]+$'` prints nothing (today it prints 8 lines); `cargo build --locked` exits 0)
- [ ] AC3 — The full gate passes locally: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and the CI replay diff. (checked by: `/verify`, i.e. `.claude/scripts/verify.sh`, exit code 0)
- [ ] AC4 — The release binary built from the same commit is at most 10,485,760 bytes (10 MiB), down from 17,743,272. The threshold is a proposal (Open question 1). (checked by: `cargo build --release && stat -c %s target/release/dag-agent`)
- [ ] AC5 — The release binary still behaves the same: a `--replay` of `ci/baseline.jsonl` prints `ci/expected.txt` byte for byte. (checked by: `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl | diff ci/expected.txt -`)
- [ ] AC6 — The CI workflow runs fmt check, clippy with `-D warnings`, `cargo test` and the replay diff on every pull request, on the toolchain chosen in Open question 2. (checked by: the CI log of a pull request shows each of the four gate steps (fmt check, clippy, tests, replay diff) running and passing, whether as separate steps or through `.claude/scripts/verify.sh`; and, manually, a pull request with a deliberate fmt error fails CI)

## Constraints from CLAUDE.md

- Determinism and caching: no code path changes. AC5 confirms the release profile changes nothing observable.
- "Pin deps to minor version": this item makes the repo comply.
- Never edit `ci/baseline.jsonl` or `ci/expected.txt`: only the workflow file in `.github/` changes, not `ci/`.
- `panic = "abort"`, if chosen, changes behaviour: a panic in a `spawn_blocking` task (used by `ResponseCache::put`, `src/replay/mod.rs:120-131`) would abort the process instead of returning a `JoinError`. See Open question 3.

## Risks and catches

- LTO and `codegen-units = 1` slow down release builds. CI builds with `--release` for the replay step (`.github/workflows/dag-agent.yml:15`), so CI gets slower. A separate profile for CI is one containment option (Open question 4).
- The size figures were taken from an existing build, not a fresh one; the How must re-measure from a clean build before setting the AC4 baseline.
- Pinning a toolchain with `rust-toolchain.toml` makes rustup download that version on first build; pinning too old a version may conflict with newer dependencies later.
- Minor-version pins that are *lower* than what `Cargo.lock` resolves are harmless; pins that are *higher* would force upgrades. AC2 guards this.
- CLAUDE.md says "Rust 1.97.1+" and the README badge says "1.97+" (`README.md:7`) while the text says 1.97.1 (`README.md:32`); the declared `rust-version` should make these agree.

## Open questions

1. What binary size target is acceptable (AC4 proposes 10 MiB)? Is it measured with or without `strip`?
2. Pin an exact toolchain (`rust-toolchain.toml` with a version) or only a minimum (`rust-version`, CI on `stable`)?
3. Is `panic = "abort"` acceptable in release builds?
4. Should CI use a faster profile than the size-optimised release profile, accepting that CI then tests a slightly different binary?
5. Should the TUI dependencies become an optional, default-on Cargo feature now, or later (item 06)?

## How

_Left empty until Status is `Approved`._
