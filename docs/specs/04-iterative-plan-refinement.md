# 04 — Iterative plan refinement

**Status:** In review
**Backlog item:** 04 · **Depends on:** none

## What

`dag-agent plan` repairs its own invalid output: when the generated TOML fails validation, the validation error is sent back to the model and it tries again, up to a fixed number of attempts. A user can also refine an existing pipeline with a follow-up instruction ("add a fact-checker before the writer") instead of starting over. Every attempt is recorded in the response cache, so a plan session can be replayed offline and gives the same TOML.

## Why

- **Problem:**
  - `plan` validates the model's answer once and gives up: `Planner::validate(&toml)` is called once and its error ends the command (`src/main.rs:185-192`). An answer with a cycle, a duplicate ID, an unknown input or more than 7 nodes is thrown away even though the error message says exactly what to fix.
  - `Planner::validate` rejects plans with more than `MAX_NODES = 7` nodes (`src/planner.rs:14`, `src/planner.rs:106-111`), while the prompt asks for 2–5 (`src/planner.rs:22`).
  - There is no way to change an existing plan: `plan` takes only a goal (`src/main.rs:78-89`).
  - A plan cannot be replayed: each `plan` writes to a new timestamped cache file (`src/main.rs:169`, `src/main.rs:298-302`), and `plan` has no `--replay` or `--cache` option (`src/main.rs:78-89`). `plan --dry-run` bypasses the cache entirely (`src/main.rs:172-179`), which the README lists as the only exception to "every LLM call goes through ResponseCache" (`README.md:165`).
- **Who hits it:** CLI users of `plan`; anyone who wants a reviewable, reproducible record of how a generated pipeline came about.
- **Cost of not doing it:** users re-run `plan` by hand until the model happens to produce valid TOML, paying for every attempt and keeping no record; refining a plan means editing TOML by hand or regenerating from scratch.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | Each repair is one more LLM call, but it replaces a manual re-run that would cost the same call or more. Replayed plans make no calls. |
| Reliable | + | Fewer failed `plan` commands; plan sessions become replayable. |
| Lightweight | 0 | No new dependency; reuses `Planner`, `ResponseCache` and config validation. |

## Why Rust helps here

Nothing specific. The repair loop is prompt engineering plus validation; the existing typed validation (`ConfigError`, `src/planner.rs:101-113`) gives precise error text, but Python with a schema validator could do the same.

## Non-goals

- Making the planner produce a good plan; only a valid one, and one the user asked for.
- Free-form multi-turn chat with the planner.
- Raising or removing the 7-node limit (an open question, not a goal).
- Running the generated pipeline as part of `plan`.

## Acceptance criteria

