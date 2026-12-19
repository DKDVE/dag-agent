# 06 — `cargo publish` readiness

**Status:** Approved
**Backlog item:** 06 · **Depends on:** 01 (`ResponseCache::key_for`), 02, 03, 05

## What

`cargo install --locked dag-agent` installs a working CLI, version 0.1.0, from crates.io. Library users get a small, documented public API (`config`, `engine`, `nodes`, `replay`, `state`; `nodes` stays public so they have an executor), marked unstable while the version is 0.x; the planner and the TUI move into the binary. The README lists the optional Cargo features under "Optional features". Every CLI flag that ships does something: the unused `--seed` is gone. The packaged crate is at most 200 KiB.

## Why

- **Problem:**
  - The crate cannot be published sensibly today. `Cargo.toml` has only `name`, `version`, `edition` and `license` (`Cargo.toml:1-5`): no `description`, `repository`, `readme`, `keywords` or `categories`, and no `include`/`exclude`, so a package would also carry `ci/`, `docs/` and other repo files.
  - The endpoint is hard-coded (`src/nodes/llm.rs:19`); a published binary could only talk to `localhost:3001` (fixed by item 02).
  - Seven dependencies use major-only requirements (`Cargo.toml:9`, `:10`, `:11`, `:13`, `:14`, `:19`, `:23`). Item 05 raises them to major.minor, which fixes the *minimum* versions only: Cargo requirements are caret by default, so `"1.43"` still accepts any later 1.x. A published crate resolves its dependencies afresh, and `cargo install` ignores `Cargo.lock` unless `--locked` is passed, so users may build against newer releases than the ones tested.
  - `--seed` is accepted with a default of 42 but used by nothing: its help text says "not used by any node yet" (`src/main.rs:70-72`), and the only use prints it in `--verbose` mode (`src/main.rs:135`). Publishing it makes it part of the CLI contract.
  - Item 03 changes the public `NodeExecutor` interface (its Decision 03.6); that breaking change must land before the API is published.
  - The library exposes every module as `pub`, including `planner` and `ui` (`src/lib.rs:3-9`), which are CLI internals. Any internal change becomes a breaking change once published.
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

