# 01 — Per-node input hashing

**Status:** Ready to merge
**Backlog item:** 01 · **Depends on:** none

## What

`dag-agent --diff run1.jsonl run2.jsonl` reports each node once and says what changed and why: which of its input, model, preamble, `max_tokens` or source document differ between the two runs (with old → new values for model and `max_tokens`), whether an input changed only because an upstream node's response changed, and a unified diff of its response. Today a node whose prompt changed shows up as one `removed` line and one `added` line, with no reason and no response diff. A node whose latest line in either file predates this change is matched by key, as today; if its key differs it is reported as changed, without a reason. A node whose key changed while every recorded component (hashes and plain values) matches is reported as `changed (reason unknown)`. A note on stderr names each file that contains such lines. A cache file written by a newer dag-agent is refused with an error that says to upgrade.

## Why

- **Problem:** the cache key is one SHA-256 over node ID, input, model, preamble and `max_tokens`, plus the document hash (`src/replay/mod.rs:59-82`). A cache line stores only that combined key, the node ID, the response and a timestamp (`src/replay/mod.rs:24-29`), so the parts that went into the key cannot be recovered. `--diff` pairs entries only by key (`src/main.rs:264-272`): any change to a node's prompt gives a new key, and the node is printed as `removed` (`src/main.rs:273`) plus `added` (`src/main.rs:291`). The README documents this limitation (`README.md:87`).
- **Who hits it:** CLI users comparing two cache files after editing a prompt; reviewers comparing a pull request's re-recorded `ci/baseline.jsonl` with the previous one. CI does not run `--diff` today: it replays the baseline and compares text output with plain `diff` (`.github/workflows/dag-agent.yml:15-16`), so a CI job *could* use `--diff`, but none does.
- **Cost of not doing it:** the exact case `--diff` exists for (comparing two runs after a prompt or model change) gives the least useful output. A reviewer cannot tell whether an upstream input changed (an effect) or the node's own preamble changed (a cause).

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | Three extra SHA-256 hashes per cache write; negligible next to an LLM call. A lookup also reads each line's version; `get` already reads the whole file (`src/replay/mod.rs:89`), so there is no extra I/O. |
| Reliable | + | Diff output names the cause of a change, and tells a node's own change apart from an upstream one; no change to which responses a replay returns. |
| Lightweight | 0 | Each new cache line grows by a format-version field, three 64-character hex hashes (input, preamble, document) and two plain values (the model name and `max_tokens`): about 300 bytes with a typical model name (no hash for the node ID, Decision 01.7), plus one `"<id>":"<64 hex>"` pair per upstream input (P1). No new dependency: `sha2` and `similar` are already used (`Cargo.toml:17`, `Cargo.toml:23`). Measured at step 7: the stripped release binary grows by 40,552 bytes (13,700,080 → 13,740,632), twice the plan's "under 20 KiB" estimate; accepted (Decision 01.14). |

## Why Rust helps here

Nothing specific. SHA-256 and line diffs are equally easy in Python; the feature is about what is recorded, not about speed.

## Non-goals

- Changing the cache key or what counts as a cache hit.
- Incremental re-runs (re-running only the nodes whose inputs changed).
- Semantic diffs of responses (similarity scores, LLM-judged changes).
- Storing the full prompt text in the cache file: input, preamble and document are stored only as hashes.
- A machine-readable (e.g. JSON) output mode for `--diff` (Decision 01.4).
- Reporting fields outside the cache key, such as `timeout_ms`, or naming `tools` as a reason in this item (Decision 01.3; item 07 adds the `tools changed` reason).

## Acceptance criteria

