# 01 — Per-node input hashing

**Status:** In review
**Backlog item:** 01 · **Depends on:** none

## What

`dag-agent --diff run1.jsonl run2.jsonl` reports each node once and says what changed and why: which of its input, model, preamble, `max_tokens` or source document differ between the two runs, whether an input changed only because an upstream node's response changed, and a unified diff of its response. Today a node whose prompt changed shows up as one `removed` line and one `added` line, with no reason and no response diff. Cache files written before this change still diff as they do today, with a note saying which file is in the old format.

## Why

- **Problem:** the cache key is one SHA-256 over node ID, input, model, preamble and `max_tokens`, plus the document hash (`src/replay/mod.rs:59-82`). A cache line stores only that combined key, the node ID, the response and a timestamp (`src/replay/mod.rs:24-29`), so the parts that went into the key cannot be recovered. `--diff` pairs entries only by key (`src/main.rs:264-272`): any change to a node's prompt gives a new key, and the node is printed as `removed` (`src/main.rs:273`) plus `added` (`src/main.rs:291`). The README documents this limitation (`README.md:87`).
- **Who hits it:** CLI users comparing two cache files after editing a prompt; reviewers comparing a pull request's re-recorded `ci/baseline.jsonl` with the previous one. CI does not run `--diff` today: it replays the baseline and compares text output with plain `diff` (`.github/workflows/dag-agent.yml:15-16`), so a CI job *could* use `--diff`, but none does.
- **Cost of not doing it:** the exact case `--diff` exists for (comparing two runs after a prompt or model change) gives the least useful output. A reviewer cannot tell whether an upstream input changed (an effect) or the node's own preamble changed (a cause).

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | Five extra SHA-256 hashes per cache write; negligible next to an LLM call. No change to lookup. |
| Reliable | + | Diff output names the cause of a change, and tells a node's own change apart from an upstream one; no change to which responses a replay returns. |
| Lightweight | 0 | Each new cache line grows by a format-version field and five 64-character hex hashes (about 400 bytes) plus the upstream information needed for AC4. No new dependency: `sha2` and `similar` are already used (`Cargo.toml:17`, `Cargo.toml:23`). |

## Why Rust helps here

Nothing specific. SHA-256 and line diffs are equally easy in Python; the feature is about what is recorded, not about speed.

## Non-goals

- Changing the cache key or what counts as a cache hit.
- Incremental re-runs (re-running only the nodes whose inputs changed).
- Semantic diffs of responses (similarity scores, LLM-judged changes).
- Storing the full prompt text in the cache file (only hashes).
- A machine-readable (e.g. JSON) output mode for `--diff` (Decision 01.4).
- Reporting fields outside the cache key, such as `timeout_ms` or `tools` (Decision 01.3).

## Acceptance criteria

