# 06 — `cargo publish` readiness

**Status:** Ready to merge
**Backlog item:** 06 · **Depends on:** 01 (`ResponseCache::key_for`), 02, 03, 05

## What

`cargo install --locked dag-agent` installs a working CLI, version 0.1.0, from crates.io. Library users get a small, documented public API (`config`, `engine`, `nodes`, `replay`, `state`; `nodes` stays public so they have an executor), marked unstable while the version is 0.x; the planner and the TUI move into the binary. The README lists the optional Cargo features under "Optional features". Every CLI flag that ships does something: the unused `--seed` is gone. The packaged crate is at most 200 KiB.

## Why

- **Problem:**
  - The crate cannot be published sensibly today. `Cargo.toml` has only `name`, `version`, `edition` and `license` (`Cargo.toml:1-5`): no `description`, `repository`, `readme`, `keywords` or `categories`, and no `include`/`exclude`, so a package would also carry `ci/`, `docs/` and other repo files. (Item 00 has since added `exclude = ["/bench/"]` at `Cargo.toml:8`, 2026-12-19, and item 05 `rust-version` at `:5`, 2026-12-20.)
  - The endpoint is hard-coded (`src/nodes/llm.rs:19`); a published binary could only talk to `localhost:3001` (fixed by item 02). (Resolved by item 02, 2026-12-19; line numbers as of 2026-12-18.)
  - Seven dependencies use major-only requirements (`Cargo.toml:9`, `:10`, `:11`, `:13`, `:14`, `:19`, `:23`). Item 05 raises them to major.minor, which fixes the *minimum* versions only: Cargo requirements are caret by default, so `"1.43"` still accepts any later 1.x. A published crate resolves its dependencies afresh, and `cargo install` ignores `Cargo.lock` unless `--locked` is passed, so users may build against newer releases than the ones tested. (Major.minor part resolved by item 05, 2026-12-20; line numbers as of 2026-12-18.)
  - `--seed` is accepted with a default of 42 but used by nothing: its help text says "not used by any node yet" (`src/main.rs:87-89`), and the only use prints it in `--verbose` mode (`src/main.rs:208`). Publishing it makes it part of the CLI contract.
  - Item 03 changes the public `NodeExecutor` interface (its Decision 03.6); that breaking change must land before the API is published.
  - The library exposes every module as `pub`, including `planner` and `ui` (`src/lib.rs:3-10`), which are CLI internals. Any internal change becomes a breaking change once published.
  - The name `dag-agent` is not taken on crates.io: `https://crates.io/api/v1/crates/dag-agent` returned HTTP 404 on 2026-12-18. This can change before publishing.
- **Who hits it:** anyone who wants to install without cloning; library users embedding the engine.
- **Cost of not doing it:** install requires cloning and building from source; an accidental public API that cannot be changed without semver breaks.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | No runtime change. |
| Reliable | + | A defined public API and CLI contract; `cargo publish --dry-run` checks the package builds from its own contents; the README's `--locked` install builds against the tested `Cargo.lock`. |
| Lightweight | + | The `.crate` file is at most 204,800 bytes (200 KiB) by excluding `ci/`, `docs/`, `.claude/`, `bench/` and the sample `.txt` files. Library users can drop the TUI with `default-features = false` (the `tui` feature from item 05). |

## Why Rust helps here

Specific: `cargo install` builds one self-contained binary with no runtime to install; `cargo publish --dry-run` verifies the packaged crate compiles in isolation; Cargo features let a library user leave out the TUI crates at compile time. Item 00 measures the resulting install size against a Python equivalent. Nothing here makes any LLM call faster.

## Non-goals

- Actually running `cargo publish` (a person does that).
- Reaching 1.0 or promising API stability; the API is documented as unstable while the version is 0.x.
- Distribution channels other than crates.io (Homebrew, binaries on GitHub releases).
- Giving `--seed` a meaning (Decision 06.1).

## Acceptance criteria

