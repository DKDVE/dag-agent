# 06 — `cargo publish` readiness

**Status:** In review
**Backlog item:** 06 · **Depends on:** 02, 03, 05

## What

`cargo install --locked dag-agent` installs a working CLI, version 0.1.0, from crates.io. Library users get a small, documented public API (`config`, `engine`, `replay`, `state`), marked unstable while the version is 0.x, instead of every internal module. Every CLI flag that ships does something: the unused `--seed` is gone. The packaged crate is at most 200 KiB.

## Why

- **Problem:**
  - The crate cannot be published sensibly today. `Cargo.toml` has only `name`, `version`, `edition` and `license` (`Cargo.toml:1-5`): no `description`, `repository`, `readme`, `keywords` or `categories`, and no `include`/`exclude`, so a package would also carry `ci/`, `docs/` and other repo files.
  - The endpoint is hard-coded (`src/nodes/llm.rs:19`); a published binary could only talk to `localhost:3001` (fixed by item 02).
  - Seven dependencies use major-only requirements (`Cargo.toml:9`, `:10`, `:11`, `:13`, `:14`, `:19`, `:23`). Item 05 raises them to major.minor, which fixes the *minimum* versions only: Cargo requirements are caret by default, so `"1.43"` still accepts any later 1.x. A published crate resolves its dependencies afresh, and `cargo install` ignores `Cargo.lock` unless `--locked` is passed, so users may build against newer releases than the ones tested.
  - `--seed` is accepted with a default of 42 but used by nothing: its help text says "not used by any node yet" (`src/main.rs:70-72`), and the only use prints it in `--verbose` mode (`src/main.rs:135`). Publishing it makes it part of the CLI contract.
  - Item 03 changes the public `NodeExecutor` interface (its Decision 03.6); that breaking change must land before the API is published.
  - The library exposes every module as `pub`, including `nodes`, `planner` and `ui` (`src/lib.rs:3-9`). Any internal change becomes a breaking change once published.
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
- [ ] AC7 — The public API is exactly `config`, `engine`, `replay` and `state`. Every other module (`nodes`, `planner`, `ui` today) is not reachable from outside the crate. (checked by: `grep -E '^pub mod' src/lib.rs` prints exactly the four lines `pub mod config;`, `pub mod engine;`, `pub mod replay;`, `pub mod state;`, and `src/lib.rs` has no `pub use` of another module; plus one `compile_fail` doctest per non-public module, each doing `use dag_agent::<module>;`, run by `cargo test --doc`, paired with one passing doctest that imports `dag_agent::config`)
- [ ] AC8 — Every public item has a `///` doc comment, `cargo doc --no-deps` builds with no warnings, and the crate-level documentation states that the API is unstable while the version is 0.x. (checked by: `RUSTDOCFLAGS='-D missing_docs -D warnings' cargo doc --no-deps`; `grep -n 'unstable' src/lib.rs`)
- [ ] AC9 — The README's install instructions use `cargo install --locked dag-agent`. (checked by: `grep -c 'cargo install --locked dag-agent' README.md` prints at least `1`)
- [ ] AC10 — Items 02, 03 and 05 have status `Done` before this item's How is approved. (checked by: `docs/specs/README.md` index)

## Constraints from CLAUDE.md

- Determinism and caching: no change to execution or the cache format. Removing `--seed` touches no cache key, since the seed is not part of the key (`src/replay/mod.rs:59-82`). AC5 replays the baseline from the installed binary.
- "All public items have /// doc comments": AC8 enforces it for the published API.
- Work stays on a local branch; publishing to crates.io is outward-facing and irreversible (versions can be yanked, not deleted), so only a person runs `cargo publish`.

## Risks and catches

- A published version cannot be deleted. Anything wrong in the first published API stays visible forever.
- The binary uses the modules that become private: `src/main.rs:18-22` imports `dag_agent::nodes::RigNodeExecutor`, `dag_agent::planner::Planner` and `dag_agent::ui`. `main.rs` is a separate crate target, so once these modules are private it can no longer import them through the library. The How must move the binary-only code or re-export what the binary needs, without widening the public API that AC7 checks.
- `replay` depends on `nodes`: `src/replay/mod.rs:17` uses `crate::nodes::format_inputs` to compute keys. A private `nodes` is fine inside the crate, but no public signature in `config`, `engine`, `replay` or `state` may name a type from a private module, or the crate fails to compile.
- The README tells users to set `FREELLMAPI_API_KEY` (`README.md` "Run It" section; the name is defined at `src/main.rs:24`) and to edit `BASE_URL` (`README.md:33`); item 02 must update both before the README is published as the crate's readme.
- `pipeline.toml` and `ci/` are used by tests and the README; excluding `ci/` from the package means `cargo test` cannot run from the packaged crate. `cargo publish --dry-run` only builds, so AC1 does not catch it; tests run from the repo.
- The README shows a hard-coded "Tests: 98 passing" badge (`README.md:8`) that will go stale on crates.io.
- `rig` pulls in many transitive dependencies; `cargo install` time for users is dominated by them. Item 05's profile settings affect this.
- The name: `dag-agent` is final only if still free at publish time (Decision 06.5). Re-checking it is part of the person's publish step, not an acceptance criterion here.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **06.1 `--seed`:** remove it. Nothing uses it, and a seed would have to become part of the cache key if it ever had a meaning.
- **06.2 Public API:** a small public library API: `config`, `engine`, `replay` and `state`. The other modules are private. The API is documented as unstable while the version is 0.x.
- **06.3 TUI feature:** `tui` is a default-on feature, the same as Decision 05.5 (item 05 delivers it).
- **06.4 Version:** 0.1.0.
- **06.5 Name:** `dag-agent` is final, if it is still free on crates.io at publish time.
- **06.6 Package size:** at most 200 KiB for the packaged `.crate` file. Exclude `ci/`, `docs/`, `.claude/`, `bench/` and the sample `.txt` files.
- **06.7 Install command:** the README recommends `cargo install --locked dag-agent`.

## Open questions

1. Does the published crate document item 07's `wasm-tools` feature (in the README or crate docs), given it is off by default? Item 07's Open question 1 asks the same; one answer covers both.

## How

_Left empty until Status is `Approved`._
