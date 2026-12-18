# 04 — Iterative plan refinement

**Status:** In review
**Backlog item:** 04 · **Depends on:** none

## What

`dag-agent plan` repairs its own invalid output: when the generated TOML fails validation, the validation error is sent back to the model and it tries again, up to 3 repairs after the first try (4 model calls at most). A user can also refine an existing pipeline with a follow-up instruction, `dag-agent plan --refine pipeline.toml "add a fact-checker before the writer"`, instead of starting over. Every attempt, including `--dry-run`, is recorded in a response cache whose default name is derived from the goal, so running the same `plan` command again replays the session offline and gives the same TOML.

## Why

- **Problem:**
  - `plan` validates the model's answer once and gives up: `Planner::validate(&toml)` is called once and its error ends the command (`src/main.rs:185-192`). An answer with a cycle, a duplicate ID, an unknown input or more than 7 nodes is thrown away even though, for those errors, the message says what to fix (parse errors are different, see Risks).
  - `Planner::validate` rejects plans with more than `MAX_NODES = 7` nodes (`src/planner.rs:14`, `src/planner.rs:106-111`), while the prompt asks for 2–5 (`src/planner.rs:22`).
  - There is no way to change an existing plan: `plan` takes only a goal (`src/main.rs:78-89`).
  - A plan cannot be replayed: each `plan` writes to a new timestamped cache file (`src/main.rs:169`, `src/main.rs:298-302`), and `plan` has no `--replay` or `--cache` option (`src/main.rs:78-89`). `plan --dry-run` bypasses the cache entirely (`src/main.rs:172-179`), which the README lists as the only exception to "every LLM call goes through ResponseCache" (`README.md:165`).
- **Who hits it:** CLI users of `plan`; anyone who wants a reviewable, reproducible record of how a generated pipeline came about.
- **Cost of not doing it:** users re-run `plan` by hand until the model happens to produce valid TOML, paying for every attempt and keeping no record; refining a plan means editing TOML by hand or regenerating from scratch.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | Each repair is one more LLM call (at most 3 more), but it replaces a manual re-run that would cost the same call or more. Replayed plans make no calls. |
| Reliable | + | Fewer failed `plan` commands; every plan session, `--dry-run` included, is replayable; the README's one exception to "every LLM call goes through ResponseCache" disappears. |
| Lightweight | 0 | No new dependency; reuses `Planner`, `ResponseCache`, config validation and the `toml` crate already in use (`Cargo.toml:12`). |

## Why Rust helps here

Nothing specific. The repair loop is prompt engineering plus validation; the existing typed validation (`ConfigError`, `src/planner.rs:101-113`) gives precise error text, but Python with a schema validator could do the same.

## Non-goals

- Making the planner produce a good plan; only a valid one, and one the user asked for.
- Free-form multi-turn chat with the planner.
- Raising or removing the 7-node limit; refined plans keep it (Decision 04.4).
- Refinement from the TUI (Decision 04.3).
- Running the generated pipeline as part of `plan`.
- Retrying provider errors inside the repair loop; that is item 02's layer (Decision 04.7).

## Acceptance criteria