- [x] AC1 — `cargo publish --dry-run` exits 0, and the package version is `0.1.0`. (checked by: `cargo publish --dry-run`; `cargo metadata --format-version 1 --no-deps | jq -r '.packages[0].version'` prints `0.1.0`) — **Proven by:** the person's `cargo publish --dry-run` output (Decision 06.12, 2026-12-20): packaged 36 files, 157.6 KiB compressed, verified `dag-agent v0.1.0`, and ended with `Uploading dag-agent v0.1.0` and `warning: aborting upload due to dry run`, with no errors (its only other warnings are the expected "ignoring test/benchmark … not included" lines); `cargo metadata … .version` prints `0.1.0`.
- [x] AC2 — `cargo package --list` contains no file under `ci/`, `docs/`, `.claude/`, `bench/`, `runs/` or `.github/`, and no `.txt` file at the top level (`sample_paper.txt`, `other_paper.txt`, `out1.txt`, `out2.txt`). (checked by: `cargo package --list | grep -E '^(ci|docs|\.claude|bench|runs|\.github)/|^[^/]+\.txt$'` prints nothing) — **Proven by:** `cargo package --list | grep -E …` prints nothing (36 files listed: `src/**/*.rs`, `Cargo.toml`, `Cargo.lock`, `README.md`, `LICENSE`, `pipeline.toml`, plus Cargo's generated files); CI's `release` job repeats the check. Commits `4d0a418`, `97c73dd`.
- [x] AC3 — The packaged `.crate` file is at most 204,800 bytes. (checked by: `cargo package && stat -c %s target/package/dag-agent-0.1.0.crate` prints a number ≤ 204800) — **Proven by:** `cargo package --locked` then `stat -c %s target/package/dag-agent-0.1.0.crate` prints 161,419 (≤ 204,800) at `97c73dd`; CI's `release` job repeats the check.
- [x] AC4 — `Cargo.toml` has non-empty `description`, `repository`, `readme`, `keywords` and `categories`. (checked by: `cargo metadata --format-version 1 --no-deps | jq` reading each field) — **Proven by:** `cargo metadata --format-version 1 --no-deps | jq` gives non-empty `description`, `repository`, `readme`, `keywords` (5) and `categories` (2). Commit `4d0a418`.
- [x] AC5 — Installing from the *packaged* crate (not the repo tree, so files wrongly excluded are caught) into an empty root gives a binary that runs `--validate` on `pipeline.toml` and replays the baseline to `ci/expected.txt`. (checked by: `cargo package && cargo install --locked --path target/package/dag-agent-0.1.0 --root "$ROOT"` with `ROOT=$(mktemp -d)`, then `"$ROOT/bin/dag-agent" --config pipeline.toml --validate` exit code 0, and `"$ROOT/bin/dag-agent" --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0) — **Proven by:** `cargo package --locked && cargo install --locked --path target/package/dag-agent-0.1.0 --root "$ROOT"` into an empty `mktemp -d`; the installed binary's `--validate` exits 0 and its `--replay --cache ci/baseline.jsonl` output `diff`s empty against `ci/expected.txt` (run at `97c73dd`).
- [x] AC6 — `--seed` is removed: passing it is a usage error with exit code 2, and `--help` does not mention it. (checked by: `tests/cli.rs::seed_flag_is_rejected`) — **Proven by:** `tests/cli.rs::seed_flag_is_rejected` (exit 2, stderr names `--seed`; `--help` has no `seed`). Commit `a539d76`.
- [x] AC7 — The public library API is exactly `config`, `engine`, `nodes`, `replay` and `state`. `planner` and `ui` are no longer library modules: they live in the binary crate, and the binary builds and runs as before. No public module re-exports an item from `planner` or `ui`. (checked by: `grep -E '^pub mod' src/lib.rs` prints exactly the five lines `pub mod config;`, `pub mod engine;`, `pub mod nodes;`, `pub mod replay;`, `pub mod state;`, and `grep -nE 'mod (planner|ui)' src/lib.rs` prints nothing; one `compile_fail` doctest each for `use dag_agent::planner;` and `use dag_agent::ui;`, paired with one passing doctest that imports `dag_agent::nodes`, run by `cargo test --doc`; `cargo run -- --config pipeline.toml --validate` exit code 0) — **Proven by:** `grep -E '^pub mod' src/lib.rs` prints exactly the five lines; `grep -nE 'mod (planner|ui)' src/lib.rs` prints nothing; `cargo test --doc` passes the two `compile_fail` doctests in `src/lib.rs` (`use dag_agent::planner;`, `use dag_agent::ui;`) and the passing crate example using `dag_agent::nodes::MockNodeExecutor`; `cargo run -- --config pipeline.toml --validate` exits 0. Commits `3f5709a`, `2574c7d`.
- [x] AC7a — The in-process tests of the planner and the TUI (`tests/planner.rs`, `tests/ui.rs`) run as unit tests of the binary crate, with the same test names, and pass. The two tests in `tests/planner.rs` that run the binary as a subprocess (`plan_needs_an_api_key_but_no_config`, `plan_usage_errors_are_rejected`, via `CARGO_BIN_EXE_dag-agent` at `tests/planner.rs:169-171`, which Cargo sets only for integration tests) move with the same names to `tests/cli.rs`. (checked by: `test ! -e tests/planner.rs && test ! -e tests/ui.rs`; `cargo test --bin dag-agent` lists and passes the moved unit tests; `cargo test --test cli -- plan_needs_an_api_key_but_no_config plan_usage_errors_are_rejected` passes 2) — **Proven by:** `tests/planner.rs` and `tests/ui.rs` no longer exist; `cargo test --bin dag-agent` lists and passes 24 moved tests: `planner::planner_tests::*` (9), `planner::refinement_tests::*` (6), `ui::app_tests::*` (5), `ui::hashing_tests::*` (4); `cargo test --test cli -- plan_needs_an_api_key_but_no_config plan_usage_errors_are_rejected` passes 2. Commits `3f5709a`, `2574c7d`.
- [x] AC7b — Net API change from moving `planner` and `ui` (Decision R3a): `nodes::user_message`, `config::Dag::parse` and `config::Dag::validate` become public, each with a `///` doc comment (R3a; `Dag::validate` by Decision 06.9), and `ResponseCache::key_for` (added by item 01) is public; `nodes::format_inputs` stays crate-private. (checked by: `grep -n '^pub use llm::' src/nodes/mod.rs` shows `user_message` and not `format_inputs`, and `grep -n '^pub(crate) use llm::.*format_inputs' src/nodes/mod.rs` prints one line; `grep -n 'pub fn parse' src/config/mod.rs` prints one line; `grep -n 'pub fn validate' src/config/mod.rs` prints one line; `grep -n 'pub fn key_for' src/replay/mod.rs` prints one line; AC8's `missing_docs` check covers the doc comments; `grep -rn 'format_inputs'` over the binary's `ui` and `planner` modules, wherever the plan puts them, prints nothing; the TUI's use of `key_for` is checked by item 01's AC8) — **Proven by:** `src/nodes/mod.rs` has `pub use llm::{parse_model, user_message, RigNodeExecutor};` and `pub(crate) use llm::format_inputs;`; one `pub fn parse` and one `pub fn validate` in `src/config/mod.rs`; one `pub fn key_for` in `src/replay/mod.rs`; no `format_inputs` in `src/ui/` or `src/planner/`; doctests `config::Dag::parse`, `config::Dag::validate`, `nodes::user_message` pass. Commit `fd15ecb`.
- [x] AC8 — Every public item has a `///` doc comment, `cargo doc --no-deps` builds with no warnings, and the crate-level documentation states that the API is unstable while the version is 0.x. (checked by: `RUSTDOCFLAGS='-D missing_docs -D warnings' cargo doc --no-deps`; `grep -n 'unstable' src/lib.rs`) — **Proven by:** `RUSTDOCFLAGS='-D missing_docs -D warnings' cargo doc --no-deps` exits 0 with and without default features; `grep -n unstable src/lib.rs` finds the Stability section; `#![warn(missing_docs)]` in `src/lib.rs` keeps it under clippy. Commits `fd15ecb`, `2574c7d`.
- [x] AC9 — The README's install instructions use `cargo install --locked dag-agent`. (checked by: `grep -c 'cargo install --locked dag-agent' README.md` prints at least `1`) — **Proven by:** `grep -c 'cargo install --locked dag-agent' README.md` prints 1. Commit `d385c20`.
- [x] AC9a — The README has a section headed "Optional features" that lists every Cargo feature of the crate with its default (today `tui`, on by default). Item 07 adds `wasm-tools` there, marked experimental (Decision 06.8). (checked by: `grep -n '^## Optional features' README.md` prints one line; each name in `cargo metadata --format-version 1 --no-deps | jq -r '.packages[0].features | keys[]'` other than `default` appears in that section) — **Proven by:** `grep -n '^## Optional features' README.md` prints one line; `tui`, the only feature besides `default`, is in that section's table. Commit `d385c20`.
- [x] AC10 — Items 01, 02, 03 and 05 have status `Done` before this item's How is approved. (checked by: `docs/specs/README.md` index) — **Proven by:** the index shows 01, 02, 03 and 05 as `Done` (checked 2026-12-20).

## Constraints from CLAUDE.md

- Determinism and caching: no change to execution or the cache format. Removing `--seed` touches no cache key, since the seed is not part of the key (`src/replay/mod.rs:217-274`). AC5 replays the baseline from the installed binary.
- "All public items have /// doc comments": AC8 enforces it for the published API.
- Work stays on a local branch; publishing to crates.io is outward-facing and irreversible (versions can be yanked, not deleted), so only a person runs `cargo publish`.

## Risks and catches

- A published version cannot be deleted. Anything wrong in the first published API stays visible forever.
- Moving `planner` and `ui` into the binary crate (Decision R3): `src/main.rs:27-30` and `:33-34` import them through the library today (`dag_agent::planner::Planner`, `dag_agent::ui`). After the move they are modules of the binary and may use only the public library API (`config`, `engine`, `nodes`, `replay`, `state`). Anything they need from the library that is not public today must become public deliberately, and each such item widens the API that AC7 fixes. The plan decides the exact steps.
- `tests/planner.rs` and `tests/ui.rs` become unit tests inside the binary (Decision R3), with one exception: a binary's unit tests cannot run the binary itself (`CARGO_BIN_EXE_<name>` exists only for integration tests), so the two subprocess tests of `plan` move to `tests/cli.rs` instead (AC7a). Item 05 touches these tests before this item, and item 04 adds tests if it lands first; they move with the code.
- `ui` uses `nodes::format_inputs` and `nodes::user_message` (`src/ui/runner.rs:13`), which are `pub(crate)` today (`src/nodes/mod.rs:9`, `:11`), and the planner uses `config::Dag::parse` (`src/planner/mod.rs:142`, `:351`, `:491`), `pub(crate)` at `src/config/mod.rs:341`. (The `format_inputs` use was resolved by item 01, 2026-12-19: the TUI now calls `ResponseCache::key_for` at `src/ui/runner.rs:151`.) Decision R3a settles these: the TUI computes keys through `ResponseCache::key_for` (item 01) instead of `format_inputs`, which stays private; `user_message` and `Dag::parse` become public, and so does `Dag::validate` (Decision 06.9). Net change: three items become public (`user_message`, `Dag::parse`, `Dag::validate`) and one new function, `key_for` (added by item 01), is added (AC7b).
- The published `engine` API also includes item 03's additions (its Decisions 03.6 and B2): `NodeExecutor::execute` returning `NodeResponse`, `NodeResponse` with `new`, `served`, `impl From<String>` and `impl From<&str> for NodeResponse`, and `ServedBy` with `ServedBy::new`; both structs are `#[non_exhaustive]`. The rest of item 03's public API is listed in its spec under "Public API changes".
- The published `replay` API also includes item 01's change of `ResponseCache::get` from `Option` to `Result` (Decision 01.12). It lands before this item (AC10), so 0.1.0 ships the `Result` form and no breaking change follows publishing.
- `replay` depends on `nodes` (`src/replay/mod.rs:20` uses `crate::nodes::format_inputs`). With `nodes` public this needs no change, but `nodes` is now API: its public items need `///` docs (AC8) and any change to them is a breaking change.
- The README tells users to set `FREELLMAPI_API_KEY` (`README.md` "Run It" section; the name is defined at `src/nodes/provider.rs:17`) and to edit `BASE_URL` (`README.md:33`); item 02 must update both before the README is published as the crate's readme. (Resolved by item 02, 2026-12-19; `README.md:33` as of 2026-12-18.)
- `pipeline.toml` and `ci/` are used by tests and the README; excluding `ci/` from the package means `cargo test` cannot run from the packaged crate. `cargo publish --dry-run` only builds, so AC1 does not catch it; tests run from the repo.
- The README shows a hard-coded "Tests: 98 passing" badge (`README.md:8`) that will go stale on crates.io.
- `rig` pulls in many transitive dependencies; `cargo install` time for users is dominated by them. Item 05's profile settings affect this.
- The name: `dag-agent` is final only if still free at publish time (Decision 06.5). Re-checking it is part of the person's publish step, not an acceptance criterion here.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **06.1 `--seed`:** remove it. Nothing uses it, and a seed would have to become part of the cache key if it ever had a meaning.
- **06.2 Public API:** a small public library API: `config`, `engine`, `replay` and `state`. The other modules are private. (Revised by R3: `nodes` is public too, and `planner` and `ui` move into the binary.) The API is documented as unstable while the version is 0.x.
- **06.3 TUI feature:** `tui` is a default-on feature, the same as Decision 05.5 (item 05 delivers it).
- **06.4 Version:** 0.1.0.
- **06.5 Name:** `dag-agent` is final, if it is still free on crates.io at publish time.
- **06.6 Package size:** at most 200 KiB for the packaged `.crate` file. Exclude `ci/`, `docs/`, `.claude/`, `bench/` and the sample `.txt` files.
- **06.7 Install command:** the README recommends `cargo install --locked dag-agent`.
- **R3 Public API (revision of 06.2, 2026-12-18):** the public library API is `config`, `engine`, `nodes`, `replay` and `state`; `nodes` stays public because library users need an executor. `planner` and `ui` move into the binary crate, so they stop being library API. Their tests in `tests/planner.rs` and `tests/ui.rs` become unit tests inside the binary. The plan decides the exact steps.
- **R3a Items the binary needs (answered 2026-12-18):** do not make `format_inputs` public. Add one public function, `ResponseCache::key_for(spec, inputs, ctx)`, which builds the key from the node, its inputs and the run context, and use it in both `CachedExecutor` and the TUI's `RecordingExecutor`, so the key is computed in one place (item 01 adds it, Decision 01.10). Make `nodes::user_message` public, with a doc comment, because it is the exact prompt sent to the model and the TUI shows it. Make `config::Dag::parse` public, because parsing a pipeline from a string is useful library API. Net change: three items become public (`user_message`, `Dag::parse` and, by Decision 06.9, `Dag::validate`) and one new function, `key_for` (added by item 01), is added.
- **R3b Subprocess tests (accepted reading, 2026-12-18):** the two tests in `tests/planner.rs` that run the binary as a subprocess move to `tests/cli.rs` with the same names (AC7a).
- **06.8 `wasm-tools` documentation (answered 2026-12-18):** yes, documented in the README under "Optional features", marked experimental. Since item 07 comes after this item, this item creates the section and item 07 adds the entry.
- **06.9 `Dag::validate` (answered 2026-12-20, revises R3a):** make `Dag::validate` public, with a `///` comment. The planner calls it on a refinement answer (`src/planner/mod.rs:411`), and a library user who builds or edits a `Dag` in code needs the same check. The rejected option was to keep it private and have the planner serialize the `Dag` back to TOML and call `Dag::parse`. Net change from moving `planner` and `ui`: three items become public (`nodes::user_message`, `config::Dag::parse`, `config::Dag::validate`); `ResponseCache::key_for` was already public from item 01. AC7b, R3a and the Risks sentence were updated to match, with the person's authorisation (2026-12-20).

## Open questions

None.

## How

### What a trial move showed (2026-12-20)

On a throwaway worktree of `master` (`23c6e61`, discarded afterwards), `planner` and `ui` were moved into the binary with `crate::` rewritten to `dag_agent::`. Findings this plan relies on:

- The binary then needs exactly three library items that are not public: `nodes::user_message`, `config::Dag::parse` and `config::Dag::validate` (06.9). `ResponseCache::key_for` is already public (`src/replay/mod.rs:260`), and `ui` no longer uses `format_inputs` (`src/ui/runner.rs:151` uses `key_for`).
- Four test files import the moving modules, not two: `tests/planner.rs`, `tests/ui.rs`, the in-process half of `tests/plan_refinement.rs` (lines 1-297, 6 tests; it imports `dag_agent::planner` at line 15) and the `#[cfg(feature = "tui")] mod tui` of `tests/per_node_hashing.rs` (line 590, 4 tests).
- In the binary, items that only the moved tests call are dead code under `clippy -D warnings`: `Planner::generate_dag` (`src/planner/mod.rs:260`) and `App::mode`, `App::runs`, `App::should_quit` (`src/ui/mod.rs:243-259`); `App::nodes` is called by nothing at all.
- `RUSTDOCFLAGS='-D missing_docs -D warnings' cargo doc --no-deps` then fails on one thing only: the doc of `user_message` links to the private `document_section` (`src/nodes/llm.rs:261`). Both feature sets.
- With the `include` list below and copies of the four moved test files placed in `src/` (a second trial, since the first had not moved them), `cargo package --no-verify` packed 36 files, 160,245 bytes (156.5 KiB) compressed, under AC3's 204,800. Step 6 measures again on the real branch and records the count.

### Design

**Library (`src/lib.rs`, `src/config/mod.rs`, `src/nodes/`)**
- `src/lib.rs`: drop `pub mod planner;` and `#[cfg(feature = "tui")] pub mod ui;`, leaving the five `pub mod` lines of AC7. Add `#![warn(missing_docs)]` so `clippy -D warnings` keeps every public item documented between releases, not only when AC8's command is run. The crate-level `//!` doc says the API is unstable while the version is 0.x, names the five modules, and carries three doctests: one passing (`use dag_agent::nodes::MockNodeExecutor;` building an executor) and two `compile_fail` (`use dag_agent::planner;`, `use dag_agent::ui;`), so AC7 is checked by `cargo test --doc`.
- `config::Dag::parse` and `config::Dag::validate` (06.9): `pub(crate)` → `pub`, each with a doc comment saying what it checks and an example (doctest) that parses `pipeline.toml`-style text.
- `nodes::user_message`: `pub(crate) fn` → `pub fn` in `src/nodes/llm.rs`, re-exported with the other public items (`pub use llm::{parse_model, user_message, RigNodeExecutor};`); the `#[cfg(feature = "tui")] pub(crate) use` line goes. Its doc comment drops the link to the private `document_section` and says in words when the document is shown. `format_inputs` stays `pub(crate)` (R3a).

**Binary (`src/main.rs`, `src/planner/`, `src/ui/`)**
- The directories stay where they are; `src/main.rs` declares `mod planner;` and `#[cfg(feature = "tui")] mod ui;` next to `mod diff;`, the same pattern `diff.rs` already uses. So `git log --follow` keeps their history and no file moves. `use dag_agent::planner::…` and `use dag_agent::ui::{self, UiOptions}` become `use crate::planner::…` and `use crate::ui::UiOptions` (the module itself is now in scope).
- Inside both modules `crate::config`, `crate::engine`, `crate::nodes`, `crate::replay`, `crate::state` become `dag_agent::…`, in code and in intra-doc links. Their logic is otherwise unchanged, except that the UI's retry channel carries a binary-internal `RetryNotice` instead of `RetryEvent` (Decision 06.13, found during the build).
- `Planner::generate_dag`, `App::mode`, `App::runs`, `App::should_quit` get `#[cfg(test)]`, since only tests call them. `App::nodes` is deleted.
- `--seed` (06.1): the `seed` field of `Cli` (`src/main.rs:87-89`) and the `eprintln!("seed: …")` line (`src/main.rs:208`) go. clap then rejects `--seed` as an unexpected argument with exit code 2.

**Tests that move (AC7a)**
- `tests/planner.rs`: its 9 in-process tests go to `src/planner/planner_tests.rs`. Its 2 subprocess tests (`plan_needs_an_api_key_but_no_config`, `plan_usage_errors_are_rejected`) go to `tests/cli.rs` (R3b) with the helpers they use: its `run` (tests/planner.rs:169-179), which runs in an empty temporary directory, is renamed `run_in_empty_dir` because `tests/cli.rs:11` already has a different `run`, and `GOAL`, which both use (tests/planner.rs:183, :191), moves with them. The file is deleted.
- `tests/plan_refinement.rs` lines 1-297 (6 tests, `ScriptedExecutor`, `run_plan` and their helpers) go to `src/planner/refinement_tests.rs`. The 29 binary tests after line 298 (28 run by default; `record_parse_error_fixture` is `#[ignore]`) stay in `tests/plan_refinement.rs`, which keeps `mod common;`, because they need `CARGO_BIN_EXE_dag-agent` and `common::MockServer`. The binary tests also use helpers from the top of the file: `GOAL` (line 18), `pipeline` (21), `valid` (33), `cyclic` (37) and the `HashSet` import (9). These stay in the file and are copied into `refinement_tests.rs` too, about 25 lines. The file's module doc (lines 1-5) is rewritten to describe only the binary tests.
- `tests/ui.rs` (5 tests) goes to `src/ui/app_tests.rs`. The file is deleted, and so is its `[[test]] name = "ui"` entry in `Cargo.toml`: the `#[cfg(feature = "tui")] mod ui;` gate now covers its tests.
- The `mod tui` of `tests/per_node_hashing.rs` (4 tests) goes to `src/ui/hashing_tests.rs`, with copies of the file-level helpers it uses through `use super::*`: `PIPELINE`, `BASELINE`, `NEWER_LINE`, `RESPONSES`, `record`, `pipeline_toml`, `lines`, `line_of`, `assert_names_newer_line`. The originals stay, since the file's other tests use them. Counting the plan_refinement helpers above, the moves duplicate about 95 lines of test code (approved, Decision 06.10); the alternative, a shared test-support module compiled into the library, would put test code into the published API.
- Each new file is declared at the bottom of its parent module as `#[cfg(test)] mod <name>;`, so the unit-test rule of CLAUDE.md holds without growing `src/planner/mod.rs` (1,172 lines) and `src/ui/mod.rs` (828 lines) by 900 more. Test function names do not change; their paths gain the module prefix (`planner::planner_tests::valid_toml_is_accepted`). Paths such as `pipeline.toml` and `ci/baseline.jsonl` already use `env!("CARGO_MANIFEST_DIR")`, which unit tests also have. The dev-dependencies (`tempfile`, `proptest`, `tokio` with `test-util`) are available to the binary's unit tests.

**Packaging (`Cargo.toml`)**
- Add `description = "Deterministic multi-agent DAG runtime for LLM pipelines, with byte-identical replay"`, `repository = "https://github.com/DKDVE/dag-agent"`, `readme = "README.md"`, `keywords = ["llm", "agent", "dag", "pipeline", "replay"]` (crates.io allows 5), `categories = ["command-line-utilities", "development-tools"]` (both valid crates.io slugs).
- Replace `exclude = ["/bench/"]` with an allow-list: `include = ["/src/**/*.rs", "/Cargo.toml", "/Cargo.lock", "/README.md", "/LICENSE", "/pipeline.toml"]`. An allow-list cannot pick up a new top-level directory by accident, which a deny-list of `ci/`, `docs/`, `.claude/`, `bench/`, `runs/`, `.github/` and the `.txt` files would. `pipeline.toml` stays because the README's example is that file. Tests and benches are left out; cargo prints "ignoring test … not included" for each and drops those targets from the packaged manifest, which is what Risks already accepts ("tests run from the repo").
- The comment on the `tui` feature drops "and `dag_agent::ui`".

**README**
- "Install": `cargo install --locked dag-agent` first, with one sentence on why `--locked` (builds with the tested `Cargo.lock`); building from a clone stays as the second option.
- New `## Optional features` section, after Quick Start: a table of every feature with its default (`tui`, on) and what turning it off removes; the paragraph about `--no-default-features` moves there, and gains the install form `cargo install --locked --no-default-features dag-agent`. Item 07 adds `wasm-tools` (06.8).
- "Project Structure": `lib.rs` is described as the public library API (the five modules); `planner/` and `ui/` are marked as part of the binary; the `tests/` list drops `planner.rs` and `ui.rs` and says `cli.rs` also covers `plan`'s usage errors.
- The hard-coded "Tests: 98 passing" badge (`README.md:8`) is replaced by the status badge of the CI workflow, `![CI](https://github.com/DKDVE/dag-agent/actions/workflows/dag-agent.yml/badge.svg)`, linked to the workflow's runs page (Decision 06.11). crates.io shows the README, and a fixed count goes stale with every PR. The workflow's triggers gain `push: branches: [master]` next to `pull_request`, and the badge URL carries `?branch=master`, so crates.io shows `master`'s status rather than the latest PR's. Every merge to `master` then runs both jobs once more, the release job's benchmarks included.

**CI (`.github/workflows/dag-agent.yml`, `release` job)**
- New step after the release build: `cargo package --locked` (the same verifying build `cargo publish` does, from the packaged contents only), then AC2's `grep` must match nothing and AC3's size must be ≤ 204800 (the `.crate` path built from the version `cargo metadata` reports, so a version bump cannot point the check at a missing file), the same `rc=1` pattern the workflow already uses for grep. So a later file or dependency cannot silently break packaging. `cargo package` without `--no-verify` compiles the crate once more in the dev profile; it runs in the `release` job, which already builds and is not the contributor's gate.

### Files touched

- `src/lib.rs`, `src/config/mod.rs`, `src/nodes/mod.rs`, `src/nodes/llm.rs` (library)
- `src/main.rs`, `src/planner/mod.rs`, `src/planner/error.rs`, `src/ui/mod.rs`, `src/ui/error.rs`, `src/ui/runner.rs`, `src/ui/widgets.rs` (binary; imports and `#[cfg(test)]` only, besides `main.rs` and the `RetryNotice` change in `src/ui/mod.rs`, Decision 06.13)
- New: `src/planner/planner_tests.rs`, `src/planner/refinement_tests.rs`, `src/ui/app_tests.rs`, `src/ui/hashing_tests.rs`
- Deleted: `tests/planner.rs`, `tests/ui.rs`. Changed: `tests/cli.rs`, `tests/plan_refinement.rs`, `tests/per_node_hashing.rs`
- `Cargo.toml`, `README.md`, `.github/workflows/dag-agent.yml` (package check, `push` trigger), this spec, `docs/specs/README.md`
- Not touched: `ci/baseline.jsonl`, `ci/expected.txt`, `Cargo.lock` (no dependency changes)

**Public API changes** (all breaking for anyone using today's unpublished API; there is no published version yet)
- Removed: the modules `dag_agent::planner` and `dag_agent::ui`, with everything in them.
- Made public: `nodes::user_message`, `config::Dag::parse`, `config::Dag::validate` (Decision 06.9).
- Unchanged: `ResponseCache::key_for` (public since item 01); `nodes::format_inputs` stays crate-private.
- CLI: `--seed` removed.

### Test plan

| AC | Checked by | New or existing |
|---|---|---|
| AC1 | `cargo package` (the verify build `publish --dry-run` runs) by me; `cargo publish --dry-run` by the person at `Ready to merge`, ticked from the output they paste (Decision 06.12); `cargo metadata … .version` = `0.1.0` | command |
| AC2 | `cargo package --list \| grep -E …` prints nothing; also a CI step | command, CI |
| AC3 | `cargo package && stat -c %s target/package/dag-agent-0.1.0.crate` ≤ 204800; also a CI step | command, CI |
| AC4 | `cargo metadata --format-version 1 --no-deps \| jq` on the five fields | command |
| AC5 | the `cargo install --locked --path target/package/dag-agent-0.1.0 --root "$ROOT"` sequence from the spec, run by hand | command |
| AC6 | new `tests/cli.rs::seed_flag_is_rejected`: `--config pipeline.toml --validate --seed 7` exits 2 and stderr names `--seed`; `--help` stdout does not contain `seed` | new test |
| AC7 | the `grep` lines; `cargo test --doc` runs the two `compile_fail` doctests and the passing `nodes` doctest in `src/lib.rs`; `cargo run -- --config pipeline.toml --validate` exits 0 | new doctests, command |
| AC7a | `test ! -e tests/planner.rs && test ! -e tests/ui.rs`; `cargo test --bin dag-agent` lists and passes the 24 moved unit tests (9 + 6 + 5 + 4); `cargo test --test cli -- plan_needs_an_api_key_but_no_config plan_usage_errors_are_rejected` passes 2 | moved tests |
| AC7b | the `grep` lines of AC7b (including `pub fn validate`, Decision 06.9); doctests on `Dag::parse`, `Dag::validate` and `user_message` call them from outside the crate | new doctests |
| AC8 | `RUSTDOCFLAGS='-D missing_docs -D warnings' cargo doc --no-deps`, with and without default features; `grep -n unstable src/lib.rs`; `#![warn(missing_docs)]` keeps it under clippy | command |
| AC9 | `grep -c 'cargo install --locked dag-agent' README.md` ≥ 1 | command |
| AC9a | `grep -n '^## Optional features' README.md` prints one line; each feature name from `cargo metadata` appears in it | command |
| AC10 | index: 01, 02, 03, 05 are `Done` (true on 2026-12-20) | index |

Step 8's README badge (Decision 06.11) is not an AC; it is checked by the two `grep` commands in that step.

No proptest invariant changes: topological sort is untouched. The moved tests are the existing ones; none is rewritten beyond `use` lines.

### Cache format and determinism

Nothing in the cache format, the key or execution changes. `--seed` never reached the key or any node: the key is built from the node ID, input, model, preamble, `max_tokens` and the document (`ResponseCache::key`, `src/replay/mod.rs:217-247`; `key_for`, `:249-274`). The planner and the TUI keep their code apart from their imports and the UI's `RetryNotice` (Decision 06.13), which touches no key, so `ResponseCache::key_for` still computes the TUI's keys and the planner's sessions replay from the same files (`tests/fixtures/plan_parse_error.jsonl` and the 28 binary tests that run by default in `tests/plan_refinement.rs` check this). `ci/baseline.jsonl` replays to `ci/expected.txt` in `/verify` and, from the installed packaged binary, in AC5. No new baseline is needed.

### Binary size and build time

No dependency is added or removed, and `Cargo.lock` does not change. The build records the stripped release binary size before (on `master`) and after (on the branch), with the same `strip -o` command as CI, in this spec under "Measurements". Build time for users of `cargo install` is the same dependency graph as today.

### Ordered steps

Each step: failing test first where there is one, then the change, `cargo check` (and `cargo check --no-default-features` for steps 4-5), one Conventional Commit.

1. `git switch -c feat/06-cargo-publish-readiness`; set Status `In progress`. Build `--release` on `master` first and record the stripped size. Commit `docs(specs): start item 06`.
2. AC6: add `seed_flag_is_rejected` to `tests/cli.rs` (fails: `--seed` is accepted), remove the flag and its `eprintln!`. Commit `feat(cli)!: remove the unused --seed flag`.
3. AC7b, AC8: add doctests to `Dag::parse`, `Dag::validate` and `user_message` (fail: private), make them public with docs, re-export `user_message`, drop the private link. Crate doc in `src/lib.rs` with the unstable note and the passing `nodes` doctest. `#![warn(missing_docs)]` is added in step 5, once `planner` and `ui` have left the library. Commit `feat(api)!: make Dag::parse, Dag::validate and user_message public`.
4. AC7, AC7a for the planner: add the `compile_fail` doctest `use dag_agent::planner;` (fails: it compiles). Then `mod planner;` in `main.rs`, rewrite imports, `#[cfg(test)]` on `generate_dag`, move the tests (`planner_tests.rs`, `refinement_tests.rs`, two subprocess tests to `tests/cli.rs`), delete `tests/planner.rs`, cut `tests/plan_refinement.rs` to its binary tests. Commit `refactor!: move the planner into the binary`.
5. Same for the TUI: `compile_fail` doctest `use dag_agent::ui;` first; `#[cfg(feature = "tui")] mod ui;`, imports, `#[cfg(test)]` on the three `App` methods, delete `App::nodes`, move `tests/ui.rs` and the `mod tui` of `tests/per_node_hashing.rs`, drop the `[[test]] name = "ui"` entry. Add `#![warn(missing_docs)]` to `src/lib.rs`. Run `cargo clippy --all-targets -- -D warnings` with and without default features. Commit `refactor!: move the terminal UI into the binary`.
6. AC1-AC4: Cargo metadata and the `include` list; run `cargo package`, the AC2 `grep`, the AC3 `stat`, the AC4 `cargo metadata`. Commit `build: add crates.io metadata and package allow-list`.
7. AC9, AC9a: README install, "Optional features", project structure. Commit `docs(readme): install from crates.io and list optional features`.
8. Badge (Decision 06.11): add `push: branches: [master]` to the triggers in `.github/workflows/dag-agent.yml`, and replace the "Tests: 98 passing" badge with `[![CI](https://github.com/DKDVE/dag-agent/actions/workflows/dag-agent.yml/badge.svg?branch=master)](https://github.com/DKDVE/dag-agent/actions/workflows/dag-agent.yml)`; check with `grep -c 'tests-98' README.md` printing `0` and `grep -c 'dag-agent.yml/badge.svg?branch=master' README.md` printing `1`. Commit `ci: run on master and show its status badge in the README`, with a body saying the README badge changes too.
9. CI step for AC2/AC3. Commit `ci: check the package contents and size`.
10. AC5 by hand from the packaged crate; `/verify`; release build and stripped size after; rust-reviewer on `git diff master...HEAD`, fix and re-run `/verify`; tick the ACs with test names, record both sizes, Status `Ready to merge`, index. Commit `docs(specs): item 06 ready to merge`.

### Decisions on the plan (2026-12-20)

Recorded from the person's answers.

- **06.10 Test helpers:** copying the ~95 lines of test helpers into the moved test files, instead of sharing them, is approved: test code must not enter the published API.
- **06.11 README badge:** replace the hard-coded "Tests: 98 passing" badge with the CI workflow's status badge, since crates.io shows the README and a fixed count goes stale with every PR (step 8). The workflow also runs on `push: branches: [master]`, and the badge uses `?branch=master`, so it shows `master`'s status, not the latest PR's.
- **06.12 AC1:** the permission rule blocking `cargo publish` stays. Claude runs `cargo package` during the build; the person runs `cargo publish --dry-run` at `Ready to merge` and pastes the output, and Claude ticks AC1 from it.

### Decisions on the build (2026-12-20)

Recorded from the person's answers.

- **06.13 UI retry channel:** the UI's retry channel now carries `RetryNotice` (node ID and attempt, the only fields the UI reads), a type internal to the binary, instead of the library's `RetryEvent`. `RetryEvent` is `#[non_exhaustive]`, so the binary (and its moved unit tests) cannot build one with a struct literal; the rejected option, a public `RetryEvent::new`, would widen the API that AC7b fixes. `ChannelRetries::on_retry` maps each `RetryEvent` to a `RetryNotice`. What the TUI shows is unchanged. Commits `2574c7d`, `6c2521b`.

### Measurements

Stripped release binary (`cargo build --release` then `strip -o "$T" target/release/dag-agent && stat -c %s "$T"`), x86_64 Linux (WSL2), rustc 1.100.1:

| Build | Before (`master`, `295ab07`) | After (branch) |
|---|---|---|
| default features | 7,839,208 bytes | 7,837,960 bytes (`6c2521b`) |
| `--no-default-features` | 7,481,264 bytes | 7,473,392 bytes (`6c2521b`) |

### Not done by this plan

- `cargo publish --dry-run` (AC1's command): the permission rule blocking `cargo publish` stays (Decision 06.12). I run `cargo package` during the build. At `Ready to merge` the person runs `cargo publish --dry-run` and pastes its output, and I tick AC1 from that output; until then AC1 stays unticked.
- `cargo publish` itself (Non-goals), and re-checking the crate name (06.5).