- [ ] AC1 — For every node, `ResponseCache::key` returns the same value as before this change for the same arguments, and a `--replay` of the committed `ci/baseline.jsonl` still prints `ci/expected.txt` byte for byte. (checked by: the existing unit test `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged and passing; `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl | diff ci/expected.txt -` exit code 0)
- [ ] AC2 — Every line written after this change carries format version `1` and one hash for each of input, model, preamble, `max_tokens` and document; the node ID is stored as today, in plain text (`src/replay/mod.rs:24-29`), and whether it also gets a hash is Open question 2. A line without a version field is read as version 0 and is still accepted by `--replay`. (checked by: `tests/per_node_hashing.rs::new_lines_carry_version_and_components`; `tests/per_node_hashing.rs::old_format_lines_still_replay`)
- [ ] AC3 — Pairing: for version ≥ 1 lines, `--diff` pairs entries by node ID; when a file holds several version ≥ 1 entries for one node ID, the last one in the file is used. (checked by: `tests/per_node_hashing.rs::last_entry_per_node_id_wins`, with a file holding two entries for `writer`)
- [ ] AC4 — In `pipeline.toml` (`researcher` → `writer` → `critic`), two runs where only `writer`'s preamble differs: `--diff` prints `writer` once, names `preamble` as the changed component, and prints `critic` once with the reason "input changed because upstream `writer` changed", not as its own change. Each changed response gets a unified diff. No `removed`/`added` lines are printed for these nodes. Exit code 1. (checked by: `tests/per_node_hashing.rs::preamble_change_is_reported_per_node`)
- [ ] AC5 — A change to `model`, to `max_tokens` and to the `--input` document is each named as the changed component. A changed `input` whose upstream responses are identical on both sides is named as `input`, without the upstream reason. (checked by: `tests/per_node_hashing.rs::each_component_is_named`, one case per component)
- [ ] AC6 — Old format, for files that are wholly version 0 or wholly version ≥ 1 (mixed files are Open question 1): when either file is wholly version 0, nodes are compared by key as today (same key and same response: nothing printed; same key and different response: a unified diff of the response; different key: `removed` plus `added`), no component is named, and `--diff` prints to stderr exactly one note per version 0 file naming that file. Old-format input is not an error: stderr holds only those notes and no error message, stdout is byte-identical to today's output (so the existing stdout checks in `tests/cli.rs` stay valid), and the exit code is 0 for no differences and 1 for differences, as today (`src/main.rs:108`). Cases tested: one file old format; both files old format with the same node ID and different keys. (checked by: `tests/per_node_hashing.rs::old_format_falls_back_to_key_matching`)
- [ ] AC7 — A node present in only one run is still reported as `removed` or `added`. Two identical runs give empty stdout and exit code 0. Same key with a different response still prints a unified diff. (checked by: existing `tests/cli.rs::diff_prints_removed_and_added_nodes`, `tests/cli.rs::diff_of_same_responses_is_empty` and `tests/cli.rs::diff_prints_changed_response` still passing)
- [ ] AC8 — Live runs from the CLI and from the TUI write identical version, component and upstream fields for the same node and inputs. (checked by: `tests/per_node_hashing.rs::cli_and_tui_write_same_components`)

## Constraints from CLAUDE.md

- Same inputs + same cache → same outputs: lookups keep using the unchanged combined key (`src/replay/mod.rs:88-95`), so a replay returns exactly the responses it returns today.
- Every LLM call goes through `ResponseCache`: unchanged; this item only adds fields to what `put` writes (`src/replay/mod.rs:107-113`).
- Cache format: new fields must be optional when reading. `CacheEntry` is read with `serde_json::from_slice` and unparseable lines are skipped (`src/replay/mod.rs:92`), so a reader that *required* the new fields would silently turn every line of `ci/baseline.jsonl` into a miss. Old lines are read as version 0 (Decision 01.2), and the baseline needs no re-recording (a person re-records it; Claude may not edit `ci/`).
- No `.unwrap()`/`.expect()` outside tests; errors in library code via `thiserror`.

## Risks and catches

- The key is computed in two places: `CachedExecutor::execute` (`src/replay/mod.rs:170-177`) and the TUI's `RecordingExecutor` (`src/ui/runner.rs:139-146`). Both must write the same fields, or CLI and TUI runs will diff as changed. AC8 covers this.
- "Last entry wins" by node ID is not the same rule `ResponseCache` applies: the cache's "last line wins" is per *key* (`src/replay/mod.rs:31-34`). In files with several entries per node ID (the TUI appends every run to one file, `src/ui/runner.rs:121-125`; and, once item 04 lands, a plan cache holds one entry per attempt, all with node ID `planner`, `src/planner.rs:52`), `--diff` compares only the last run of each node, while a replay may still serve an earlier entry whose key matches. The diff output for such files describes the last run, not every entry.
- `--diff` today loads no pipeline, only two cache files (`src/main.rs:225-231`). The upstream reason in AC4 therefore needs either upstream information recorded in each line or a pipeline given to `--diff`; which one is for the How. Without one of them, AC4 cannot be met.
- `--diff` reads its own copy of the line format (`src/main.rs:225-231`), separate from `CacheEntry`; the two must stay in step.
- Hashing the input for a root node: the key's `input` for a node without inputs is a fixed prompt (`src/nodes/llm.rs:180-182`), and the document is hashed separately (`src/replay/mod.rs:77-80`). The component list keeps that split so a document change is named as such.
- Items 03 and 07 also add optional fields to cache lines. They should use the version field defined here rather than each inventing a format marker.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **01.1 Pairing:** pair entries by node ID; if a node ID appears more than once, the last entry wins, the same rule `ResponseCache` uses. (Note: `ResponseCache`'s last-wins rule is per key, not per node ID; see Risks.) Old-format lines (no version field) do not cause an error: they fall back to matching by key, as today, and the diff prints one note saying which file is old-format.
- **01.2 Format version:** add a format-version field now, starting at 1; lines without it are version 0.
- **01.3 Components:** only the five cache-key components (node ID, input, model, preamble, `max_tokens`) plus the document hash. Not `timeout_ms` or `tools`.
- **01.4 Output:** no JSON output mode now; listed as a non-goal.
- **01.5 Upstream reason:** "changed because an upstream node changed" is its own reason, separate from a change to the node itself.

## Open questions

1. A file can mix version 0 and version 1 lines (an old cache that a newer binary appended to, e.g. a TUI file). AC6 applies the old-format fallback per node: only nodes whose paired entry is version 0 fall back to key matching. Is per node right, or should one version 0 line put the whole file into the fallback? AC6 covers only whole-file cases until this is answered.
2. Decision 01.3 lists node ID among the components. Each line already stores the node ID in plain text, and paired entries always share it, so a node-ID hash could never report a change. Should each line still carry one (six hashes), or is the plain-text node ID enough (five)?

## How

_Left empty until Status is `Approved`._
