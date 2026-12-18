---
description: Write the what/why spec for every backlog item that has none. No code changes.
argument-hint: "[item number, e.g. 03 — optional; default: all missing]"
---

You are writing feature specs for dag-agent. This session changes **documentation only**.

Scope: $ARGUMENTS (if empty, every item in `docs/specs/README.md` whose Spec column is `—`).

## Rules

- Do not edit anything outside `docs/specs/`. No changes to `src/`, `tests/`, `Cargo.toml`, `Cargo.lock`, `ci/` or `.github/`.
- Write the what and the why only. Leave the `## How` section exactly as the template has it.
- Never set a status a person owns (`Approved`, `Plan approved`, `Done`).
- Every factual claim about the code cites `path:line`, and you have opened that line in this session. `docs/specs/BACKLOG.md` is a starting point, not proof: confirm each claim against the code, and say so in the spec if the code no longer matches.
- Acceptance criteria must be measurable and name the test, benchmark or command that checks them.
- Do not decide open questions. List them.

## Steps, for each item in order

1. Read `docs/specs/TEMPLATE.md`, the item's section in `docs/specs/BACKLOG.md`, `CLAUDE.md`, and the source files the item touches.
2. Write `docs/specs/NN-slug.md` from the template, with `**Status:** Draft`.
3. Use the `spec-reviewer` subagent on that file. Fix every issue it marks as blocking; list the rest under Open questions if you disagree with them.
4. Set `**Status:** In review` and update the item's row in the index in `docs/specs/README.md` (Spec link and Status).

## Finish

1. Run `git status --porcelain`. If anything outside `docs/specs/` changed, revert that change and say so.
2. Reply with a table: item, spec file, number of acceptance criteria, open questions for the person. Then stop.
