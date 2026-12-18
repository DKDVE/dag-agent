# 06 — `cargo publish` readiness

**Status:** In review
**Backlog item:** 06 · **Depends on:** 02, 05

## What

`cargo install dag-agent` installs a working CLI from crates.io, and library users get a deliberate, documented public API instead of every internal module. Every CLI flag that ships does something.

## Why

- **Problem:**
  - The crate cannot be published sensibly today. `Cargo.toml` has only `name`, `version`, `edition` and `license` (`Cargo.toml:1-5`): no `description`, `repository`, `readme`, `keywords` or `categories`, and no `include`/`exclude`, so a package would also carry `ci/` and other repo files.
  - The endpoint is hard-coded (`src/nodes/llm.rs:19`); a published binary could only talk to `localhost:3001` (fixed by item 02).
  - Seven dependencies use major-only requirements (`Cargo.toml:9`, `:10`, `:11`, `:13`, `:14`, `:19`, `:23`). Item 05 raises them to major.minor, which fixes the *minimum* versions only: Cargo requirements are caret by default, so `"1.43"` still accepts any later 1.x. A published crate resolves its dependencies afresh, and `cargo install` ignores `Cargo.lock` unless `--locked` is passed, so users may build against newer releases than the ones tested.
  - `--seed` is accepted with a default of 42 but used by nothing: its help text says "not used by any node yet" (`src/main.rs:70-72`), and the only use prints it in `--verbose` mode (`src/main.rs:135`). Publishing it makes it part of the CLI contract.
  - The library exposes every module as `pub`, including `ui` (`src/lib.rs:3-9`). Any internal change becomes a breaking change once published.
  - The name `dag-agent` is not taken on crates.io: `https://crates.io/api/v1/crates/dag-agent` returned HTTP 404 on 2026-12-18. This can change before publishing.
- **Who hits it:** anyone who wants to install without cloning; library users embedding the engine.
- **Cost of not doing it:** install requires cloning and building from source; an accidental public API that cannot be changed without semver breaks.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | No runtime change. |
| Reliable | + | A defined public API and CLI contract; `cargo publish --dry-run` checks the package builds from its own contents. |
| Lightweight | + | `include`/`exclude` keep the package to what is needed to build. Optional features (if decided) let library users skip the TUI. |

## Why Rust helps here

Specific: `cargo install` builds one self-contained binary with no runtime to install; `cargo publish --dry-run` verifies the packaged crate compiles in isolation. Item 00 measures the resulting install size against a Python equivalent. Nothing here makes any LLM call faster.

## Non-goals

- Actually running `cargo publish` (a person does that).
- Reaching 1.0 or promising API stability beyond what is decided below.
- Distribution channels other than crates.io (Homebrew, binaries on GitHub releases).

## Acceptance criteria

- [ ] AC1 — `cargo publish --dry-run` exits 0. (checked by: `cargo publish --dry-run`)
- [ ] AC2 — `cargo package --list` contains no file under `ci/`, `runs/`, `.claude/`, `.github/` or `docs/specs/`. (checked by: `cargo package --list | grep -E '^(ci|runs|\.claude|\.github|docs/specs)/'` prints nothing. A size limit for the `.crate` file is Open question 6.)
- [ ] AC3 — `Cargo.toml` has non-empty `description`, `repository`, `readme`, `keywords` and `categories`. (checked by: `cargo metadata --format-version 1 --no-deps | jq` reading each field)
- [ ] AC4 — Installing from the *packaged* crate (not the repo tree, so files wrongly excluded are caught) into an empty root gives a binary that runs `--validate` on `pipeline.toml` and replays the baseline to `ci/expected.txt`. (checked by: `cargo package && cargo install --path target/package/dag-agent-<version> --root "$ROOT"` with `ROOT=$(mktemp -d)`, then `"$ROOT/bin/dag-agent" --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0)
- [ ] AC5 — `--seed` either is removed (passing it is a usage error, exit code 2) or has a documented effect covered by a test, as decided in Open question 1. (checked by: `tests/cli.rs::seed_flag_behaviour`)
- [ ] AC6 — Every public item in the library has a `///` doc comment, and `cargo doc --no-deps` builds with no warnings. (checked by: `RUSTDOCFLAGS='-D missing_docs -D warnings' cargo doc --no-deps`)
- [ ] AC7 — The public API is the one decided in Open question 2; modules outside it are not reachable from outside the crate. (checked by: one `compile_fail` doctest per module outside the API, each doing `use dag_agent::<module>;`, run by `cargo test --doc`; these fail if the module becomes reachable again. If the crate ships binary-only, there is no library target and no doctests; the check is then `cargo metadata --format-version 1 --no-deps | jq '[.packages[0].targets[] | select(.kind[] == "lib")] | length'` printing `0`.)
- [ ] AC8 — Items 02 and 05 have status `Done` before this item's How is approved. (checked by: `docs/specs/README.md` index)

## Constraints from CLAUDE.md

- Determinism and caching: no change to execution or the cache format. AC4 replays the baseline from the installed binary. If Open question 1 puts `--seed` into the cache key, the key computed in `src/replay/mod.rs:59-82` changes; then the default seed must leave existing keys unchanged so `ci/baseline.jsonl` still replays (AC4), or a person must re-record the baseline before this item is done.
- "All public items have /// doc comments": AC6 enforces it for the published API.
- Work stays on a local branch; publishing to crates.io is outward-facing and irreversible (versions can be yanked, not deleted), so only a person runs `cargo publish`.

## Risks and catches

- A published version cannot be deleted. Anything wrong in the first published API stays visible forever.
- The README tells users to set `FREELLMAPI_API_KEY` (`README.md` "Run It" section; the name is defined at `src/main.rs:24`) and to edit `BASE_URL` (`README.md:33`); both must be updated by item 02 before the README is published as the crate's readme.
- `pipeline.toml` and `ci/` are used by tests and the README; excluding them from the package must not break `cargo test` on the packaged crate if tests are run from it.
- The README shows a hard-coded "Tests: 98 passing" badge (`README.md:8`) that will go stale on crates.io.
- `rig` pulls in many transitive dependencies; `cargo install` time for users is dominated by them. Item 05's profile settings affect this.

## Open questions

1. `--seed`: remove it, or give it a meaning (e.g. pass a seed to providers that accept one)? If kept, should it be part of the cache key?
2. Which modules form the public library API? Should the crate publish as binary-only first?
3. Should the TUI be a default-on Cargo feature so library users can build without `ratatui`/`crossterm` (`Cargo.toml:20-21`)?
4. Which version number for the first release (stay at `0.1.0`, `Cargo.toml:3`)?
5. Is the crate name `dag-agent` final? It must be re-checked right before publishing.
6. What size limit, in bytes, should the packaged `.crate` file stay under (`stat -c %s target/package/dag-agent-*.crate`)?
7. Should the README tell users to run `cargo install --locked`, so they build against the tested `Cargo.lock`?

## How

_Left empty until Status is `Approved`._