- [x] AC1 — For every node, `ResponseCache::key` returns the same value as before this change for the same arguments, and a `--replay` of the committed `ci/baseline.jsonl` still prints `ci/expected.txt` byte for byte. (checked by: the existing unit test `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged and passing; `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl | diff ci/expected.txt -` exit code 0)
- [x] AC2 — Every line written after this change carries format version `1` and exactly five recorded components: SHA-256 hashes of the input, the preamble and the document, and the model name and `max_tokens` as plain values (a string and an integer). The recorded `model` is the requested model, the one that goes into the key (`spec.agent.model`), not the model a fallback provider may serve (item 03 records that separately). The node ID gets no hash; it is stored as today, in plain text (`src/replay/mod.rs:24-29`). A line without a version field is read as version 0 and is still accepted by `--replay`. (checked by: `tests/per_node_hashing.rs::new_lines_carry_version_and_components`; `tests/per_node_hashing.rs::old_format_lines_still_replay`)
- [x] AC3 — Pairing: `--diff` pairs entries by node ID; when a file holds several entries for one node ID, the last line in the file wins, whatever its version. (checked by: `tests/per_node_hashing.rs::last_entry_per_node_id_wins`, with a file holding two version 1 entries for `writer`; `tests/per_node_hashing.rs::last_line_wins_across_versions`, with a version 0 line after a version 1 line for the same node and the reverse)
- [x] AC4 — In `pipeline.toml` (`researcher` → `writer` → `critic`), two runs where only `writer`'s preamble differs: `--diff` prints `writer` once, names `preamble` as the changed component, and prints `critic` once with the reason "input changed because upstream `writer` changed", not as its own change. Each changed response gets a unified diff. No `removed`/`added` lines are printed for these nodes. Exit code 1. (checked by: `tests/per_node_hashing.rs::preamble_change_is_reported_per_node`)
- [x] AC5 — A change to `model`, to `max_tokens` and to the `--input` document is each named as the changed component. For `model` and `max_tokens`, `--diff` also shows the old and new values, e.g. `model: gpt-4o-mini → gpt-4o` and `max_tokens: 4096 → 1024`. A changed `input` whose upstream responses are identical on both sides is named as `input`, without the upstream reason. (checked by: `tests/per_node_hashing.rs::each_component_is_named`, one case per component)
- [x] AC6 — Fallbacks. Old format: when the winning line (AC3) on either side is version 0, that node is matched by key, as today, and no component or upstream reason is named. Same key and same response: nothing printed. Same key and different response: a unified diff of the response, exactly as today. Different key: the node is printed once as changed, with no reason, followed by a unified diff of the two responses; it is not printed as `removed` plus `added`. `--diff` prints to stderr exactly one note per input file that contains at least one version 0 line, naming that file. Old-format input is not an error: stderr holds only those notes, the exit code is 0 for no differences and 1 for differences, as today (`src/main.rs:108`), and stdout for the inputs of the existing `tests/cli.rs` diff tests is byte-identical to today's. Cases tested: one file wholly old format; both files old format with the same node ID and different keys; a mixed file where one node's last line is version 0 and another node's is version 1. Version 1 case (Decision 01.13): when both winning lines are version 1 and their keys differ but every recorded component (the three hashes and the two plain values) matches in both lines, the node is printed once as `changed (reason unknown)`, followed by a unified diff of the two responses if they differ (none if they are identical); it is not printed as `removed` plus `added`, no note is printed, and the exit code is 1. This covers any key component that has no recorded hash, today or in later items. (checked by: `tests/per_node_hashing.rs::old_format_falls_back_to_key_matching`, `tests/per_node_hashing.rs::mixed_file_falls_back_per_node`, `tests/per_node_hashing.rs::key_change_with_matching_components_is_reason_unknown`, the last using two hand-written version-1 lines and asserting stderr is empty)
- [x] AC7 — A node present in only one run is still reported as `removed` or `added`. Two identical runs give empty stdout and exit code 0. Same key with a different response still prints a unified diff. (checked by: existing `tests/cli.rs::diff_prints_removed_and_added_nodes`, `tests/cli.rs::diff_of_same_responses_is_empty` and `tests/cli.rs::diff_prints_changed_response` still passing)
- [x] AC8 — The cache key and its component fields are computed in one place: a new public function `ResponseCache::key_for(spec, inputs, ctx)` builds them from the node, its inputs and the run context, and both `CachedExecutor` and the TUI's `RecordingExecutor` call it instead of `ResponseCache::key` with their own arguments. Live runs from the CLI and from the TUI write identical version, component and upstream fields for the same node and inputs. (checked by: `grep -rn 'ResponseCache::key(' src/ --include=*.rs | grep -v 'src/replay/'` prints nothing; `src/replay/mod.rs::tests::key_for_matches_key`; `tests/per_node_hashing.rs::cli_and_tui_write_same_components`)
- [x] AC9 — Newer versions are refused, not skipped: a cache line whose format version is higher than the binary supports (after this item: any version above 1) makes every reader fail: `ResponseCache::get` (the lookup behind `--replay`, the TUI's replay and library users), `--diff`, and the TUI. A file containing such a line fails the lookup wherever the line is, even if a matching entry comes after it, since `get` reads the whole file. The error names the file, the line number, the version found and the version supported, and says to upgrade dag-agent; the command exits non-zero, and no API-key error or live call happens first. A malformed line keeps today's behaviour in each reader. (checked by: `src/replay/mod.rs::tests::get_refuses_newer_version`, with the newer line before the matching entry; `tests/per_node_hashing.rs::newer_version_is_refused_by_replay`, `tests/per_node_hashing.rs::newer_version_is_refused_by_diff`, `tests/per_node_hashing.rs::newer_version_is_refused_by_tui_replay`, each asserting the four facts in the message)
- [x] AC10 — Unknown fields are ignored, so the version policy of Decision 01.11 holds: a version-1 line carrying an extra field this binary does not know is read normally by `ResponseCache::get`, `--replay` and `--diff`. (checked by: `src/replay/mod.rs::tests::get_ignores_unknown_fields`, `tests/per_node_hashing.rs::diff_ignores_unknown_fields`)

## Constraints from CLAUDE.md

- Same inputs + same cache → same outputs: lookups keep using the unchanged combined key (`src/replay/mod.rs:88-95`), so a replay returns exactly the responses it returns today.
- Every LLM call goes through `ResponseCache`: unchanged; this item only adds fields to what `put` writes (`src/replay/mod.rs:107-113`).
- Cache format: new fields must be optional when reading. `CacheEntry` is read with `serde_json::from_slice` and unparseable lines are skipped (`src/replay/mod.rs:92`), so a reader that *required* the new fields would silently turn every line of `ci/baseline.jsonl` into a miss. Old lines are read as version 0 (Decision 01.2), and the baseline needs no re-recording (a person re-records it; Claude may not edit `ci/`).
- No `.unwrap()`/`.expect()` outside tests; errors in library code via `thiserror`.

## Risks and catches

- The key is computed in two places today: `CachedExecutor::execute` (`src/replay/mod.rs:170-177`) and the TUI's `RecordingExecutor` (`src/ui/runner.rs:139-146`), each calling `ResponseCache::key` with `format_inputs` itself. `ResponseCache::key_for` (AC8) replaces both, so the new fields are added once. It is public API (item 06, Decision R3a) and needs a `///` doc comment.
- Refusing newer versions changes the lookup: `ResponseCache::get` returns `Option<String>` and skips any line it cannot parse (`src/replay/mod.rs:85-95`). To refuse, it must read the version before deciding, and report an error to its caller: its return type changes from `Option` to `Result`, a breaking change to public API, accepted in Decision 01.12. Today's skipping of malformed lines (a line cut short by a crash) is unaffected by AC9.
- "Last entry wins" by node ID is not the same rule `ResponseCache` applies: the cache's "last line wins" is per *key* (`src/replay/mod.rs:31-34`). In files with several entries per node ID (the TUI appends every run to one file, `src/ui/runner.rs:121-125`; and, once item 04 lands, a plan cache holds one entry per attempt, all with node ID `planner`, `src/planner.rs:52`), `--diff` compares only the last run of each node, while a replay may still serve an earlier entry whose key matches. The diff output for such files describes the last run, not every entry.
- `--diff` today loads no pipeline, only two cache files (`src/main.rs:225-231`). The upstream reason in AC4 therefore needs either upstream information recorded in each line or a pipeline given to `--diff`; which one is for the How. Without one of them, AC4 cannot be met.
- `--diff` reads its own copy of the line format (`src/main.rs:225-231`), separate from `CacheEntry`; the two must stay in step.
- Hashing the input for a root node: the key's `input` for a node without inputs is a fixed prompt (`src/nodes/llm.rs:180-182`), and the document is hashed separately (`src/replay/mod.rs:77-80`). The component list keeps that split so a document change is named as such.
- A key can change while every recorded component (hashes and plain values) matches if a later item adds a key component without a recorded hash. AC6's version-1 case reports such a node as `changed (reason unknown)` rather than failing or printing `removed` plus `added`. Item 07 adds tools to the key and also records an optional `tools_hash` so that `--diff` can name the reason; that field and its reason belong to 07, not here.
- Items 03 and 07 add fields to cache lines. Under Decision 01.11 they add only optional fields and stay at format version 1, so binaries built before them still read their caches; refusing (AC9) is reserved for a change in the meaning of an existing field.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **01.1 Pairing:** pair entries by node ID; if a node ID appears more than once, the last entry wins, the same rule `ResponseCache` uses. (Note: `ResponseCache`'s last-wins rule is per key, not per node ID; see Risks.) Old-format lines (no version field) do not cause an error: they fall back to matching by key, as today, and the diff prints one note saying which file is old-format.
- **01.2 Format version:** add a format-version field now, starting at 1; lines without it are version 0.
- **01.3 Components (revised 2026-12-18 after review):** record the key's components except the node ID: input, preamble and document as SHA-256 hashes, and model and `max_tokens` as plain values, so `--diff` can show old → new values for them. The node ID is stored in plain text and gets no hash (Decision 01.7). Not `timeout_ms` or `tools`.
- **01.4 Output:** no JSON output mode now; listed as a non-goal.
- **01.5 Upstream reason:** "changed because an upstream node changed" is its own reason, separate from a change to the node itself.
- **01.6 Mixed files (answered 2026-12-18):** for each node ID, the latest line wins, whatever its version. If the winning line on either side is old-format, that node is matched by key, as today, and is reported as "changed" without a reason. One note per file says it contains old-format lines.
- **01.7 Node ID hash (answered 2026-12-18):** no hash for the node ID. It is the pairing key and is stored in plain text.
- **01.8 Last-wins note (accepted reading, 2026-12-18):** Decision 01.1's "same rule `ResponseCache` uses" is kept as the person's wording, with the note that the cache's rule is per key (Risks).
- **01.9 Newer cache versions (answered 2026-12-18):** every reader refuses a line whose version is newer than the binary supports: cache lookups, `--replay`, `--diff` and the TUI. The error names the file, the line, the version found and the version supported, and says to upgrade dag-agent. Such lines are not skipped: a skipped line would become a cache miss, and in CI that shows as a confusing missing-API-key error instead of the real cause. This matches what `read_responses` in `src/main.rs` already does with malformed lines.
- **01.10 One key function (from the public-API decision R3a, 2026-12-18):** a public `ResponseCache::key_for(spec, inputs, ctx)` builds the key from the node, its inputs and the run context, and both `CachedExecutor` and the TUI's `RecordingExecutor` use it. It is added in this item, the first one that changes key computation, so the new fields are added in one place rather than two.
- **01.11 Cache format version policy (answered 2026-12-18):** items 03 and 07 add only optional fields and stay at cache format version 1. Raise the version only when the meaning of an existing field changes.
- **01.12 `ResponseCache::get` returns `Result` (answered 2026-12-18):** changing `get` from `Option` to `Result` is accepted. Nothing is published yet, so breaking changes are fine before item 06.
- **01.13 Key change with matching hashes (answered 2026-12-18, revised the same day):** the five recorded components stay as they are (Decision 01.3 and AC2). General rule: when two entries' keys differ but every recorded component matches, `--diff` reports the node as `changed (reason unknown)`. It is a version-1 case of AC6 and covers tools and any future key component.
- **01.14 Binary growth (answered 2026-12-19):** the stripped release binary's growth of 40,552 bytes (13,700,080 → 13,740,632), twice the plan's 20 KiB estimate, is accepted. It adds no dependency, is 0.3 % of the binary, and item 05's measured release profile (7,601,768 bytes, Decision 05.7) leaves ample room under its 10 MiB limit.
- **01.15 Lookup slowdown (answered 2026-12-19):** `cache_lookup_1000/last` going from 163 µs to 768 µs (Benchmarks) is accepted for this item. The shortcut of skipping the version probe for lines that start with `{"version":` is rejected: it depends on byte layout and would let a newer line skip the AC9 check. Containment plan: backlog item 08, "Load the cache once (in-memory index)", which reads and checks the file once and serves lookups from memory.

## Open questions

1. (plan stage) The upstream reason in AC4: record upstream information in each cache line, or give `--diff` a pipeline? (Risks; the second also changes the CLI, since `--diff` conflicts with `--config` today.) It decides which branch of the Lightweight row applies. **Answered 2026-12-19 (plan decision P1):** record it in each line.

## How

### Design

**1. The cache line (`src/replay/mod.rs`).** `CacheEntry` becomes public, with `pub` fields, so `--diff` reads lines with the same type as the cache instead of its own copy (Risks: "the two must stay in step"). It is `#[non_exhaustive]`, so items 03 and 07 can add optional fields without breaking library users. Fields, in serialization order:

| Field | Type | Serde | Why |
|---|---|---|---|
| `version` | `u32` | `#[serde(default)]`; skipped when serializing 0 | A line without it reads as 0 (Decision 01.2). |
| `key`, `node_id`, `response`, `ts` | `String` | as today | Lookup and pairing are unchanged. |
| `components` | `Option<KeyComponents>` | `default`, `skip_serializing_if = "Option::is_none"` | The five recorded components (AC2). `None` on version 0 lines. |
| `upstream` | `Option<BTreeMap<String, String>>` | `default`, `skip_serializing_if = "Option::is_none"` | For each input node ID, the SHA-256 hex of the response it fed in (AC4, P1). `{}` for a node without inputs. A `BTreeMap` so the field serializes in one order. |

`KeyComponents` (public, `#[non_exhaustive]`, `pub` fields): `input_hash: String` (SHA-256 hex of the `input` argument of `key`, i.e. `format_inputs`'s output, so a root node hashes the fixed prompt), `preamble_hash: String`, `document_hash: Option<String>` (the same `hex(sha256(document))` that already goes into the key, `src/replay/mod.rs:77-80`; serialized as `null` when there is no document, so all five fields are always present), `model: String` (`spec.agent.model`, the requested model), `max_tokens: u32`. No field for the node ID (Decision 01.7).

`pub const FORMAT_VERSION: u32 = 1;`. Every new public item, field and enum variant gets a `///` doc comment. No `deny_unknown_fields` anywhere, so unknown fields are ignored (AC10); a unit test pins this.

A version-1 line for `critic` in `pipeline.toml`:

```json
{"version":1,"key":"…","node_id":"critic","response":"…","ts":"…","components":{"input_hash":"…","preamble_hash":"…","document_hash":null,"model":"openai:auto","max_tokens":4096},"upstream":{"writer":"…"}}
```

**2. Parsing one line: `CacheEntry::from_json_line(line: &[u8]) -> Result<CacheEntry, LineError>`** (public). It parses the line as a `CacheEntry`; if that works and `version > FORMAT_VERSION`, it returns `LineError::Newer { found }`. If the parse fails, it parses the line once more as a private `VersionProbe { #[serde(default)] version: u32 }`, which ignores every other field: a version above `FORMAT_VERSION` gives `Newer`, anything else `LineError::Malformed(serde_json::Error)` with the first error. So a newer line is refused even when its other fields no longer fit this binary's types, and an ordinary line is parsed once. `LineError` is a new `thiserror` enum in `src/replay/error.rs`.

New variant `ReplayError::NewerVersion { path: PathBuf, line: usize, found: u32, supported: u32 }`, displayed as:
`` cache file `<path>` line <line> has format version <found>, but this dag-agent reads versions up to <supported>; upgrade dag-agent to read it ``.
Both `get` and `--diff` build this one variant, so the message is the same everywhere (AC9). `From<ReplayError> for NodeError` maps `NewerVersion` to `NodeError::ValidationError(error.to_string())` (P4), and the other variants to `ProviderError`, as today. The whole `NewerVersion` message goes into the `ValidationError` unchanged, so what the user sees (`validation error: cache file … upgrade dag-agent to read it`) still holds all four facts and the upgrade advice; the AC9 tests check the final CLI stderr and TUI screen, after this mapping, not the `ReplayError` alone. The docs that would become wrong are updated: the `ReplayError` enum doc ("Reasons a response cannot be stored", `src/replay/error.rs:7`) and the `From` doc (`src/replay/error.rs:20-21`).

**3. `ResponseCache::get(&self, key) -> Result<Option<String>, ReplayError>`** (Decision 01.12). An unreadable file is still a miss (`Ok(None)`), as today (`src/replay/mod.rs:89`). It splits the file into lines (line numbers from 1) and scans from the end, as today, parsing each line with `from_json_line` until it finds the key: `Newer` → `Err(NewerVersion)`, `Malformed` → skipped, as today. Once it has the match, it still checks every earlier line, but only with the cheap `VersionProbe` (which skips every other field; a line the probe cannot parse is skipped, as malformed lines are today), and returns `Err(NewerVersion)` for the first newer one it meets, so a newer line anywhere in the file fails the lookup (AC9). A miss has already parsed every line fully. The cost is CPU only, no extra I/O: today's worst case (`cache_lookup_1000/first`, every line parsed) is unchanged; the best case (`cache_lookup_1000/last`) now also probes the other 999 lines (P2). Version-1 lines are larger to parse than version 0 because of `components` and `upstream`; the existing synthetic benchmark uses version 0 lines (`benches/core.rs:140-145`), so step 7 adds `cache_lookup_1000_v1/{first,last}` over version 1 lines, keeping the existing IDs unchanged (item 05 refers to them).

**3a. `ResponseCache::check_version(&self) -> Result<(), ReplayError>`** (public, P6). It reads the file (missing or unreadable: `Ok(())`, as `get` treats it as a miss), runs the `VersionProbe` over every line, and returns `Err(NewerVersion)` for the first newer one; lines the probe cannot parse are skipped. `get` uses the same private line-probing helper for the lines before its match, so the refusal rule is written once.

**4. `ResponseCache::key_for(spec, inputs, ctx) -> Result<CacheKey, NodeError>`** (public, AC8, Decision 01.10). It calls `format_inputs(spec, inputs)?` (a missing input is a `ValidationError`, as today), then `Self::key(&spec.id, &input, &spec.agent.model, &spec.agent.preamble, spec.budget.max_tokens, ctx.document.as_deref())` with exactly today's arguments (AC1), and builds `KeyComponents` and `upstream` (for each ID in `spec.inputs`, the SHA-256 hex of `inputs[id]`). `CacheKey` (public, `#[non_exhaustive]`, `pub` fields): `key: String`, `node_id: String`, `components: KeyComponents`, `upstream: BTreeMap<String, String>`. `ResponseCache::key` stays as it is.

**5. `ResponseCache::put(&self, key: CacheKey, response: &str)`** (by value: neither executor uses the key after `put`, so its strings move into the `CacheEntry` without a clone) replaces `put(key: &str, node_id: &str, response: &str)`. It writes `version: FORMAT_VERSION`, `components: Some(…)`, `upstream: Some(…)`. Since it is the only writer, no line without a version is written after this change (AC2). The write path (one `write_all` in `spawn_blocking`) is unchanged.

**6. `CachedExecutor::execute` and the TUI's `RecordingExecutor::execute` (`src/ui/runner.rs:139-148`)** call `ResponseCache::key_for`, then `get(&key.key).await?` (the former only) and `put(key, &response)`. That removes both callers of `ResponseCache::key` outside `src/replay/` (AC8's grep). A newer line during a replay therefore fails the node's lookup with `ValidationError` before the inner executor runs: the CLI's `--replay` reaches it after `check_run_mode`, which skips the API-key check when the cache file exists (`src/main.rs:313-315`), so no API-key error or live call comes first, and the run exits 1 with the message in its error chain. The TUI's replay (`R`) shows the node as failed with the message in its output panel. A live TUI run (`r`) checks the file first (P6): `runner::spawn` gets a new argument, `check: Option<ResponseCache>`, which `App::start_run` sets for live runs only (the replay already refuses through `get`). The spawned task awaits `check_version()` before `engine::execute`; on `Err` it reports `Progress::RunFinished(Err(describe(&error)))` and returns, so no node starts, nothing is appended, and the status bar shows `Run failed: cache file … upgrade dag-agent to read it` (`finish_run`, `src/ui/mod.rs:409-433`). The check runs in the task, not in `start_run`, so the UI thread does no file I/O. The TUI reads the cache only through that replay; its `d` diff compares in-memory runs (`src/ui/widgets.rs:202`) and does not read cache files.

**7. `--diff` moves to a binary-only module, `src/diff.rs`** (`mod diff;` in `src/main.rs`; not part of the library, so not public API for item 06, P5). `main` keeps the argument handling and the exit code. The `Response` struct (`src/main.rs:225-231`) is deleted.

- `read_run(path) -> anyhow::Result<Run>`: reads the file (error as today), skips blank lines, and parses each line with `CacheEntry::from_json_line`. `Newer` → `ReplayError::NewerVersion` (same message as `get`); `Malformed` → today's `invalid cache entry at <path>:<line>` error. `Run { entries: Vec<CacheEntry>, has_old_format: bool }`: one entry per node ID, in the order of each node ID's first line, the last line of each node ID winning whatever its version (AC3); `has_old_format` is set by any version 0 line.
- Both files are read before anything is printed, so a refused or malformed second file prints nothing on stdout. Then, for each distinct file whose `Run` has `has_old_format`, exactly one line on stderr, however many version 0 lines it holds (the two arguments count as one file when their paths, canonicalized with `fs::canonicalize`, are equal, as in `tests/cli.rs::diff_reports_malformed_line`): `` note: `<path>` has entries without a format version; their nodes are compared by cache key only `` (AC6).
- Each node of the old run, in order, is compared with the new run's entry of the same node ID:

| Case | stdout |
|---|---|
| Absent from the new run | `  removed: <id>`, as today |
| Same key | unified diff if the responses differ, as today (no header line) |
| Different key; either side is version 0, or is version 1 without `components` (not written by this binary; no note) | `~ changed: <id>`, then the unified diff if the responses differ |
| Different key; both version 1; at least one reason | `~ changed: <id>`, one line per reason indented by four spaces, then the unified diff if the responses differ |
| Different key; both version 1; no reason | `~ changed (reason unknown): <id>`, then the unified diff if the responses differ (Decision 01.13) |

  then `+ added: <id>` for each node of the new run absent from the old one, as today. Any printed line means exit code 1. The unified diff is today's (`src/main.rs:278-285`, headers `<id> (run 1)` / `<id> (run 2)`).
- Reasons, in this fixed order, each only when its component differs:
  1. `model: <old> → <new>`
  2. `max_tokens: <old> → <new>`
  3. `preamble changed`
  4. `input_hash`: if both `upstream` maps have the same node IDs and at least one hash differs, `` input changed because upstream `<id>` changed `` (several: `` upstream `<a>`, `<b>` changed ``, in `BTreeMap` order); otherwise `input changed` (this covers identical upstream responses, AC5, and an input added or removed).
  5. `document changed` (including a document added or removed).

  AC4's run then prints:

  ```text
  ~ changed: writer
      preamble changed
  --- writer (run 1)
  +++ writer (run 2)
  @@ … @@
  ~ changed: critic
      input changed because upstream `writer` changed
  --- critic (run 1)
  …
  ```

  For the existing `tests/cli.rs` inputs (all version 0, no node ID with two different keys) this gives byte-identical stdout (AC6, AC7); their stderr gains the note.

**8. `README.md:87`** replaces the limitation paragraph with the new output (the example above) and the old-format note; the README's source layout lists `src/diff.rs`. (CLAUDE.md's Architecture list could name it too; a person edits CLAUDE.md.)

**9. `benches/core.rs`** follows the `get` signature change (`?` / `.context(…)`); benchmark IDs are unchanged.

### Files touched

| File | Change |
|---|---|
| `src/replay/mod.rs` | `CacheEntry`, `KeyComponents`, `CacheKey`, `FORMAT_VERSION`, `from_json_line`, `key_for`; `get` and `put` signatures; `CachedExecutor`; unit tests |
| `src/replay/error.rs` | `LineError`; `ReplayError::NewerVersion`; `NodeError` mapping |
| `src/ui/runner.rs` | `RecordingExecutor` uses `key_for` and the new `put`; `spawn` takes `check` and runs `check_version` first (P6) |
| `src/ui/mod.rs` | `start_run` passes the cache as `check` for live runs (P6) |
| `src/main.rs` | `--diff` moves out; `mod diff;` |
| `src/diff.rs` | new, binary-only |
| `benches/core.rs` | `get` returns `Result`; new `cache_lookup_1000_v1` group (step 7) |
| `tests/per_node_hashing.rs` | new |
| `README.md` | `--diff` section |

Not touched: `ci/`, `Cargo.toml`, `bench/` (the Python baselines read only `ci/baseline.jsonl`, which stays version 0), `tests/cli.rs` (AC7 needs its tests unchanged).

**Public API changes:** `ResponseCache::get` returns `Result<Option<String>, ReplayError>`; `ResponseCache::put` takes `(CacheKey, &str)`; new `ResponseCache::key_for`, `ResponseCache::check_version`, `CacheKey`, `KeyComponents`, `CacheEntry` (with `from_json_line`), `LineError`, `FORMAT_VERSION`, `ReplayError::NewerVersion`. `ResponseCache::key` and `CachedExecutor::new` are unchanged. All new items get `///` doc comments.

### Test plan

`tests/per_node_hashing.rs` helpers: `record(toml, responses, document) -> PathBuf` writes a pipeline to a temp dir and runs `engine::execute` through `CachedExecutor` over `MockNodeExecutor` into a new cache file (library only, no network); `run(args)` runs the binary with `FREELLMAPI_API_KEY` removed, as `tests/cli.rs:11-17` does; `line(json)` writes hand-made lines.

| AC | Tests |
|---|---|
| AC1 | `src/replay/mod.rs::tests::key_is_sha256_of_all_fields`, unchanged; the `/verify` replay step (debug build); and in step 7 AC1's exact command, `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl \| diff ci/expected.txt -` |
| AC2 | `new_lines_carry_version_and_components`: records `pipeline.toml` with a document, reads each line as `serde_json::Value`, checks `version == 1`, exactly the five keys in `components` with hashes equal to SHA-256 of the known input, preamble and document, `model == "openai:auto"`, `max_tokens` an integer equal to the spec's, no node-ID hash. `old_format_lines_still_replay`: runs `--replay` on a copy of `ci/baseline.jsonl` and compares stdout with `ci/expected.txt` |
| AC3 | `last_entry_per_node_id_wins` (two version 1 entries for `writer` in one file; only the last is compared); `last_line_wins_across_versions` (version 0 after version 1 for one node, and the reverse; the winning line's version decides between key matching and reasons; plus a version 1 line without `components`, printed as `~ changed: <id>` with no reason and no note); `src/diff.rs::tests::read_run_keeps_last_line_per_node`, a **proptest**: for any sequence of lines with random node IDs and versions 0/1, the entry kept for each node ID is its last line, entries are in order of first appearance, and `has_old_format` is true exactly when some line has version 0 |
| AC4 | `preamble_change_is_reported_per_node`: two `record`s with only `writer`'s preamble changed and a mock whose `writer` response differs; checks the exact stdout above (one `~ changed: writer` line, one `~ changed: critic` line, no `removed`/`added`, nothing for `researcher`) and exit code 1 |
| AC5 | `each_component_is_named`: one case each for `model` (`model: openai:auto → openai:other`), `max_tokens` (`max_tokens: 4096 → 1024`), document (`document changed` on every node), and `input` with identical upstream responses (hand-made version 1 lines whose `input_hash` differs and whose `upstream` maps are equal → `input changed`, no upstream reason) |
| AC6 | `old_format_falls_back_to_key_matching` (one file wholly version 0 with several lines; both files version 0, same node, different keys → `~ changed: <id>` and the diff; stderr holds exactly one note per file and nothing else, also when the same file is passed twice; exit codes 0 and 1); `mixed_file_falls_back_per_node`; `key_change_with_matching_components_is_reason_unknown` (two hand-made version 1 lines, keys differ, components equal; responses equal and different; stderr empty; exit 1) |
| AC7 | `tests/cli.rs::diff_prints_removed_and_added_nodes`, `diff_of_same_responses_is_empty`, `diff_prints_changed_response`, unchanged |
| AC8 | the grep in AC8; `src/replay/mod.rs::tests::key_for_matches_key`, a **proptest** over arbitrary node IDs, inputs (0–3 upstream nodes with arbitrary text), model, preamble, `max_tokens` and optional document: `key_for(..).key == key(..)` with `format_inputs`'s output, `input_hash == sha256(format_inputs(..))`, `upstream` holds exactly `spec.inputs`. `cli_and_tui_write_same_components`: the same mock run once through `CachedExecutor` and once through the TUI (`App::new` + `step`, pressing `r`, as `tests/ui.rs` does); per node, `version`, `key`, `components` and `upstream` are equal |
| AC9 | `src/replay/mod.rs::tests::get_refuses_newer_version` (a `"version":2` line before the matching entry; and a newer line whose other fields have wrong types); `newer_version_is_refused_by_replay` (`--replay` exits non-zero, no `FREELLMAPI_API_KEY` in stderr); `newer_version_is_refused_by_diff` (in either argument; stdout empty); `newer_version_is_refused_by_tui_replay` (`App` on a 400-column `TestBackend` so the message is not wrapped, press `R`, wait for the run to end). `newer_version_blocks_tui_live_run` (P6: `App` over a cache file holding a `"version":2` line, 400-column `TestBackend`, a counting executor; press `r`, wait for `Run failed`; the executor was called 0 times and the file's bytes are unchanged). `src/replay/mod.rs::tests::check_version_refuses_newer_line` (newer line anywhere; missing file is `Ok`). Each checks the path, `line <n>`, `version 2`, `up to 1` and `upgrade dag-agent` in what the user sees |
| AC10 | `src/replay/mod.rs::tests::get_ignores_unknown_fields`; `diff_ignores_unknown_fields` (an extra `"tools_hash"` on both sides gives the same output as without it) |

Also unit tests of `from_json_line` (version 0, version 1, newer, newer with broken fields, malformed). The existing `malformed_lines_are_skipped` and the other `get`/`put` tests are kept, ported to `Result` and the new `put`.

### Cache format and determinism

- The key is computed by the same function with the same arguments (AC1), and lookups still match only on it, so a replay returns the same responses as today. Every recorded value is derived from `spec`, `inputs` and `ctx`; `upstream` is a `BTreeMap`; only `ts` varies between runs, as today.
- Old files: `ci/baseline.jsonl` and every file written before this change read as version 0 with no `components`; `get` matches them by key as today, so CI's replay and `tests/benchmarks.rs` pass without re-recording, and `ci/` is not edited.
- New files read by an old binary: neither today's `CacheEntry` nor `--diff`'s `Response` denies unknown fields, so a binary built before this change still replays and diffs version 1 files by key.
- Newer files read by this binary: refused (AC9). Later items stay at version 1 and add optional fields only (Decision 01.11).

### Size and build time

No new dependency; `Cargo.toml` is unchanged (`sha2`, `similar`, `serde_json` are already used), so no measurable build-time change is expected. The binary gains the reason logic and two serde types; expected growth is a few KiB, under 20 KiB stripped; the stripped release size before and after (`ls -l` of a stripped `target/release/dag-agent`) goes in the Ready-to-merge commit message, as do `cache_lookup_1000/{first,last}` before and after (P2).

**Measured at step 7:** 13,700,080 bytes before, 13,740,632 after: +40,552 bytes (39.6 KiB), over the 20 KiB estimate. `Cargo.toml` and `Cargo.lock` are unchanged, so the growth is this item's serde types, `from_json_line`, `key_for` and the `--diff` reason logic. Accepted (Decision 01.14).

### Steps (one commit each)

1. Line format and refusal: `KeyComponents`; `CacheEntry` public with `version`, `components`, `upstream`; `FORMAT_VERSION`; `LineError`; `from_json_line`; `ReplayError::NewerVersion` and its `NodeError` mapping; `get` returns `Result` and checks every line; `CachedExecutor` and `benches/core.rs` follow. `put` keeps its old signature in this commit and writes no `version` field (`skip_serializing_if` when it is 0) and no `components` or `upstream`, so its lines are today's lines and no version 1 line without components is ever written. Tests first: `from_json_line` cases, `get_refuses_newer_version`, `get_ignores_unknown_fields`. (AC9 for `get`, AC10 for `get`)
2. `key_for`, `CacheKey`, the new `put`; `CachedExecutor` and `RecordingExecutor` use them. Tests first: `key_for_matches_key`, `new_lines_carry_version_and_components`, `old_format_lines_still_replay`, `cli_and_tui_write_same_components`, `newer_version_is_refused_by_replay`, `newer_version_is_refused_by_tui_replay`, `check_version_refuses_newer_line`, `newer_version_blocks_tui_live_run`; then `check_version`, the `spawn` argument and `start_run`. (AC1, AC2, AC8, AC9, P6)
3. Move `--diff` into `src/diff.rs` with no change in behaviour; `tests/cli.rs` passes unchanged. (refactor)
4. `--diff` reads with `from_json_line`, pairs by node ID, prints the notes, and falls back to key matching for version 0. Version 1 pairs with different keys print `~ changed: <id>` with no reasons in this commit. Tests first: `last_entry_per_node_id_wins`, `read_run_keeps_last_line_per_node`, `old_format_falls_back_to_key_matching`, `newer_version_is_refused_by_diff`, `diff_ignores_unknown_fields`. (AC3 first half, AC6 old-format cases, AC7, AC9, AC10)
5. Reasons for version 1 pairs. Tests first: `preamble_change_is_reported_per_node`, `each_component_is_named`, `key_change_with_matching_components_is_reason_unknown`, and the two tests that need reasons to tell the versions apart: `last_line_wins_across_versions`, `mixed_file_falls_back_per_node`. (AC3 second half, AC4, AC5, AC6 mixed-file and version 1 cases)
6. `README.md` `--diff` section.
7. `cache_lookup_1000_v1` benchmarks; `/verify`; AC1's exact `--release` command; fill the Benchmarks table below (P2) and record binary size before and after; rust-reviewer on `git diff master...HEAD`; tick the ACs; `Ready to merge`.

### Benchmarks (P2)

Item 00's cache-lookup benchmarks on the 1,000-line synthetic cache, median of `cargo bench --bench core -- cache_lookup_1000` on the same machine, `master` before and the feature branch after. Filled in at step 7.

| Benchmark | Position | Before (`master`) | After |
|---|---|---|---|
| `cache_lookup_1000/last` | best (match on the last line) | 162.9 µs | 767.9 µs (4.7×) |
| `cache_lookup_1000/first` | worst (match on the first line) | 1.006 ms | 1.037 ms (within noise) |
| `cache_lookup_1000_v1/last` | best, version 1 lines (new) | n/a | 1.269 ms |
| `cache_lookup_1000_v1/first` | worst, version 1 lines (new) | n/a | 1.696 ms |

Measured 2026-12-19, `master` in a scratch worktree and this branch back to back. The machine was busier than in an earlier `master` run the same day (81.2 µs / 592.8 µs), so only same-session pairs are compared. The `/last` increase is the version probe of the 999 earlier lines that AC9 requires (P2); it is a cost to the Faster goal for files with many lines (the TUI appends every run to one file), while a replay of `pipeline.toml` reads 3 lines. Accepted for this item, with backlog item 08 as the containment plan (Decision 01.15).

### Plan decisions (settled by the person, 2026-12-19)

P1–P5 were approved as written below; P6 was changed by the person and is recorded in its changed form.

- **P1 (answers Open question 1):** record upstream response hashes in each line rather than giving `--diff` a pipeline. It needs no CLI change (no clash with `--config`), and it describes the inputs the node actually received, even if the pipeline file changed between the two runs. Cost: the first branch of the Lightweight row, one `"<id>":"<64 hex>"` pair (about 70 bytes plus the ID) per input per line. If approved, the Lightweight row is reduced to that branch when the ACs are ticked.
- **P2 (Faster row):** AC9 forces `get` to look at every line: after the match, the earlier lines get the version-only probe, so `cache_lookup_1000/last` costs more than today, though less than `/first` (full parse of every line, unchanged). The spec's Faster row says 0 and "no extra I/O"; the I/O claim holds, the CPU claim does not for the best case. Keep 0, since a replay of `pipeline.toml` reads 3 lines. **Settled:** record the item 00 cache-lookup benchmarks (best and worst position, 1,000-line file) before and after in the Benchmarks table above.
- **P3 (output format):** the `~ changed: <id>` line, indented reasons and `~ changed (reason unknown): <id>` shown in Design 7. The tests pin these strings.
- **P4 (error kind):** a newer cache line fails the node with `NodeError::ValidationError`, not `ProviderError` as other cache errors do: it is a problem with the input file, not a provider failure. (Item 02's retries sit inside the executor that `CachedExecutor` wraps, `docs/specs/02-provider-config-retries.md:59`, so neither variant would be retried.) **Settled:** the `ValidationError` message must still contain everything AC9 requires: file, line, version found, version supported and "upgrade dag-agent" (Design 2).
- **P5 (module):** `--diff` code lives in a binary-only `src/diff.rs`, not the library, so it adds no public API for item 06.
- **P6 (live TUI runs check first, changed by the person):** a live TUI run (`r`) checks its cache file before writing. If the file holds a line with a newer format version, the run refuses to start, with the same error as AC9: no node runs and nothing is appended (Design 3a and 6; test `newer_version_blocks_tui_live_run`). The CLI's live run needs no change, since it already refuses any existing cache file (`src/main.rs:316-320`). This extends AC9's refusal from readers to the TUI's writer; the ACs themselves are unchanged.
