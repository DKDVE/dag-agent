# 01 — Per-node input hashing

**Status:** In review
**Backlog item:** 01 · **Depends on:** none

## What

`dag-agent --diff run1.jsonl run2.jsonl` reports each node once and says what changed and why: which of its inputs, model, preamble, `max_tokens` or source document differ between the two runs, and a unified diff of its response. Today a node whose prompt changed shows up as one `removed` line and one `added` line, with no reason and no response diff.

## Why

- **Problem:** the cache key is one SHA-256 over node ID, input, model, preamble and `max_tokens`, plus the document hash (`src/replay/mod.rs:59-82`). A cache line stores only that combined key, the node ID, the response and a timestamp (`src/replay/mod.rs:24-29`), so the parts that went into the key cannot be recovered. `--diff` pairs entries only by key (`src/main.rs:264-272`): any change to a node's prompt gives a new key, and the node is printed as `removed` (`src/main.rs:273`) plus `added` (`src/main.rs:291`). The README documents this limitation (`README.md:87`).
- **Who hits it:** CLI users comparing two cache files after editing a prompt; reviewers comparing a pull request's re-recorded `ci/baseline.jsonl` with the previous one. CI does not run `--diff` today: it replays the baseline and compares text output with plain `diff` (`.github/workflows/dag-agent.yml:15-16`), so a CI job *could* use `--diff`, but none does.
- **Cost of not doing it:** the exact case `--diff` exists for (comparing two runs after a prompt or model change) gives the least useful output. A reviewer cannot tell whether an upstream input changed (an effect) or the node's own preamble changed (a cause).

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | A few extra SHA-256 hashes per cache write; negligible next to an LLM call. No change to lookup. |
| Reliable | + | Diff output names the cause of a change; no change to which responses a replay returns. |
| Lightweight | 0 | Cache lines grow by a fixed number of hex hashes (about 64 bytes each). No new dependency: `sha2` and `similar` are already used (`Cargo.toml:17`, `Cargo.toml:23`). |

## Why Rust helps here

Nothing specific. SHA-256 and line diffs are equally easy in Python; the feature is about what is recorded, not about speed.

## Non-goals

- Changing the cache key or what counts as a cache hit.
- Incremental re-runs (re-running only the nodes whose inputs changed).
- Semantic diffs of responses (similarity scores, LLM-judged changes).
- Storing the full prompt text in the cache file (only hashes).

## Acceptance criteria

- [ ] AC1 — For every node, `ResponseCache::key` returns the same value as before this change for the same arguments, and a `--replay` of the committed `ci/baseline.jsonl` still prints `ci/expected.txt` byte for byte. (checked by: the existing unit test `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged and passing; `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl | diff ci/expected.txt -` exit code 0)
- [ ] AC2 — A cache file written before this change (lines with only `key`, `node_id`, `response`, `ts`) is still accepted by `--replay`, and by `--diff` unless Open question 1 chooses to refuse old-format lines (then see Open question 1 for the required error and exit code). (checked by: `tests/per_node_hashing.rs::old_format_lines_still_replay_and_diff`)
- [ ] AC3 — Two runs where only the `writer` node's preamble differs: `--diff` prints `writer` once, names `preamble` as the changed component, names `input` as changed for each downstream node whose input changed, and prints a unified diff of each changed response. It prints no `removed`/`added` lines for those nodes. Exit code 1. (checked by: `tests/per_node_hashing.rs::preamble_change_is_reported_per_node`)
- [ ] AC4 — The same holds separately for a change to `model`, to `max_tokens` and to the `--input` document: each is named as the changed component. (checked by: `tests/per_node_hashing.rs::each_component_is_named`, one case per component)
- [ ] AC5 — A node present in only one run is still reported as `removed` or `added`. Two identical runs give empty output and exit code 0. (checked by: existing `tests/cli.rs::diff_prints_removed_and_added_nodes` and `tests/cli.rs::diff_of_same_responses_is_empty` still passing)
- [ ] AC6 — When either side of a node is an old-format line, no component is ever named as changed by guesswork: the output follows the pairing rule chosen in Open question 1, and either reports the components as "unknown (old cache format)" or keeps today's `removed`/`added` lines. The test covers both cases: one side old format, and both sides old format with the same node ID and different keys. (checked by: `tests/per_node_hashing.rs::old_format_components_are_unknown`, expected output fixed once Open question 1 is answered)
- [ ] AC7 — Live runs from the CLI and from the TUI write identical component fields for the same node and inputs. (checked by: `tests/per_node_hashing.rs::cli_and_tui_write_same_components`)

## Constraints from CLAUDE.md

- Same inputs + same cache → same outputs: lookups keep using the unchanged combined key (`src/replay/mod.rs:88-95`), so a replay returns exactly the responses it returns today.
- Every LLM call goes through `ResponseCache`: unchanged; this item only adds fields to what `put` writes (`src/replay/mod.rs:107-113`).
- Cache format: new fields must be optional when reading. `CacheEntry` is read with `serde_json::from_slice` and unparseable lines are skipped (`src/replay/mod.rs:92`), so a reader that *required* the new fields would silently turn every line of `ci/baseline.jsonl` into a miss. Old lines must parse, and the baseline must not need re-recording (a person re-records it; Claude may not edit `ci/`).
- No `.unwrap()`/`.expect()` outside tests; errors in library code via `thiserror`.

## Risks and catches

- The key is computed in two places: `CachedExecutor::execute` (`src/replay/mod.rs:170-177`) and the TUI's `RecordingExecutor` (`src/ui/runner.rs:139-146`). Both must write the same component fields, or CLI and TUI runs will diff as changed. AC7 covers this.
- A cache file may hold several entries for one node ID with different keys: the file is append-only and "last line wins" per key (`src/replay/mod.rs:31-34`), the TUI appends every run to the same file (`src/ui/runner.rs:121-125`), and the planner always uses node ID `planner` (`src/planner.rs:52`). Pairing by node ID alone is ambiguous in such files; see Open questions.
- `--diff` reads its own copy of the line format (`src/main.rs:225-231`), separate from `CacheEntry`; the two must stay in step.
- Hashing the input for a root node: the key's `input` for a node without inputs is a fixed prompt (`src/nodes/llm.rs:180-182`), and the document is hashed separately (`src/replay/mod.rs:77-80`). The component list should keep that split so a document change is named as such.
- There is no format version field today (`src/replay/mod.rs:24-29`). Adding one is the moment to define how future versions are detected.

## Open questions

1. How should `--diff` pair entries (a) when a file has several entries with the same node ID (TUI files, planner files, a cache reused across `--input` documents), and (b) when one or both sides are old-format lines without component hashes? Options: last entry per node ID; refuse with an error; fall back to key matching (today's behaviour). If "refuse" is chosen for old-format lines, AC2 and AC6 change to: `--diff` exits 2 with an error naming the old-format file. Note the cost: refusing would block the reviewer case in Why (comparing a re-recorded baseline with the old one).
2. Should a format version field be added to every new line now, and what value do lines without it have (implicitly version 1)?
3. Which components should be reported: exactly the five in the key (input, model, preamble, `max_tokens`, document), or also fields that are not in the key today such as `timeout_ms` and `tools` (`src/config/mod.rs:43-45`, `src/config/mod.rs:61-68`)?
4. Should `--diff` output stay human text, or gain a machine-readable mode (e.g. JSON) for CI?
5. Is "input changed because an upstream node changed" worth reporting as a distinct reason from "input changed" (it requires knowing the DAG, which `--diff` does not load today)?

## How

_Left empty until Status is `Approved`._
