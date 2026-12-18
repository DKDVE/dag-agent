# NN — Feature name

**Status:** Draft
**Backlog item:** NN · **Depends on:** none

## What

One paragraph a user of dag-agent would understand: what they can do after this ships that they cannot do now.

## Why

- **Problem:** what goes wrong today. Cite the code as `path:line`.
- **Who hits it:** CLI user, CI pipeline, library user, TUI user.
- **Cost of not doing it:** what breaks or stays slow, heavy or unreliable.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | | |
| Reliable | | |
| Lightweight | | |

A `−` is allowed only if the spec says how to contain it (for example, a Cargo feature that is off by default).

## Why Rust helps here

What Rust specifically makes possible or cheaper for this feature, compared with Python. Write "nothing specific" if that is the honest answer.

## Non-goals

What this feature deliberately does not do.

## Acceptance criteria

Every criterion must be checkable by a test, a benchmark or a command. No adjectives without numbers.

- [ ] AC1 — … (checked by: `tests/<file>.rs::<test>`)
- [ ] AC2 — … (checked by: …)

## Constraints from CLAUDE.md

Which Critical Rules apply and how the feature keeps them, in particular: same inputs + same cache gives the same outputs, and every LLM call goes through `ResponseCache`.

## Risks and catches

Known traps, with evidence from the code.

## Open questions

Decisions only a person can make. Claude lists them and does not decide them.

## How

_Left empty until Status is `Approved`._