- [ ] AC1 — With a mock model that answers first with a cyclic plan and then with a valid one, `plan` succeeds, writes the valid TOML, and makes exactly 2 model calls. The second call's input contains the validation error text of the first. (checked by: `tests/plan_refinement.rs::invalid_plan_is_repaired`)
- [ ] AC2 — With a mock model that always answers with an invalid plan, `plan` makes exactly 4 model calls (1 try + 3 repairs), exits with code 1, writes no output file, and reports the last validation error and the attempt count (4). (checked by: `tests/plan_refinement.rs::repair_gives_up_after_max_attempts`)
- [ ] AC3 — When an attempt ends in an executor error (`ProviderError`, `Timeout`, `BudgetExhausted`), the loop stops at once: no further model call, exit code 1, the error is reported, and no output file is written. (checked by: `tests/plan_refinement.rs::executor_error_stops_the_loop`, mock failing on attempt 2, asserting 2 calls)
- [ ] AC4 — Every attempt goes through `ResponseCache`, with and without `--dry-run`. The cache file holds one line per attempt that received a response, including responses that then failed validation; an attempt ending in an executor error writes no line, since errors are not cached (`src/replay/mod.rs:157`, `src/replay/mod.rs:181-182`). `--dry-run` still writes no TOML output file. (checked by: `tests/plan_refinement.rs::every_attempt_is_cached`, `tests/plan_refinement.rs::dry_run_is_cached`)
- [ ] AC5 — Default cache path: `plan "<goal>"` uses `runs/plan_<h>.jsonl`, where `<h>` is the first 12 hex characters of the SHA-256 of the goal's UTF-8 bytes. `--cache <path>` overrides it. (checked by: `tests/plan_refinement.rs::cache_path_is_derived_from_goal`, `tests/plan_refinement.rs::cache_flag_overrides_path`)
- [ ] AC6 — Replay: running the same `plan` command a second time, with the session's cache file present and no API key set, makes 0 model calls and writes TOML byte-identical to the first run's. This holds for a session that needed repairs (AC1). (checked by: `tests/plan_refinement.rs::plan_session_replays_offline`)
- [ ] AC7 — Refinement: `plan --refine <file.toml> "<instruction>"` produces a valid pipeline; the model's input contains the existing TOML and the instruction; a refinement that fails validation is repaired by the same loop as AC1 and AC2. (checked by: `tests/plan_refinement.rs::existing_plan_is_refined`)
- [ ] AC8 — A refinement whose result has 8 nodes is rejected like any plan over `MAX_NODES = 7` and goes through the repair loop. (checked by: `tests/plan_refinement.rs::refined_plan_keeps_node_limit`)
- [ ] AC9 — Output file: by default the result is written to `generated.toml` (the existing `--output` default, `src/main.rs:83-84`), and the `--refine` input file is unchanged byte for byte. Only when `--output` names the input file is it overwritten. The case where `--output` is not given and the input file is itself `generated.toml` is Open question 4; this criterion does not cover it until then. (checked by: `tests/plan_refinement.rs::refine_writes_new_file_by_default`, `tests/plan_refinement.rs::refine_overwrites_only_when_asked`)
- [ ] AC10 — TOML parse failures: the repair input contains the `toml` crate's detailed error, including line and column, truncated to at most 1,000 characters. (checked by: `tests/plan_refinement.rs::parse_error_detail_is_fed_back`, with a mock answer that has a syntax error on a known line and one whose error message exceeds 1,000 characters)
- [ ] AC11 — A committed fixture cache of a plan session whose first attempt had a TOML parse error replays with 0 model calls, so a `toml` update that rewords its errors fails this test. (checked by: `tests/plan_refinement.rs::parse_error_session_fixture_replays`, fixture under `tests/fixtures/`)
- [ ] AC12 — The existing planner tests still pass unchanged, in particular `more_than_seven_nodes_are_rejected` and `cached_response_is_reused_for_the_same_goal_only`. (checked by: `cargo test --test planner`)

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: each first try, repair and refinement attempt is a separate cache entry, keyed by its full input (goal or existing TOML, instruction, and previous errors). `--dry-run` no longer bypasses the cache (Decision 04.1); the README line that lists it as an exception (`README.md:165`) is removed.
- Same inputs + same cache → same outputs: the input of attempt *n* is built only from the goal (or existing TOML and instruction) and the cached outputs and validation errors of attempts 1..*n*−1. Validation errors must therefore be deterministic text: no timestamps or absolute paths. Today generated TOML is parsed with the fixed path `<generated>` (`src/planner.rs:102`), which keeps paths out of the message.
- Topological sort must reject cycles at load time with a clear error: that error is what the repair loop feeds back, so its text must stay stable.
- The node ID is always `planner` (`src/planner.rs:52`); every attempt is distinguished by its key, not its node ID.

