---
description: Move the first unfinished feature forward by exactly one stage, then stop for a person.
---

You move dag-agent's roadmap forward by **one stage of one item**, then stop. The stages and who owns each status are in `docs/specs/README.md`. Read it first.

## 1. Pick the item

Take the first row of the index in `docs/specs/README.md` whose status is not `Done`. Read its spec file, if there is one, and use the spec's own `**Status:**` line as the truth.

## 2. Do the one stage that matches its status

| Status | Your action |
|---|---|
| `Not started` or `Draft` | Run the `/write-specs` workflow for this item only (`.claude/commands/write-specs.md`). End at `In review`. |
| `In review` | Do nothing. Tell the person the spec is waiting for them, with its path, and stop. |
| `Approved` | Write the plan (below). End at `Plan in review`. |
| `Plan in review` | Do nothing. Tell the person the plan is waiting for them, and stop. |
| `Plan approved` | Build it (below). End at `Ready to merge`. |
| `In progress` | Continue building from the branch and the spec's checklist. |
| `Ready to merge` | Do nothing. Tell the person the branch is ready for review, and stop. |

You never set `Approved`, `Plan approved` or `Done`. If the status line looks hand-edited in a way you do not understand, stop and ask.

## Writing the plan

Fill the spec's `## How` section only:
- Design: types, functions and modules that change, with the reason for each.
- Files touched, and every public API change.
- Test plan: which acceptance criterion each new test checks, plus any proptest invariants.
- Cache format and determinism: how old `ci/baseline.jsonl` files still replay.
- Effect on binary size and build time, if a dependency is added.
- Ordered steps small enough to commit one by one.

Run the spec-reviewer, fix every BLOCKING issue, and repeat until its verdict is 'ready for a person'. Then set `**Status:** Plan in review`, update the index, stop. No code yet.

## Building

1. `git switch -c feat/NN-slug` from `master` (or switch to it if it exists).
2. Set `**Status:** In progress`.
3. Follow the plan's steps in order. For each step: write the failing test first, make it pass, run `cargo check`, commit with a Conventional Commits message.
4. Run `/verify`. Fix everything it reports. Do not change `ci/baseline.jsonl` or `ci/expected.txt`; if the plan requires new baselines, stop and tell the person the exact commands to record them.
5. Use the `rust-reviewer` subagent on `git diff master...HEAD`. Fix blocking issues, re-run `/verify`.
6. Tick the acceptance criteria in the spec that are now proven, with the test names. Set `**Status:** Ready to merge`, update the index, commit.
7. Never push, never merge, never open a pull request. Reply with: branch name, commits, criteria met and not met, anything the person must decide.
