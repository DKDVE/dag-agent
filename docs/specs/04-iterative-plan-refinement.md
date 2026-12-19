# 04 — Iterative plan refinement

**Status:** Plan in review
**Backlog item:** 04 · **Depends on:** 02 (`plan --refine` uses the refined file's `[provider]`, Decision 02.9)

## What

`dag-agent plan` repairs its own invalid output: when the generated TOML fails validation, the validation error is sent back to the model and it tries again, up to 3 repairs after the first try by default (4 model calls at most), set with `--max-repairs N` from 0 to 10. A user can also refine an existing pipeline with a follow-up instruction, `dag-agent plan --refine pipeline.toml "add a fact-checker before the writer"`, instead of starting over. Every attempt, including `--dry-run`, is recorded in a response cache whose default name is derived from the goal (or, for `--refine`, from the input file's contents and the instruction), so running the same `plan` command again replays the session offline and gives the same TOML; to get a fresh attempt for the same goal, pass another `--cache`. `plan --refine` never overwrites its input unless `--output` names it explicitly.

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
| Faster | 0 | Each repair is one more LLM call (3 more by default, at most 10 with `--max-repairs`), but it replaces a manual re-run that would cost the same call or more. Worst case with defaults: 4 calls, each bounded by the 60 s planner budget (retries on connection errors, 429 and 5xx included), about 240 s; with `--max-repairs 10`, about 660 s. A hung request costs at most one 60 s budget, once, since a timeout ends the loop (AC3). Replayed plans make no calls. |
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
- [ ] AC2 — With a mock model that always answers with an invalid plan, `plan` makes exactly 4 model calls (1 try + 3 repairs), exits with code 1, writes no output file, and reports the last validation error and the attempt count (4). With `--max-repairs 0` it makes exactly 1 call; with `--max-repairs 10`, exactly 11. `--max-repairs 11` or `-1` is a usage error with exit code 2 and no model call. (checked by: `tests/plan_refinement.rs::repair_gives_up_after_max_attempts`, `tests/plan_refinement.rs::max_repairs_flag_sets_the_limit`, `tests/plan_refinement.rs::max_repairs_out_of_range_is_rejected`)
- [ ] AC3 — When an attempt ends in an executor error (`ProviderError`, `Timeout`, `BudgetExhausted`), the loop stops at once: no further model call, exit code 1, the error is reported, and no output file is written. (checked by: `tests/plan_refinement.rs::executor_error_stops_the_loop`, mock failing on attempt 2, asserting 2 calls)
- [ ] AC4 — Every attempt goes through `ResponseCache`, with and without `--dry-run`. The cache file holds one line per attempt that received a response, including responses that then failed validation; an attempt ending in an executor error writes no line, since errors are not cached (`src/replay/mod.rs:157`, `src/replay/mod.rs:181-182`). `--dry-run` still writes no TOML output file. (checked by: `tests/plan_refinement.rs::every_attempt_is_cached`, `tests/plan_refinement.rs::dry_run_is_cached`)
- [ ] AC5 — Default cache path: `plan "<goal>"` uses `runs/plan_<h>.jsonl`, where `<h>` is the first 12 hex characters of the SHA-256 of the goal's UTF-8 bytes. `plan --refine <file> "<instruction>"` uses `runs/plan_<h>.jsonl` with `<h>` the first 12 hex characters of the SHA-256 of the input file's bytes followed by the instruction's UTF-8 bytes, so editing the file or the instruction gives a new session. `--cache <path>` overrides both. (checked by: `tests/plan_refinement.rs::cache_path_is_derived_from_goal`, `tests/plan_refinement.rs::refine_cache_path_is_derived_from_file_and_instruction`, `tests/plan_refinement.rs::cache_flag_overrides_path`)
- [ ] AC6 — Replay: running the same `plan` command a second time, with the session's cache file present and no API key set, makes 0 model calls and writes TOML byte-identical to the first run's. This holds for a session that needed repairs (AC1) and for a `--refine` session. When the cache file exists but lacks the entry for an attempt (e.g. the first run stopped on a provider error), recorded attempts are served from it and the missing ones are live calls, appended to the same file, with the same warning a CLI `--replay` miss prints (Decision 02.6). (checked by: `tests/plan_refinement.rs::plan_session_replays_offline`, `tests/plan_refinement.rs::refine_session_replays_offline`, `tests/plan_refinement.rs::partial_session_resumes_live_with_warning`)
- [ ] AC7 — Refinement: `plan --refine <file.toml> "<instruction>"` produces a valid pipeline; the model's input contains the existing TOML and the instruction; a refinement that fails validation is repaired by the same loop as AC1 and AC2. Its request goes where a run of that file would go: `DAG_AGENT_BASE_URL` if set, otherwise the file's default provider (the `[provider]` shorthand, or, once item 03 lands, the one named by `default_provider`), otherwise `http://localhost:3001/v1` (Decisions 02.1, 02.9). An input file that is missing or fails validation is reported with exit code 1 and no model call. (checked by: `tests/plan_refinement.rs::existing_plan_is_refined`, `tests/plan_refinement.rs::refine_uses_file_provider`, `tests/plan_refinement.rs::refine_env_overrides_file_provider`, `tests/plan_refinement.rs::invalid_refine_input_is_rejected`)
- [ ] AC8 — A refinement whose result has 8 nodes is rejected like any plan over `MAX_NODES = 7` and goes through the repair loop. (checked by: `tests/plan_refinement.rs::refined_plan_keeps_node_limit`)
- [ ] AC9 — Output file: by default the result is written to `generated.toml` (the existing `--output` default, `src/main.rs:83-84`), and the `--refine` input file is unchanged byte for byte. Only when an explicit `--output` names the input file is it overwritten. When `--output` is not given and the input file is the default output (`generated.toml`), `plan --refine` refuses with exit code 1, an error asking for an explicit `--output`, no model call, and the file unchanged. (checked by: `tests/plan_refinement.rs::refine_writes_new_file_by_default`, `tests/plan_refinement.rs::refine_overwrites_only_when_asked`, `tests/plan_refinement.rs::refine_of_default_output_needs_explicit_output`)
- [ ] AC10 — TOML parse failures: the repair input contains the `toml` crate's detailed error, including line and column, truncated to at most 1,000 characters. (checked by: `tests/plan_refinement.rs::parse_error_detail_is_fed_back`, with a mock answer that has a syntax error on a known line and one whose error message exceeds 1,000 characters)
- [ ] AC11 — A committed fixture cache of a plan session whose first attempt had a TOML parse error replays with 0 model calls, so a `toml` update that rewords its errors fails this test. (checked by: `tests/plan_refinement.rs::parse_error_session_fixture_replays`, fixture under `tests/fixtures/`)
- [ ] AC12 — The existing planner tests still pass, in particular `more_than_seven_nodes_are_rejected` and `cached_response_is_reused_for_the_same_goal_only`; the only change allowed is the API-key variable name (Decision 02.2). (checked by: `cargo test --test planner`; once item 06 moves the planner into the binary crate, the same tests run as its unit tests, except the two subprocess tests, which run from `tests/cli.rs` (06 Decision R3b))

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: each first try, repair and refinement attempt is a separate cache entry, keyed by its full input (goal or existing TOML and instruction, plus previous answers and errors). `--dry-run` no longer bypasses the cache (Decision 04.1); the README line that lists it as an exception (`README.md:165`) is removed.
- Same inputs + same cache → same outputs: the input of attempt *n* is built only from the goal (or existing TOML and instruction) and the cached outputs and validation errors of attempts 1..*n*−1. Validation errors must therefore be deterministic text: no timestamps or absolute paths. Today generated TOML is parsed with the fixed path `<generated>` (`src/planner.rs:102`), which keeps paths out of the message.
- Topological sort must reject cycles at load time with a clear error: that error is what the repair loop feeds back, so its text must stay stable.
- The node ID is always `planner` (`src/planner.rs:52`); every attempt is distinguished by its key, not its node ID.

## Risks and catches

- `max_tokens` caps the length of the *reply*, not the input (`src/nodes/llm.rs:84`). Two separate risks follow: (a) a long TOML answer can be cut off at the default 4096 tokens (`src/config/mod.rs:73`) on any attempt, as today, which `RigNodeExecutor` reports as `BudgetExhausted` (`src/nodes/llm.rs:98-102`); per AC3 this stops the loop rather than starting a repair; (b) a repair input that includes previous answers and errors grows with each attempt (3 repairs by default, up to 10) and may exceed the provider's context window. Raising `max_tokens` addresses neither, and would change the planner's cache key (`src/replay/mod.rs:59-82`).
- `extract_toml` strips markdown fences (`src/planner.rs:120-140`); a repair answer may add prose or fences again.
- `plan` refuses to run without an API key even when a cache would answer (`src/main.rs:170`, `src/main.rs:327-330`), and a live run refuses an existing cache file (`src/main.rs:316-320`). AC6 needs both checks changed for `plan`, since a goal-derived path is meant to exist on the second run. A consequence of Decision 04.5: a recorded failed session (AC2) also replays, so a fresh attempt at the same goal needs another `--cache`.
- Item 06 moves `planner` into the binary crate (its Decision R3), and `tests/planner.rs` becomes unit tests there. The tests this item adds should be written so they can move with it.
- Item 02 renames the API key variable (Decision 02.2); `tests/planner.rs:183` asserts the old name, so whichever of 02 and 04 lands second updates that assertion.
- Parse errors: `ConfigError::Parse` displays only "failed to parse config file `<generated>`" (`src/config/error.rs:19-25`), pinned by `tests/planner.rs:77-80`; the line, column and snippet live in the wrapped `toml::de::Error`. Decision 04.8 feeds back the detailed text, so the repair input of attempt 2 onward depends on the `toml` crate's message wording. A `toml` update that rewords errors changes those keys, and recorded sessions that contain a parse error stop replaying (they fall through to live calls). Containment: only `Cargo.lock` fixes the exact `toml` version; the minor pin `toml = "0.8"` (`Cargo.toml:12`) still admits 0.8.x patch releases that could reword errors. AC6 cannot detect such a change, since it records and replays within one build. Detection needs a committed fixture cache holding a session with a parse error, replayed with 0 live calls (AC11).
- Truncation to 1,000 characters must cut on a character boundary, not a byte offset, or it can split a multi-byte character.
- Item 01 pairs `--diff` entries by node ID with the last entry winning; a plan cache holds many entries with node ID `planner`, so `--diff` of two plan caches compares only the last attempt of each.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **04.1 `--dry-run`:** goes through the cache too, as the Critical Rules require.
- **04.2 Attempts:** at most 3 repair attempts after the first try, so 4 LLM calls in total (made a flag by 04.9).
- **04.3 Invocation:** a flag on the `plan` subcommand: `plan --refine <file.toml> "<instruction>"`. No TUI support now.
- **04.4 Node limit:** the 7-node limit applies to refined plans.
- **04.5 Cache location:** `runs/plan_<first 12 hex chars of the SHA-256 of the goal>.jsonl`, overridable with `--cache`, so the same goal replays from the same file.
- **04.6 Output:** write a new file by default (`--output`, default `generated.toml`). Overwrite the input only if `--output` names that same file.
- **04.7 Executor errors:** stop after an executor error. Retries belong to item 02's layer.
- **04.8 Parse errors:** send the `toml` crate's detailed error, including line and column, truncated to 1,000 characters.
- **04.9 Repair flag (answered 2026-12-18):** a flag, `--max-repairs N`, default 3, allowed range 0 to 10.
- **04.10 Cache name for `--refine` (answered 2026-12-18):** `runs/plan_<first 12 hex chars of the SHA-256 of the input file's contents plus the instruction>.jsonl`, overridable with `--cache`.
- **04.11 Partly recorded session (answered 2026-12-18):** the cache file is used as a normal cache: hits replay, misses make live calls with a warning, the same as 02.6.
- **04.12 `--refine generated.toml` with the default `--output` (answered 2026-12-18):** refuse with an error asking for an explicit `--output`. Only an explicit `--output` naming the input file overwrites it (04.6).
- **04.13 Dependency on item 02 (accepted 2026-12-18):** this item depends on 02, since `plan --refine` uses the refined file's provider. With named providers (item 03), `DAG_AGENT_BASE_URL` overrides only the file's default provider (Decision 03.12), so AC7's precedence stays as written.

## Open questions

None.

## How

Line numbers below are from `master` at `a024059`. The approved What, Why, Constraints and Risks were written against an earlier `master` and are left as approved. At `a024059` those places are: the single validation `src/main.rs:228-235`; `MAX_NODES` `src/planner.rs:14`, its check `:122-127`; the prompt's 2–5 nodes `:22`; the `plan` subcommand `src/main.rs:84-95`; the timestamped cache `:209`, `:269-272`; `--dry-run` skipping the cache `:215-222`; the README exception `README.md:233`; the key and endpoint checks `src/main.rs:314-350` (existing cache refused `:325-329`); `ConfigError::Parse` `src/config/error.rs:20-26`; `<generated>` `src/planner.rs:106`; `extract_toml` `:136-156`; node ID `:52`.

**Correction to AC6 (no change to what it requires).** AC6 asks for "the same warning a CLI `--replay` miss prints". The CLI prints no warning on a single miss: it warns only when the whole cache file is absent (`src/main.rs:330-335`), and a miss in an existing file is a silent live call. `plan` cannot reuse that line, since its file does exist. The plan prints its own line on each miss, in the same form: ``warning: cache file `runs/plan_<h>.jsonl` has no response for this attempt, so it makes a live LLM call``. Open question P1 asks the person to confirm the wording.

### What the code already provides

- `CachedExecutor` (`src/replay/mod.rs:387-411`, inner executor only on a miss at `:404-408`) caches any `NodeSpec` with any inputs. Errors are not cached. A repair attempt is just a node call with different inputs, so it gets its own key and line, and no cache code changes.
- `format_inputs` (`src/nodes/llm.rs:296-314`) turns `spec.inputs` into one user message, `## <id>\n\n<text>` per input, in the order of `spec.inputs`. The loop builds each attempt as a list of named sections, and the prompt and the key follow from that.
- `ProviderSet::from_env(&dag)` (`src/nodes/provider.rs:355`) already applies `DAG_AGENT_BASE_URL` to the default provider only (Decision 03.12). `default_provider()` (`:368`) gives the provider AC7 asks for.
- `Dag` and `ProviderSpec` derive `PartialEq` (`src/config/mod.rs:13`, `:40`), so a refined file's provider settings can be compared with the input's.
- The planner's first-try spec, `{ id: "planner", model: "openai:auto", preamble: SYSTEM_PROMPT, inputs: ["goal"] }` (`src/planner.rs:76-87`), is kept exactly. So the first attempt for a goal has the same key as today, `cached_response_is_reused_for_the_same_goal_only` (AC12) holds, and a timestamped cache recorded before this item still answers the first attempt when passed with `--cache`.

### Design

**1. Module layout (`src/planner/`).** `src/planner.rs` becomes `src/planner/mod.rs`, and its new error type goes in `src/planner/error.rs`, as CLAUDE.md requires for library modules ("thiserror enum in src/<module>/error.rs"). No other code changes in this move. Item 06 later moves the directory into the binary crate as a whole.

**2. Requests.**

```rust
/// What the planner is asked for.
pub enum PlanRequest<'a> {
    /// A new pipeline for a goal.
    Goal(&'a str),
    /// A change to an existing pipeline.
    Refine { input: &'a RefineInput, instruction: &'a str },
}

/// A pipeline file to refine, read once and validated.
pub struct RefineInput { text: String, dag: Dag }

impl RefineInput {
    /// Reads and validates `path` with the same checks as `Dag::from_toml`.
    pub fn load(path: &Path) -> Result<Self, ConfigError>;
    /// The file's text, as sent to the model and hashed for the cache name.
    pub fn text(&self) -> &str;
    /// The pipeline parsed from `text`.
    pub fn dag(&self) -> &Dag;
}
```

`RefineInput::load` reads the file once with `fs::read_to_string` and parses that same text with `Dag::parse` (it stays `pub(crate)`). So the text sent to the model, the text hashed for the cache name and the pipeline whose provider is used all come from one read. A missing file is `ConfigError::Io`, and an invalid one is the usual `ConfigError` (AC7, last sentence). Whether the input itself is held to `MAX_NODES` is open question P4. As planned it is not, and only the result is (AC8).

**3. The repair loop.**

```rust
/// Repairs after the first try when `--max-repairs` is not given.
pub const DEFAULT_MAX_REPAIRS: u8 = 3;
/// Largest `--max-repairs` the CLI accepts.
pub const MAX_REPAIRS: u8 = 10;

/// A validated pipeline and how it was reached.
pub struct Plan {
    /// The TOML as extracted from the reply, ending in one newline.
    pub toml: String,
    /// The pipeline parsed from `toml`.
    pub dag: Dag,
    /// Model calls made, cache hits included; 1 if no repair was needed.
    pub attempts: u32,
}

/// One attempt whose answer failed validation, passed to the caller's
/// observer before the next attempt starts.
pub struct InvalidAttempt<'a> {
    /// 1-based number of the attempt.
    pub attempt: u32,
    /// Why its answer was rejected.
    pub error: &'a ConfigError,
}

impl Planner {
    pub async fn plan(
        &self,
        request: &PlanRequest<'_>,
        max_repairs: u8,
        on_invalid: &mut (dyn FnMut(&InvalidAttempt<'_>) + Send),
    ) -> Result<Plan, PlanError>;
}
```

The loop, for attempt `n` = 1 to `max_repairs + 1`:
1. Build the attempt's `NodeSpec` and inputs (4), and call the executor. An `Err` ends the loop at once with `PlanError::Executor { attempt: n, source }` (AC3, Decision 04.7).
2. `extract_toml` the reply, then validate it (5). If it is valid, return `Plan`.
3. Otherwise call `on_invalid`, keep `(toml, feedback(&error))` for the next attempt's input, and go on. After the last attempt, return `PlanError::Invalid { attempts: n, source: <last ConfigError> }` (AC2).

`max_repairs` is not checked against `MAX_REPAIRS` in the library: any `u8` gives at most `u32::from(max_repairs) + 1` calls, counted in `u32` so 255 cannot overflow. The CLI applies the range (6). The library never prints. `on_invalid` lets `main` print one line per failed attempt while the loop runs, since each attempt can take up to 60 s.

`generate_dag` and `validate` keep their signatures and behaviour (AC12). `generate_dag` builds its spec with the same function as attempt 1 of a `Goal`, so the two cannot drift apart.

**4. Attempt inputs.** Each attempt is the `planner` node with the unchanged `SYSTEM_PROMPT` as its preamble, `openai:auto`, `NodeBudget::default()`, and these inputs in this order:

| Request | Attempt 1 | Attempt n > 1 adds, before `task` |
|---|---|---|
| `Goal` | `goal` | `answer_1`, `error_1`, …, `answer_{n−1}`, `error_{n−1}` |
| `Refine` | `pipeline` (the file's text), `instruction`, `task` | the same |

- `answer_k` is the TOML extracted from attempt *k*'s reply, the text that was validated, so line and column numbers in `error_k` point into it.
- `error_k` is `feedback(&error)` (5).
- `task` is fixed text. For a `Refine`: "Change the pipeline above as the instruction says. Keep the settings of existing nodes, including `model`, `providers` and `model_overrides`, unless the instruction changes them. Keep `[provider]`, every `[providers.<name>]` table and `default_provider` exactly as they are. Reply with the complete pipeline.toml only." On a repair a second fixed paragraph follows (also for a `Goal`, whose attempt 1 has no `task`): "Each answer above failed validation with the error that follows it. Reply with a corrected pipeline.toml that meets every rule, and nothing else."
- A `Goal`'s attempt 1 has only `goal`, so its key is today's (above). The goal and the instruction are trimmed, and a blank one is `PlanError::Empty { what: "goal" }` or `{ what: "instruction" }` before any call, as `generate_dag` does now.

Every attempt's input is built only from the request and attempts 1..n−1, whose answers come from the cache on a replay and whose errors are recomputed from those answers. The key of attempt n therefore depends only on the request and the recorded answers (Constraints). All previous answers are sent, not only the last, as the Constraints section says. The growth this causes is Risk (b), accepted in the spec.

**5. Validation and feedback.**
- `Goal`: `Planner::validate`, unchanged.
- `Refine`: a private `validate_refinement(toml, input: &Dag)`. It parses with `Dag::parse(text, "<generated>")`, then requires `provider`, `providers` and `default_provider` to equal the input's, compared as parsed values. If they differ, it returns the new `ConfigError::RefinedProvider`: "a refined pipeline must keep the input's [provider], [providers.<name>] and default_provider unchanged". Then come the `Empty` and `TooManyNodes` checks that `validate` makes (AC8, Decision 04.4). This is the refine counterpart of `GeneratedProvider`. The model cannot choose a new endpoint or key variable, and a file's provider settings survive the refinement. Open question P2 asks the person to confirm this.
- `fn feedback(error: &ConfigError) -> String`: the error's `Display`, then each `source()` in turn after `": "`, cut to its first 1,000 characters with `char_indices().nth(1000)`, so a cut never splits a character (AC10, Decision 04.8, Risks). For `ConfigError::Parse` that gives ``failed to parse config file `<generated>`: TOML parse error at line 3, column 9 …``. The `toml` crate's message holds no path, and the only path is the fixed `<generated>`, so the text is the same on every machine. `ConfigError::Parse`'s own `Display` does not change (AC12, `garbage_is_a_parse_error`).

**6. CLI (`src/main.rs`).** The `plan` subcommand becomes:

| Argument | Type | Notes |
|---|---|---|
| `goal` (positional) | `String` | Help: "What the pipeline should achieve; with `--refine`, how to change it" |
| `--refine <FILE>` | `Option<PathBuf>` | new |
| `--output <FILE>` | `Option<PathBuf>` | was `PathBuf` with `default_value`; the default `generated.toml` is now applied in code, so `main` can tell whether it was given (AC9) |
| `--dry-run` | `bool` | unchanged flag; now cached |
| `--max-repairs <N>` | `u8` | `value_parser!(u8).range(0..=MAX_REPAIRS as i64)`, `default_value_t = DEFAULT_MAX_REPAIRS`. 11 and `-1` are clap errors, so exit 2 before anything runs (AC2) |
| `--cache <FILE>` | `Option<PathBuf>` | new on `plan` (AC5) |

`plan()` now runs in this order, and nothing reaches the network before step 5:
1. With `--refine`: `RefineInput::load` (exit 1 on error, AC7). Then, if no `--output` was given and the input is the same file as `generated.toml` (both `fs::canonicalize` to the same path; if either cannot be canonicalized, for example because `generated.toml` does not exist, they are not the same file), it bails with ``error: `generated.toml` is the default output; pass --output to choose where the refined pipeline goes (--output generated.toml overwrites it)`` (AC9, Decision 04.12). This holds with and without `--dry-run`, as AC9 says (open question P3).
2. Cache path: `--cache`, else `runs/plan_<h>.jsonl` with `<h>` the first 12 hex characters of SHA-256 over the goal's UTF-8 bytes, or over the input text's bytes followed by the instruction's (AC5, Decisions 04.5, 04.10). The goal and the instruction are hashed as given, untrimmed, as AC5 says, although the prompt uses them trimmed. The input text is the file's bytes, since `read_to_string` keeps them as they are. The hashing is a small `fn plan_cache_path` in `main.rs`, using `sha2`, already a dependency. `default_cache_path("plan")` goes; `"run"` still uses it.
3. Providers: for a goal, `Provider::from_env(None)` as now. For `--refine`, `ProviderSet::from_env(input.dag())?.default_provider().clone()` in a one-provider set (AC7, Decisions 02.9, 03.12). The planner never fails over to a file's other providers, since AC7 sends its request "where a run of that file would go" for its default provider only.
4. Key and endpoint: whether the cache file exists is read here, before `ResponseCache::new` creates `runs/` in step 5. If it exists, nothing is checked, as for a `--replay` whose file exists (`src/main.rs:318-320`). A complete session then needs no key (AC6). A partly recorded one fails at its first miss with item 02's `ProviderError` naming the missing variable, which stops the loop (AC3). If the file does not exist, `check_run_mode(false, …)` runs unchanged. Its "already exists" refusal cannot trigger there, and its key error is what `plan_needs_an_api_key_but_no_config` asserts (AC12).
5. Executor: `CachedExecutor` around the provider's `RigNodeExecutor`, with or without `--dry-run` (AC4, Decision 04.1). If the cache file existed at step 4, the `RigNodeExecutor` is wrapped in a small private `WarnOnLive` executor in `main.rs`. `CachedExecutor` calls its inner executor only on a miss, so `WarnOnLive` prints the warning from the AC6 correction just before that miss's live call (AC6, Decision 04.11). No library change is needed.
6. `planner.plan(&request, max_repairs, &mut |a| eprintln!("attempt {} failed validation: {}", a.attempt, first_line(a.error)))`. `PlanError`'s own `Display` carries the attempt count, and `main` adds only the cache file, so no text appears twice. `Executor` gives ``could not generate a pipeline`` → ``attempt N failed`` → the `NodeError`, so exit 1 and no file (AC3). `Invalid` gives ``see the responses in `<cache>` `` → ``the generated pipeline is still invalid after N attempts`` → the last `ConfigError`, so exit 1 and no file (AC2). `Empty` reports as it does today.
7. Output as now: TOML on stdout, then, without `--dry-run`, the write to `--output` (default `generated.toml`), with the existing "overwriting existing file" note. An explicit `--output` naming the `--refine` input overwrites it (Decision 04.6). Otherwise the input is never written (AC9).

**7. README.** Line 233 loses "only `plan --dry-run` skips it". The "Generate a Plan" section gains `--refine`, `--max-repairs`, `--cache`, the session file name and replay, and the fact that a session with the same goal replays, so a fresh attempt needs another `--cache` (Risks). Line 85 adds that `--refine` keeps the input's provider sections and refuses a result that changes them.

**8. Public API changes.**
- New in `dag_agent::planner`: `PlanRequest`, `RefineInput`, `Plan`, `InvalidAttempt`, `PlanError`, `DEFAULT_MAX_REPAIRS`, `MAX_REPAIRS`, `Planner::plan`.
- New variant `ConfigError::RefinedProvider`. `ConfigError` is not `#[non_exhaustive]`, so an exhaustive `match` outside the crate breaks. Nothing is published, and no `match` in this repository is exhaustive over it.
- `PlanError` (`src/planner/error.rs`, thiserror):
  - `Empty { what: &'static str }`: "the {what} is empty"
  - `Executor { attempt: u32, #[source] source: NodeError }`: "attempt {attempt} failed"
  - `Invalid { attempts: u32, #[source] source: ConfigError }`: "the generated pipeline is still invalid after {attempts} attempts"
- CLI: `plan --refine`, `--max-repairs`, `--cache`. `plan --dry-run` writes a cache file. A `plan` with no `--cache` writes `runs/plan_<h>.jsonl` and no longer a timestamped file.

### Files touched

| File | Change |
|---|---|
| `src/planner.rs` → `src/planner/mod.rs` | `PlanRequest`, `RefineInput`, `Plan`, `InvalidAttempt`, constants, `Planner::plan`, attempt builder, `validate_refinement`, `feedback`; `generate_dag` uses the attempt builder; unit tests and proptest |
| `src/planner/error.rs` | new: `PlanError` |
| `src/config/error.rs` | `ConfigError::RefinedProvider` |
| `src/main.rs` | `plan` arguments, `plan()` as in 6, `plan_cache_path`, `WarnOnLive` |
| `tests/plan_refinement.rs` | new: every AC1–AC11 test |
| `tests/fixtures/plan_parse_error.jsonl` | new: AC11 fixture |
| `tests/common/mod.rs` | `MockServer::set_script(&self, Vec<Reply>)`, which replaces the script after start, so a reply can contain the server's own URL. Test-only. |
| `README.md` | 7 |
| `tests/planner.rs` | unchanged (AC12) |

`Cargo.toml` is unchanged. `sha2` and `tempfile` are already there.

### Test plan

Doubles: binary tests run `dag-agent plan` with `tokio::process::Command` in a temporary directory, against `tests/common`'s `MockServer` through `DAG_AGENT_BASE_URL`, with `DAG_AGENT_API_KEY=test`. They clear `FREELLMAPI_API_KEY` and, where a test says "no key", `DAG_AGENT_API_KEY`, as item 02's helpers do. The number of model calls is `MockServer::count()`. The input of a call is the user message in the recorded request body. Library tests use a `ScriptedExecutor` defined in the test file. It returns the next `Result` from a list and records each call's `NodeSpec` and inputs. It uses only the planner's public API, so the tests can move with item 06. All async tests are `#[tokio::test]`.

| AC | Tests (in `tests/plan_refinement.rs` unless a path is given) |
|---|---|
| AC1 | `invalid_plan_is_repaired`: binary. The mock answers with a cycle `a → b → a`, then a valid 2-node plan. Exit 0, `generated.toml` equals the second answer, `count() == 2`, and the second request's user message contains `cycle detected: a -> b -> a` and the first answer. |
| AC2 | `repair_gives_up_after_max_attempts`: binary, always a cycle. `count() == 4`, exit 1, no `generated.toml`, stderr contains `after 4 attempts` and `cycle detected`. `max_repairs_flag_sets_the_limit`: `--max-repairs 0` gives 1 call, `10` gives 11. `max_repairs_out_of_range_is_rejected`: `11` and `-1` give exit 2 and `count() == 0`. |
| AC3 | `executor_error_stops_the_loop`: binary. The mock answers with a cycle, then `401`. `count() == 2`, exit 1, no output file, stderr names the 401. Library half, same test file: `each_executor_error_stops_the_loop` runs `ScriptedExecutor` with `[invalid, Err(e)]` for each of `ProviderError`, `Timeout` and `BudgetExhausted`. It checks `PlanError::Executor { attempt: 2, source: e }` and exactly 2 calls. |
| AC4 | `every_attempt_is_cached`: binary. Three invalid answers and a valid one give 4 lines with `node_id == "planner"` and 4 distinct keys. A second case, invalid then `401`, gives 1 line. `dry_run_is_cached`: `--dry-run` gives 1 line in `runs/plan_<h>.jsonl` and no `generated.toml`. |
| AC5 | `cache_path_is_derived_from_goal` (expected name computed in the test with `sha2`, from a goal with a leading and a trailing space, hashed as given), `refine_cache_path_is_derived_from_file_and_instruction` (changing one byte of the file, or the instruction, gives another name), `cache_flag_overrides_path` (both forms, file at the given path and no `runs/plan_*`). |
| AC6 | `plan_session_replays_offline`: the AC1 session, then the same command with no key and no `DAG_AGENT_BASE_URL`. Exit 0 with no key set (so no live call could have succeeded), `generated.toml` byte-identical, and the cache file has no new line. `refine_session_replays_offline`: the same for `--refine`. `partial_session_resumes_live_with_warning`: run 1 is invalid then `401` (1 line). Run 2 on a fresh mock that answers valid gives `count() == 1` (attempt 2 only), the stderr warning naming the cache file, 2 lines in the file, and exit 0. |
| AC7 | `existing_plan_is_refined`: the user message contains the input file's text and the instruction, and the result is written. `refine_uses_file_provider`: the file's `[provider] base_url` is the mock, there is no `DAG_AGENT_BASE_URL`, and the mock gets 1 call. The valid answer must repeat that `[provider]` section (P2), so it contains the mock's own URL. The test therefore starts the mock with an empty script and sets the reply after it knows the URL, with `MockServer::set_script` (new in `tests/common`). `refine_env_overrides_file_provider`: mock A starts first, and the file points at A. Mock B is scripted with A's URL in its answer and set in `DAG_AGENT_BASE_URL`. A gets 0 calls and B 1. `invalid_refine_input_is_rejected`: a missing file and a cyclic file each give exit 1 and 0 calls. |
| AC8 | `refined_plan_keeps_node_limit`: binary `--refine`. The mock answers with 8 nodes, then 7. 2 calls, and the second message contains `planner returned 8 nodes; maximum is 7`. |
| AC9 | `refine_writes_new_file_by_default`: `--refine p.toml` writes `generated.toml`, and `p.toml` is unchanged byte for byte. `refine_overwrites_only_when_asked`: `--output p.toml` overwrites it. `refine_of_default_output_needs_explicit_output`: `--refine generated.toml` with no `--output` gives exit 1, 0 calls, the file unchanged and the error text from 6.1. |
| AC10 | `parse_error_detail_is_fed_back`: library with `ScriptedExecutor`, two separate runs. Run 1: answer 1 has a syntax error on line 3, so the recorded `error_1` input contains `line 3`. Run 2: answer 1 has a 2,000-character line containing multi-byte characters, and the 2,000 characters fall inside the error's snippet, so `error_1` is exactly 1,000 characters (`chars().count()`). It is also a prefix of the full text, which the test builds from `Planner::validate(answer)`'s `Display` and source chain, since `feedback` is private. The unit test `feedback_cuts_on_a_char_boundary` in `src/planner/mod.rs` checks the same prefix property directly. |
| AC11 | `parse_error_session_fixture_replays`: copies `tests/fixtures/plan_parse_error.jsonl` into a temporary directory, then runs `plan "<fixture goal>" --cache <copy>` with no key and no base URL. Exit 0, stdout equals the fixture's valid answer, and the copy is unchanged (no line appended, so no live call). |
| AC12 | `cargo test --test planner`, file unchanged. |

Further tests:
- `src/planner/mod.rs::tests::first_attempt_key_is_unchanged`: the attempt-1 spec and inputs for a goal give `ResponseCache::key("planner", "## goal\n\n<goal>", "openai:auto", SYSTEM_PROMPT, 4096, None)`, so old caches still answer attempt 1.
- `repair_inputs_are_in_order`: library. The attempt-3 inputs are `goal, answer_1, error_1, answer_2, error_2, task` in that order.
- `refined_provider_must_not_change`: unit. A changed `base_url`, a dropped `[provider]`, or a new `default_provider` gives `RefinedProvider`. The same values written in another table order are accepted.
- `blank_instruction_is_rejected`: library.
- `feedback_cuts_on_a_char_boundary`: unit, in `src/planner/mod.rs`. The `feedback` of a parse error whose snippet holds 2,000 multi-byte characters is 1,000 characters and a prefix of the uncut text.
- proptest `feedback_is_a_char_prefix`: for any string, the cut is at most 1,000 characters, a prefix of the input, and equal to the input when the input is at most 1,000.

**Recording the AC11 fixture.** An `#[ignore]` test, `record_parse_error_fixture`, runs the binary against a `MockServer` that answers a fixed goal with a TOML syntax error and then a valid plan, and copies the resulting cache to `tests/fixtures/plan_parse_error.jsonl`. It is run once during the build (`cargo test --test plan_refinement record_parse_error_fixture -- --ignored`) and the file is committed. It is re-run, by a person or with their go-ahead, only when a deliberate change to `SYSTEM_PROMPT`, the `task` text or the inputs changes the keys. The fixture is not under `ci/`, so the baseline rule does not cover it. The rule's intent, that recorded data is not re-recorded to make a failing test pass, applies all the same.

### Cache format and determinism

- No cache code changes. Lines stay at `FORMAT_VERSION = 1`, with the same fields. Plan lines carry `served_by` (item 03), as pipeline lines do.
- `ci/baseline.jsonl` is a pipeline run and does not involve the planner. It replays to `ci/expected.txt` unchanged.
- Old plan caches (`runs/plan_<timestamp>.jsonl`) were never replayable. Their one line still answers attempt 1 of the same goal when passed with `--cache`, since that key is unchanged (`first_attempt_key_is_unchanged`).
- Same inputs + same cache → same outputs: attempt n's key is a function of the request and the cached answers 1..n−1 (4, 5). Validation and `feedback` are pure. A replayed session makes the same attempts in the same order and returns the same TOML (AC6). The one outside dependency is the `toml` crate's error wording, covered by AC11 as Risks says.

### Size and build time

No dependency is added. `cargo tree -e normal --prefix none | sort -u | wc -l` prints 294 at `a024059` and must print the same on the branch. No size is estimated. During the build, the stripped release binary is measured on `master` (built in a temporary worktree with its own `CARGO_TARGET_DIR`) and on the branch. Both byte counts go in the build notes and the Ready-to-merge commit message. Build time: one new small module file, with no change expected or claimed.

### Steps (one commit each, test first)

1. **Move the planner.** `src/planner.rs` → `src/planner/mod.rs`, plus an empty `error.rs` skeleton. No behaviour change. `cargo test --test planner` passes. (Kept separate so the move shows as a rename in review.)
2. **Repair loop for goals.** `PlanError`, `PlanRequest::Goal`, `Plan`, `InvalidAttempt`, the constants, `Planner::plan`, the attempt builder (with `generate_dag` using it) and `feedback`. Tests: `first_attempt_key_is_unchanged`, `repair_inputs_are_in_order`, `each_executor_error_stops_the_loop`, `parse_error_detail_is_fed_back`, `feedback_cuts_on_a_char_boundary`, `feedback_is_a_char_prefix`. (AC3's library half, AC10, AC12)
3. **Refinement in the library.** `RefineInput`, `PlanRequest::Refine`, `validate_refinement`, `ConfigError::RefinedProvider`. Tests: `refined_provider_must_not_change`, `blank_instruction_is_rejected`.
4. **CLI for goals.** `--max-repairs`, `--cache`, the cache path, the existing-cache rule, `WarnOnLive`, the cached `--dry-run` and the error reporting. Tests: the binary tests for AC1–AC6. (AC1, AC2, AC3, AC4, AC5, AC6)
5. **CLI for `--refine`.** `--refine`, `--output` as an `Option`, the refine provider and the output rules, plus `MockServer::set_script`. Tests: the binary tests for AC7–AC9 and `refine_session_replays_offline`. (AC7, AC8, AC9)
6. **Fixture and README.** `record_parse_error_fixture`, run once and committed, `parse_error_session_fixture_replays`, and the README changes. (AC11)
7. `/verify`, the CI replay, the dependency count, the binary size on `master` and on the branch, rust-reviewer on `git diff master...HEAD`, then tick the ACs and set `Ready to merge`.

### Open questions (plan stage)

- **P1 Miss warning wording.** AC6 asks for the CLI's `--replay` miss warning, but the CLI has none for a single miss (see the correction above). Planned: one line per missed attempt, ``warning: cache file `<path>` has no response for this attempt, so it makes a live LLM call``. Alternative: one line per session, printed at the first miss.
- **P2 Provider sections in a refined file.** The spec does not say what happens to the input's `[provider]`, `[providers.<name>]` and `default_provider`. `Planner::validate` refuses all of them in generated text, which would make every refinement of a file with a provider section fail. Planned: the model sees them and must return them unchanged, compared as parsed values. A change is a validation error and goes through the repair loop, so the model can never choose an endpoint or key variable. Alternative: strip them before sending and splice them back into the result. That needs TOML-level merging (re-serialising the result, or `toml_edit` as a direct dependency) and can move `default_provider` under a table.
- **P3 `--dry-run --refine generated.toml` without `--output`.** Planned: refuse with and without `--dry-run`, as AC9 and Decision 04.12 say. Alternative (needs AC9 amended): allow it under `--dry-run`, since nothing is written.
- **P4 Input over 7 nodes.** A hand-written file may have more than 7 nodes. Planned: accept it as input and hold only the result to 7 (AC8). If the instruction does not remove nodes, every attempt fails, and the run spends up to `max_repairs + 1` paid calls before exiting 1. Alternative: refuse such an input with exit 1 and no model call, naming the limit.