- [ ] AC1 — `cargo publish --dry-run` exits 0, and the package version is `0.1.0`. (checked by: `cargo publish --dry-run`; `cargo metadata --format-version 1 --no-deps | jq -r '.packages[0].version'` prints `0.1.0`)
- [ ] AC2 — `cargo package --list` contains no file under `ci/`, `docs/`, `.claude/`, `bench/`, `runs/` or `.github/`, and no `.txt` file at the top level (`sample_paper.txt`, `other_paper.txt`, `out1.txt`, `out2.txt`). (checked by: `cargo package --list | grep -E '^(ci|docs|\.claude|bench|runs|\.github)/|^[^/]+\.txt$'` prints nothing)
- [ ] AC3 — The packaged `.crate` file is at most 204,800 bytes. (checked by: `cargo package && stat -c %s target/package/dag-agent-0.1.0.crate` prints a number ≤ 204800)
- [ ] AC4 — `Cargo.toml` has non-empty `description`, `repository`, `readme`, `keywords` and `categories`. (checked by: `cargo metadata --format-version 1 --no-deps | jq` reading each field)
- [ ] AC5 — Installing from the *packaged* crate (not the repo tree, so files wrongly excluded are caught) into an empty root gives a binary that runs `--validate` on `pipeline.toml` and replays the baseline to `ci/expected.txt`. (checked by: `cargo package && cargo install --locked --path target/package/dag-agent-0.1.0 --root "$ROOT"` with `ROOT=$(mktemp -d)`, then `"$ROOT/bin/dag-agent" --config pipeline.toml --validate` exit code 0, and `"$ROOT/bin/dag-agent" --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0)
- [ ] AC6 — `--seed` is removed: passing it is a usage error with exit code 2, and `--help` does not mention it. (checked by: `tests/cli.rs::seed_flag_is_rejected`)
- [ ] AC7 — The public library API is exactly `config`, `engine`, `nodes`, `replay` and `state`. `planner` and `ui` are no longer library modules: they live in the binary crate, and the binary builds and runs as before. No public module re-exports an item from `planner` or `ui`. (checked by: `grep -E '^pub mod' src/lib.rs` prints exactly the five lines `pub mod config;`, `pub mod engine;`, `pub mod nodes;`, `pub mod replay;`, `pub mod state;`, and `grep -nE 'mod (planner|ui)' src/lib.rs` prints nothing; one `compile_fail` doctest each for `use dag_agent::planner;` and `use dag_agent::ui;`, paired with one passing doctest that imports `dag_agent::nodes`, run by `cargo test --doc`; `cargo run -- --config pipeline.toml --validate` exit code 0)
- [ ] AC7a — The in-process tests of the planner and the TUI (`tests/planner.rs`, `tests/ui.rs`) run as unit tests of the binary crate, with the same test names, and pass. The two tests in `tests/planner.rs` that run the binary as a subprocess (`plan_needs_an_api_key_but_no_config`, `plan_usage_errors_are_rejected`, via `CARGO_BIN_EXE_dag-agent` at `tests/planner.rs:168-170`, which Cargo sets only for integration tests) move with the same names to `tests/cli.rs`. (checked by: `test ! -e tests/planner.rs && test ! -e tests/ui.rs`; `cargo test --bin dag-agent` lists and passes the moved unit tests; `cargo test --test cli -- plan_needs_an_api_key_but_no_config plan_usage_errors_are_rejected` passes 2)
- [ ] AC7b — Net API change from moving `planner` and `ui` (Decision R3a): `nodes::user_message` and `config::Dag::parse` become public, each with a `///` doc comment, and `ResponseCache::key_for` (added by item 01) is public; `nodes::format_inputs` stays crate-private. (checked by: `grep -n '^pub use llm::' src/nodes/mod.rs` shows `user_message` and not `format_inputs`, and `grep -n '^pub(crate) use llm::.*format_inputs' src/nodes/mod.rs` prints one line; `grep -n 'pub fn parse' src/config/mod.rs` prints one line; `grep -n 'pub fn key_for' src/replay/mod.rs` prints one line; AC8's `missing_docs` check covers the doc comments; `grep -rn 'format_inputs'` over the binary's `ui` and `planner` modules, wherever the plan puts them, prints nothing; the TUI's use of `key_for` is checked by item 01's AC8)
- [ ] AC8 — Every public item has a `///` doc comment, `cargo doc --no-deps` builds with no warnings, and the crate-level documentation states that the API is unstable while the version is 0.x. (checked by: `RUSTDOCFLAGS='-D missing_docs -D warnings' cargo doc --no-deps`; `grep -n 'unstable' src/lib.rs`)
- [ ] AC9 — The README's install instructions use `cargo install --locked dag-agent`. (checked by: `grep -c 'cargo install --locked dag-agent' README.md` prints at least `1`)
- [ ] AC9a — The README has a section headed "Optional features" that lists every Cargo feature of the crate with its default (today `tui`, on by default). Item 07 adds `wasm-tools` there, marked experimental (Decision 06.8). (checked by: `grep -n '^## Optional features' README.md` prints one line; each name in `cargo metadata --format-version 1 --no-deps | jq -r '.packages[0].features | keys[]'` other than `default` appears in that section)
- [ ] AC10 — Items 01, 02, 03 and 05 have status `Done` before this item's How is approved. (checked by: `docs/specs/README.md` index)

## Constraints from CLAUDE.md

- Determinism and caching: no change to execution or the cache format. Removing `--seed` touches no cache key, since the seed is not part of the key (`src/replay/mod.rs:59-82`). AC5 replays the baseline from the installed binary.
- "All public items have /// doc comments": AC8 enforces it for the published API.
- Work stays on a local branch; publishing to crates.io is outward-facing and irreversible (versions can be yanked, not deleted), so only a person runs `cargo publish`.

## Risks and catches

- A published version cannot be deleted. Anything wrong in the first published API stays visible forever.
- Moving `planner` and `ui` into the binary crate (Decision R3): `src/main.rs:18-22` imports them through the library today (`dag_agent::planner::Planner`, `dag_agent::ui`). After the move they are modules of the binary and may use only the public library API (`config`, `engine`, `nodes`, `replay`, `state`). Anything they need from the library that is not public today must become public deliberately, and each such item widens the API that AC7 fixes. The plan decides the exact steps.
- `tests/planner.rs` and `tests/ui.rs` become unit tests inside the binary (Decision R3), with one exception: a binary's unit tests cannot run the binary itself (`CARGO_BIN_EXE_<name>` exists only for integration tests), so the two subprocess tests of `plan` move to `tests/cli.rs` instead (AC7a). Item 05 touches these tests before this item, and item 04 adds tests if it lands first; they move with the code.
- `ui` uses `nodes::format_inputs` and `nodes::user_message` (`src/ui/runner.rs:13`), which are `pub(crate)` today (`src/nodes/mod.rs:6`), and the planner uses `config::Dag::parse` (`src/planner.rs:102`), `pub(crate)` at `src/config/mod.rs:114`. Decision R3a settles these: the TUI computes keys through `ResponseCache::key_for` (item 01) instead of `format_inputs`, which stays private; `user_message` and `Dag::parse` become public. Net change: two items become public and one new function is added (AC7b).
- The published `engine` API also includes item 03's additions (its Decisions 03.6 and B2): `NodeExecutor::execute` returning `NodeResponse`, `NodeResponse` with `new`, `served`, `impl From<String>` and `impl From<&str> for NodeResponse`, and `ServedBy` with `ServedBy::new`; both structs are `#[non_exhaustive]`. The rest of item 03's public API is listed in its spec under "Public API changes".
- The published `replay` API also includes item 01's change of `ResponseCache::get` from `Option` to `Result` (Decision 01.12). It lands before this item (AC10), so 0.1.0 ships the `Result` form and no breaking change follows publishing.
- `replay` depends on `nodes` (`src/replay/mod.rs:17` uses `crate::nodes::format_inputs`). With `nodes` public this needs no change, but `nodes` is now API: its public items need `///` docs (AC8) and any change to them is a breaking change.
- The README tells users to set `FREELLMAPI_API_KEY` (`README.md` "Run It" section; the name is defined at `src/main.rs:24`) and to edit `BASE_URL` (`README.md:33`); item 02 must update both before the README is published as the crate's readme.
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
- **R3a Items the binary needs (answered 2026-12-18):** do not make `format_inputs` public. Add one public function, `ResponseCache::key_for(spec, inputs, ctx)`, which builds the key from the node, its inputs and the run context, and use it in both `CachedExecutor` and the TUI's `RecordingExecutor`, so the key is computed in one place (item 01 adds it, Decision 01.10). Make `nodes::user_message` public, with a doc comment, because it is the exact prompt sent to the model and the TUI shows it. Make `config::Dag::parse` public, because parsing a pipeline from a string is useful library API. Net change: two items become public and one new function is added.
- **R3b Subprocess tests (accepted reading, 2026-12-18):** the two tests in `tests/planner.rs` that run the binary as a subprocess move to `tests/cli.rs` with the same names (AC7a).
- **06.8 `wasm-tools` documentation (answered 2026-12-18):** yes, documented in the README under "Optional features", marked experimental. Since item 07 comes after this item, this item creates the section and item 07 adds the entry.

## Open questions

None.

## How

_Left empty until Status is `Approved`._