## Risks and catches

- `max_tokens` caps the length of the *reply*, not the input (`src/nodes/llm.rs:84`). Two separate risks follow: (a) a long TOML answer can be cut off at the default 4096 tokens (`src/config/mod.rs:73`) on any attempt, as today, which `RigNodeExecutor` reports as `BudgetExhausted` (`src/nodes/llm.rs:98-102`); per AC3 this stops the loop rather than starting a repair; (b) a repair input that includes previous answers and errors grows with each attempt (at most 3 repairs) and may exceed the provider's context window. Raising `max_tokens` addresses neither, and would change the planner's cache key (`src/replay/mod.rs:59-82`).
- `extract_toml` strips markdown fences (`src/planner.rs:120-140`); a repair answer may add prose or fences again.
- `plan` refuses to run without an API key even when a cache would answer (`src/main.rs:170`, `src/main.rs:327-330`), and a live run refuses an existing cache file (`src/main.rs:316-320`). AC6 needs both checks changed for `plan`, since a goal-derived path is meant to exist on the second run.
- Parse errors: `ConfigError::Parse` displays only "failed to parse config file `<generated>`" (`src/config/error.rs:19-25`), pinned by `tests/planner.rs:77-80`; the line, column and snippet live in the wrapped `toml::de::Error`. Decision 04.8 feeds back the detailed text, so the repair input of attempt 2 onward depends on the `toml` crate's message wording. A `toml` update that rewords errors changes those keys, and recorded sessions that contain a parse error stop replaying (they fall through to live calls). Containment: only `Cargo.lock` fixes the exact `toml` version; the minor pin `toml = "0.8"` (`Cargo.toml:12`) still admits 0.8.x patch releases that could reword errors. AC6 cannot detect such a change, since it records and replays within one build. Detection needs a committed fixture cache holding a session with a parse error, replayed with 0 live calls (AC11).
- Truncation to 1,000 characters must cut on a character boundary, not a byte offset, or it can split a multi-byte character.
- Item 01 pairs `--diff` entries by node ID with the last entry winning; a plan cache holds many entries with node ID `planner`, so `--diff` of two plan caches compares only the last attempt of each.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **04.1 `--dry-run`:** goes through the cache too, as the Critical Rules require.
- **04.2 Attempts:** at most 3 repair attempts after the first try, so 4 LLM calls in total.
- **04.3 Invocation:** a flag on the `plan` subcommand: `plan --refine <file.toml> "<instruction>"`. No TUI support now.
- **04.4 Node limit:** the 7-node limit applies to refined plans.
- **04.5 Cache location:** `runs/plan_<first 12 hex chars of the SHA-256 of the goal>.jsonl`, overridable with `--cache`, so the same goal replays from the same file.
- **04.6 Output:** write a new file by default (`--output`, default `generated.toml`). Overwrite the input only if `--output` names that same file.
- **04.7 Executor errors:** stop after an executor error. Retries belong to item 02's layer.
- **04.8 Parse errors:** send the `toml` crate's detailed error, including line and column, truncated to 1,000 characters.

## Open questions

1. Is the limit of 3 repairs fixed, or also a flag? Decision 04.2 sets the number but does not say.
2. `plan --refine` has an instruction but no goal. What is hashed for its default cache name: the instruction alone, or the instruction plus the input file's contents (so editing the file gives a new session)?
3. When the session's cache file exists but lacks an entry for the next attempt (for example a session that stopped on a provider error), should `plan` call the model live for the missing attempts and append to the file, or fail and ask for a different `--cache`?
4. `--output` defaults to `generated.toml` (`src/main.rs:83-84`), so `plan "<goal>"` followed by `plan --refine generated.toml "<instruction>"` with no `--output` would write over its own input. Does the implicit default count as "`--output` names the input file" (overwrite), or must the user pass `--output` explicitly (otherwise fail, or write to another default name)?

## How

_Left empty until Status is `Approved`._