- [ ] AC1 — With a mock model that answers first with a cyclic plan and then with a valid one, `plan` succeeds, writes the valid TOML, and makes exactly 2 model calls. The second call's input contains the validation error text of the first. (checked by: `tests/plan_refinement.rs::invalid_plan_is_repaired`)
- [ ] AC2 — With a mock model that always answers with an invalid plan, `plan` stops after N attempts, where N is answered by Open question 2, exits with code 1, writes no output file, and reports the last validation error and the attempt count. (checked by: `tests/plan_refinement.rs::repair_gives_up_after_max_attempts`)
- [ ] AC3 — Every attempt goes through `ResponseCache`, and the cache file holds one line per attempt that received a response, including responses that then failed validation. Attempts that end in an executor error (`ProviderError`, `Timeout`, `BudgetExhausted`) write no line, since errors are not cached (`src/replay/mod.rs:157`, `src/replay/mod.rs:181-182`); what the loop does after such an error is Open question 7. (checked by: `tests/plan_refinement.rs::every_attempt_is_cached`)
- [ ] AC4 — Replaying a recorded plan session from its cache file with no API key set makes 0 model calls and writes byte-identical TOML. (checked by: `tests/plan_refinement.rs::plan_session_replays_offline`)
- [ ] AC5 — Refining an existing pipeline with an instruction produces a valid pipeline; the refinement's input to the model contains the existing TOML and the instruction; a refinement that would fail validation is repaired by the same loop as AC1. (checked by: `tests/plan_refinement.rs::existing_plan_is_refined`)
- [ ] AC6 — The existing planner tests still pass unchanged, in particular `more_than_seven_nodes_are_rejected` and `cached_response_is_reused_for_the_same_goal_only`. (checked by: `cargo test --test planner`)

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: each repair and refinement attempt is a separate cache entry, keyed by its full input (goal or existing TOML, instruction, and previous errors). Whether `--dry-run` also records is Open question 1.
- Same inputs + same cache → same outputs: the input of attempt *n* is built only from the goal and the cached outputs and validation errors of attempts 1..*n*−1. Validation errors must therefore be deterministic text: no timestamps or absolute paths. Today generated TOML is parsed with the fixed path `<generated>` (`src/planner.rs:102`), which keeps paths out of the message.
- Topological sort must reject cycles at load time with a clear error: that error is what the repair loop feeds back, so its text must stay stable.
- The node ID is always `planner` (`src/planner.rs:52`); every attempt is distinguished by its key, not its node ID.

## Risks and catches

- `max_tokens` caps the length of the *reply*, not the input (`src/nodes/llm.rs:84`). Two separate risks follow: (a) a long TOML answer can be cut off at the default 4096 tokens (`src/config/mod.rs:73`) on any attempt, as today, which `RigNodeExecutor` reports as `BudgetExhausted` (`src/nodes/llm.rs:98-102`), not as a validation error; (b) a repair input that includes previous answers and errors grows with each attempt and may exceed the provider's context window. Raising `max_tokens` addresses neither, and would change the planner's cache key (`src/replay/mod.rs:59-82`).
- `extract_toml` strips markdown fences (`src/planner.rs:120-140`); a repair answer may add prose or fences again.
- `plan` refuses to run without an API key even when a cache would answer (`src/main.rs:170`, `src/main.rs:327-330`); offline replay (AC4) needs that check changed for the replay case.
- Item 01 pairs `--diff` entries by node ID; a plan cache holds many entries with node ID `planner`, which is the ambiguous case listed there.
- Parse failures give the model nothing to act on: `ConfigError::Parse` displays only "failed to parse config file `<generated>`" (`src/config/error.rs:19-25`), pinned by `tests/planner.rs:77-80`. The line, column and snippet live in the boxed `toml::de::Error` it wraps. So the Why claim that the error "says exactly what to fix" holds for cycles, duplicates, unknown inputs and too many nodes, not for parse errors. Feeding back the wrapped `toml` error instead makes the repair input depend on the `toml` crate's message text: a dependency bump would change the keys of attempt 2 onward, and recorded sessions would stop replaying. See Open question 8.

## Open questions

1. Should `plan --dry-run` start recording to a cache (changing documented behaviour, `README.md:165`), or keep bypassing it?
2. Maximum number of repair attempts, and is it a flag?
3. How is refinement invoked: a flag on `plan` (e.g. an existing TOML plus an instruction), a separate subcommand, or the TUI?
4. Does a refined plan still have to satisfy `MAX_NODES = 7`, or may refinement grow a plan beyond it?
5. Where does a plan session's cache live, and how does a user name it for replay (today it is always `runs/plan_<timestamp>.jsonl`)?
6. Should a refinement overwrite the input file or always write a new file?
7. When an attempt ends in an executor error rather than a validation error, should the loop stop at once, or retry? A retry after an uncached error makes a replay of that session call the provider again, which conflicts with AC4.
8. For TOML parse failures, which text is fed back: the top-level `ConfigError` message (stable, but uninformative) or the `toml` crate's detailed error (useful, but tied to the crate version and so to replayability)?

## How

_Left empty until Status is `Approved`._
