# Claude Code setup for dag-agent

This folder makes Claude Code work on dag-agent in a fixed, gated way:
**what and why first, then how, then code**, with a person approving each stage.

## Start a session

Open a new Claude Code session in the `dag-agent` folder and type one of:

| Command | Use it for |
|---|---|
| `/write-specs` | Write the what/why spec for every backlog item. Documentation only. |
| `/write-specs 03` | The same, for one item. |
| `/next-feature` | Move the first unfinished item forward by one stage, then stop. |
| `/verify` | Run fmt, clippy, tests and the CI replay, and fix failures. |

After each run, read the spec or branch Claude points you to. To let it continue, change the
spec's `**Status:**` line (`In review` → `Approved`, or `Plan in review` → `Plan approved`) and
run `/next-feature` again in a new session. The full status flow is in `docs/specs/README.md`.

## What is in here

| Path | Purpose |
|---|---|
| `commands/` | The slash commands above |
| `agents/spec-reviewer.md` | Read-only reviewer for specs and plans |
| `agents/rust-reviewer.md` | Read-only reviewer for code diffs against `CLAUDE.md` |
| `hooks/protect-baselines.sh` | Blocks edits to `ci/baseline.jsonl` and `ci/expected.txt` |
| `hooks/format-rust.sh` | Runs `rustfmt` on each Rust file Claude edits |
| `hooks/stop-check.sh` | Runs `cargo check` before Claude finishes, if Rust files changed |
| `scripts/verify.sh` | The quality gate behind `/verify` |
| `settings.json` | Hooks, plus permissions: cargo and local git commands run without asking; `git push`, `git reset --hard`, `git clean` and `cargo publish` are denied |

The hooks are bash scripts and assume Claude Code runs inside WSL or Linux, where `cargo` is.
If your toolchain is older than the one `rig` needs, set `VERIFY_CARGO_FLAGS=--ignore-rust-version`.
