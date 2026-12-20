# 08 — Load the cache once (in-memory index)

**Status:** In progress
**Backlog item:** 08 · **Depends on:** 01 (format versions and the newer-line check, AC9 of item 01) — met: item 01 is `Done`

## What

A cache lookup no longer reads and parses the whole cache file. `ResponseCache` reads and checks its file once, building an index that records, for the latest line of each key, where that line sits in the file (its byte offset and length), and adds each line it appends itself to that index (Decision 08.2). A hit reads back only that one line. A replay, a live run that hits the cache, and the TUI's repeated runs on one growing file then cost about the same per lookup whatever the file's size (AC1 checks 1,000 and 10,000 lines), and memory stays flat as the file grows (AC10). A run (one CLI invocation, or one TUI run, which reads the file afresh, Decision 08.5) sees the cache as it was when first read, plus its own writes (Decision 08.1): the same file gives the same responses, a newer-format line is still refused, a file changed underneath the run is reported as an error naming the file instead of giving a different response (one narrow rewrite goes undetected by design, Decision 08.4), and the file format is untouched, so `ci/baseline.jsonl` replays as it does today.

## Why

- **Problem:**
  - `ResponseCache::get` (`src/replay/mod.rs:257-279`; the backlog's `:252` points into its doc comment) reads the whole file on every call (`src/replay/mod.rs:258`), splits it into lines (`src/replay/mod.rs:261`) and parses them from the end until the key matches (`src/replay/mod.rs:262-271`). After a match it still runs the version probe over every earlier line (`src/replay/mod.rs:267`, `first_newer` at `src/replay/mod.rs:141-147`), which item 01's AC9 requires. A miss parses every line in full. Each lookup therefore costs one read of the whole file plus CPU in proportion to its line count, whatever the key's position.
  - `ResponseCache` holds only the path (`src/replay/mod.rs:153-156`), so nothing read by one lookup is kept for the next.
  - `check_version` reads and probes the whole file once more (`src/replay/mod.rs:292-301`); the TUI calls it before every live run (`src/ui/mod.rs:309-312`, `src/ui/runner.rs:45-46`).
  - Measured cost, from item 01's Benchmarks table (`docs/specs/01-per-node-input-hashing.md:239-244`), 1,000-line synthetic file: `cache_lookup_1000/last` 162.9 µs before item 01 and 767.9 µs after, `/first` about 1.0 ms, `cache_lookup_1000_v1/first` 1.696 ms. Item 05 re-measured them on the release profile (`docs/specs/05-toolchain-build-hygiene.md:103-106`): `cache_lookup_1000/last` 588.9 µs, `/first` 707.0 µs, `cache_lookup_1000_v1/last` 941.9 µs and `cache_lookup_1000_v1/first` 1,544.0 µs.
  - Item 01 accepted the `/last` slowdown only with this item as its containment plan (Decision 01.15, `docs/specs/01-per-node-input-hashing.md:86`). Item 00 named the cause as a risk first (`docs/specs/00-why-rust-benchmarks.md:61`).
- **Who hits it:**
  - TUI users: one `App` keeps one cache for the whole session (`src/ui/mod.rs:69`, `src/ui/mod.rs:175`), every live run appends to it through `RecordingExecutor` (`src/ui/runner.rs:133-156`), and every replay looks each node up in that growing file (`src/ui/runner.rs:93-94`).
  - CLI users with a long-lived cache file: `--replay` and live runs both go through `CachedExecutor` (`src/main.rs:220`), which looks up every node (`src/replay/mod.rs:403-404`); `plan` does the same for every attempt (`src/main.rs:310-313`).
  - CI is barely affected: the 3-node replay of `ci/baseline.jsonl` reads a short file.
- **Cost of not doing it:** replay and cache-hit time grows with the file's size, not the pipeline's, so the TUI gets slower the longer it is used, and item 01's accepted slowdown has no containment.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | + | A lookup becomes a hash-map lookup plus one read of one line: AC1 sets every `cache_lookup_*` median to at most 20 µs, against 588.9–1,544.0 µs on the release profile today (item 05's table). If the plan's measurements show that reading the line back cannot meet 20 µs, the plan stops and brings the numbers to the person (Decision 08.2). The one full read moves to the first use of the cache; AC2 bounds it by today's worst-case lookup. No change to network-bound LLM latency. |
| Reliable | + | A run gets a snapshot guarantee it does not have today: it sees the cache as it was when first read, plus its own writes (Decision 08.1), which is the Critical Rule "same inputs + same cache → same outputs" applied within one run. A hit on a file rewritten, cut short or deleted underneath the run gives an error naming the file, never a miss or a different response (AC3, Decision 08.4), apart from one accepted, undetected case: a rewrite that keeps a line with the same key and length at the same offset. Each TUI run reads the file afresh (Decision 08.5), so item 01's pre-run check keeps refusing a newer-format line appended between runs (AC8). AC4–AC7 keep today's rules (last line wins, newer line refused, malformed lines skipped, missing file is a miss while the run knows no line, concurrent puts all kept) and add one: a response whose write failed is never returned. One reported line number changes on purpose (AC5). Accepted consequence (Decision 08.1): lines another process appends during the run, including newer-format ones, are not seen by that run. |
| Lightweight | + | No new dependency (AC9). Today every lookup holds a full copy of the file while it runs (`src/replay/mod.rs:258`), and the concurrent lookups of one layer each hold their own. The index keeps only a position per distinct key (Decision 08.2), so AC10 bounds peak RSS: a 10,000-line cache with 4 KB responses stays within 2 MiB of a 10-line one. |

## Why Rust helps here

Nothing specific. The gain is algorithmic (one read instead of one per lookup) and a Python dict would give it too. The only Rust-specific point is that the shared index must be `Send + Sync` to cross the tokio tasks the TUI spawns (`src/ui/runner.rs:44`), which the compiler checks rather than a test.

## Non-goals

- Changing the cache line format, `FORMAT_VERSION`, the key, or `ci/baseline.jsonl`.
- Compacting or rewriting the file (dropping lines whose key appears again later). The file stays append-only.
- Coordination between processes: file locking or a database.
- Seeing lines another process appends after the load (Decision 08.1).
- Keeping responses in memory (Decision 08.2).
- Changing `--diff` (`src/diff.rs`), which reads the file on its own and treats malformed lines as errors (`src/diff.rs:25`).
- Making the first full read faster.

## Acceptance criteria

All benchmark numbers below are taken with one command form, as item 05 did: `env -u FREELLMAPI_API_KEY -u DAG_AGENT_API_KEY cargo bench --locked --bench core -- <filter>`, on the release profile, `master` and the branch back to back on one machine.

- [ ] AC1 — Lookups do not grow with the file. The median of each of `cache_lookup_1000/last`, `cache_lookup_1000/first`, `cache_lookup_1000_v1/last`, `cache_lookup_1000_v1/first` and a new `cache_lookup_10000_v1/first` (10,000 version 1 lines) is at most 20 µs, and the before and after medians are recorded in this spec's Benchmarks section. The existing IDs stay as they are (item 05 refers to them). `cache_lookup_10000_v1/first` has no before number on `master`; it is recorded as n/a, as item 01's table did for its new benchmarks. If the plan's measurements show 20 µs cannot be met with the line read back from disk, the plan stops and reports the numbers; it does not switch to keeping responses in memory (Decision 08.2). (checked by: filter `cache_lookup_`)
- [ ] AC2 — The one-time load is no slower than today's worst-case lookup. A new benchmark `cache_load_1000_v1` measures a fresh `ResponseCache` on the 1,000-line version 1 synthetic file answering its first lookup; its median is at most 1.2 × the median of `cache_lookup_1000_v1/first` on `master` in the same session. (checked by: filter `cache_load_1000_v1` on the branch and `cache_lookup_1000_v1/first` on `master`, both medians in the Benchmarks section)
- [ ] AC3 — When the file is read (Decisions 08.1, 08.3, 08.6). A cache counts as loaded only after a load that succeeded on an existing file. A missing file is not remembered (the next use reads it if it then exists), and a load that fails with `NewerVersion` is not remembered (the next use reads the file again and reports the error again, as today). Within one run, clones share one index and one loaded state. A run is one CLI invocation (`--replay`, a live run, or `plan`) or one TUI run, live or replay; each TUI run starts from a fresh load of the file, so "run" means the same in both (Decision 08.5). After a successful load, within one run, on the cache and its clones:
  - a line appended by another writer is not returned: a lookup of its key is a miss;
  - a newer-format line appended by another writer is not seen: lookups of loaded keys still succeed and a later `check_version` in the same run still passes (the next run sees it, AC8);
  - `check_version` does not read the file again;
  - a hit whose recorded position no longer holds a line with the key looked up (the file was rewritten) returns an error naming the file, and never a response (Decision 08.2); so does a hit whose line can no longer be read at all (file deleted, cut short or unreadable), never a miss (Decision 08.4);
  - a missing file is a miss only while the run has never read from or written to it, which means it has completed neither a successful load of an existing file nor a successful `put` (a load that failed with `NewerVersion` does not count, Decision 08.3). After either, losing the file is an error naming the file, never a miss (Decision 08.6). In particular, a run that started on a missing file and wrote a line with `put` is not yet loaded, so its next lookup tries to load the file; if the file is gone, that lookup is an error naming the file for any key, known or not;
  - after a successful load, a lookup of a key the run does not know is answered from the index as a miss without touching the file, even if the file has since been deleted or cut short; only a hit reads the file and can notice the loss (see "Consequence of 08.1 with 08.6" under Decisions);
  - deleting the file between two TUI runs is not an error: the next run starts on a missing file, has neither read nor written it, and gets misses (Decisions 08.5, 08.6);
  - a rewrite that keeps a line with the same key and the same length at the same offset but changes the response is not detected, and that line is returned: an accepted case, with no per-hit hash check (Decision 08.4); the test pins this so that a change to it is deliberate.
  (checked by: `tests/cache_index.rs::appended_lines_are_not_seen`, `tests/cache_index.rs::newer_line_after_load_is_not_seen`, `tests/cache_index.rs::rewritten_file_is_an_error`, `tests/cache_index.rs::unreadable_line_after_load_is_an_error` (file deleted, and file cut short before the line), `tests/cache_index.rs::same_length_rewrite_is_returned`, `tests/cache_index.rs::line_written_before_first_load_then_deleted_is_an_error` (start on a missing file, `put` a line, delete the file, look up that key and an unknown key: both an error naming the file), `tests/cache_index.rs::unknown_key_after_loss_is_a_miss` (load an existing file successfully, delete it, then an unknown key is `Ok(None)` and a known key is an error naming the file), `tests/ui.rs::deleted_between_tui_runs_is_a_miss` (behind the `tui` feature, like the other TUI tests; a replay after the file is deleted fails with the offline "no cached response" error, not the lost-file error), `tests/cache_index.rs::missing_file_is_not_remembered`, `tests/cache_index.rs::failed_load_is_retried`)
- [ ] AC4 — The last line of a key wins, both for lines loaded from the file and for lines appended by `put` in the same process; a key written N times has one index entry, pointing at its last line. (checked by: `tests/cache_index.rs::last_line_wins_from_file`, `tests/cache_index.rs::put_overrides_loaded_line` (run with the put before the first load and after it), unit test `replay::tests::index_holds_one_entry_per_key`)
- [ ] AC5 — A line with a format version above `FORMAT_VERSION` anywhere in the file when it is loaded makes every lookup and `check_version` return `ReplayError::NewerVersion` whether the key is absent or present and whether the newer line is before or after the match. The line number reported is that of the **first** such line in the file, as `check_version` reports today (`src/replay/mod.rs:297`). This is a deliberate change for `get` when a file has more than one newer line: today a lookup reports the last newer line in the file, the first one it meets scanning from the end (`src/replay/mod.rs:273-274`), unless the match comes after all of them, in which case it reports the first (`src/replay/mod.rs:267`). (checked by: the existing `replay::tests::get_refuses_newer_version`, `replay::tests::check_version_refuses_newer_line` and the newer-line tests in `tests/per_node_hashing.rs`, unchanged and passing — each has one newer line per file; the two `replay::tests` reuse one cache across rewrites, which AC3's "missing file is not remembered" and "failed load is not remembered" allow; plus new `tests/cache_index.rs::first_newer_line_is_reported`, with two newer lines and the key absent, before and after them)
- [ ] AC6 — A file that is missing or unreadable at load time, in a run that has never read from or written to it, is still a miss (Decisions 08.3, 08.6), and malformed lines (for example a line cut short by a crash) are still skipped. (checked by: `tests/cache_index.rs::missing_file_is_a_miss`, `tests/cache_index.rs::unreadable_file_is_a_miss` (a directory at the path, as in AC7), `tests/cache_index.rs::malformed_lines_are_skipped`)
- [ ] AC7 — Concurrent `put`s from one layer are all kept: 32 `put`s with distinct keys run with `join_all` on clones of one cache leave 32 well-formed lines in the file, and each key is returned by a lookup on the same cache and by a fresh `ResponseCache` on the same path. A `put` whose write fails is never returned: on a cache that has already loaded an existing file successfully, the file is moved aside and a directory put in its place, the `put` of a new key returns `ReplayError::IoError` (the append cannot open a directory), the original file is put back unchanged (same bytes, same length), and a lookup of the new key on the same cache is a miss. (Not permission bits: the suite runs as root.) (checked by: new `tests/cache_index.rs::concurrent_puts_are_all_kept` (run with the puts before the first load and after it), alongside the existing unit test `replay::tests::concurrent_puts_are_all_stored` (`src/replay/mod.rs:610`), which stays; new `tests/cache_index.rs::failed_put_is_not_returned`)
- [ ] AC8 — In the TUI, a replay after a live run in the same session returns that live run's responses, as it does today. A newer-format line appended to the file between two TUI runs is refused by the second run, because each run reads the file afresh (Decision 08.5): a second live run refuses to start with item 01's P6 error (no node runs, nothing is appended; `docs/specs/01-per-node-input-hashing.md:255`), and a second replay fails with `NewerVersion`. (checked by: new test `tests/ui.rs::replay_after_live_run_returns_its_responses`, alongside the existing `ui::tests::replay_never_calls_the_live_executor` and `ui::tests::live_runs_ignore_recorded_responses` (`src/ui/mod.rs:565-602`); new test `tests/per_node_hashing.rs::newer_line_between_tui_runs_is_refused`, beside `newer_version_blocks_tui_live_run`, with a live and a replay second run, each asserting that the screen shows the run failed naming the file and the newer line and that the file's bytes are unchanged apart from the appended line; the live case also asserts that the live executor's call count is unchanged)
- [ ] AC9 — Determinism and footprint: the replay of `ci/baseline.jsonl` still matches `ci/expected.txt`, neither file changes, and no dependency is added. (checked by: `/verify`'s replay diff; `git diff master...HEAD --exit-code -- ci/ Cargo.lock` is empty; `git diff master...HEAD -- Cargo.toml` touches no `[dependencies]` line)
- [ ] AC10 — Memory stays flat as the file grows (Decision 08.2). Two cache files hold the 3 lines of `ci/baseline.jsonl` after synthetic version 1 lines whose responses are 4,096 bytes each: 7 of them (10 lines in all) and 9,997 of them (10,000 lines). After `cargo build --release --locked`, for each file, `env -u FREELLMAPI_API_KEY -u DAG_AGENT_API_KEY /usr/bin/time -v target/release/dag-agent --config pipeline.toml --replay --cache <file>` prints output identical to `ci/expected.txt`; the median "Maximum resident set size" over 5 runs on the 10,000-line file is at most 2,048 KiB above that on the 10-line file. The replay makes 3 lookups, the same lookups in both files. Both medians, and `master`'s for the 10,000-line file for reference, are recorded in this spec's Memory section. The plan adds the script that writes the two files and names its path; the files are generated, not committed. (checked by: that script and command, numbers in the Memory section)

## Constraints from CLAUDE.md

- **Same inputs + same cache → same outputs.** Decision 08.1 applies this rule within a run: a run sees the cache as it was when first read, plus its own writes. The index is built with the same rules `get` uses today (last line wins, malformed skipped, newer refused), so a fresh process and a long-lived one return the same response for a key. A response the snapshot does not hold is never returned: not one whose write failed (AC7), and not one from a file rewritten, cut short or deleted underneath the run, which is an error instead (AC3, Decision 08.4), except the accepted same-key, same-length rewrite.
- **Every LLM call goes through `ResponseCache`.** Unchanged: `CachedExecutor::execute` (`src/replay/mod.rs:397-411`) and `RecordingExecutor` (`src/ui/runner.rs:133-156`) keep calling `get` and `put`; only how `get` finds the response changes.
- **No `std::sync::Mutex` guard across `.await`; no `Rc<RefCell<…>>`; `tokio::spawn` closures stay `Send`.** The index is shared by clones of `ResponseCache` that cross into spawned tasks (`src/ui/mod.rs:312-313`, `src/ui/runner.rs:44`), so it must be `Send + Sync` and owned (for example behind an `Arc`). The lock type is for the plan.
- **No `.unwrap()` / `.expect()` outside tests.** A poisoned lock or a load that finds a newer-format line becomes a `ReplayError`; a missing or unreadable file at load, in a run that has never read from or written to it, is a miss (AC6, Decision 08.6).
- **Errors:** the "file changed underneath the run" error of AC3 needs a new `ReplayError` variant (`src/replay/error.rs:11-37`) naming the file, with a `From` arm for `NodeError` (`src/replay/error.rs:54-69`). Its name and the `NodeError` variant it maps to are for the plan.

## Risks and catches

- **Clones must share one snapshot within a run, and only within it.** `ResponseCache` is `Clone` (`src/replay/mod.rs:153`) and the TUI hands clones to each run: in a live run, one clone runs the pre-run `check_version` (`src/ui/mod.rs:312`) and another goes to the executor (`src/ui/mod.rs:313`). If those clones loaded separately, AC3's "`check_version` does not read the file again" and the snapshot guarantee (Decision 08.1) would break. The loaded state must not carry over from one TUI run into the next, since each run reads the file afresh (Decision 08.5, AC8). How the plan scopes the shared state to a run is Open question 1.
- **A `put` cut off by the node's timeout.** The write runs in `spawn_blocking` so it completes even when the node's future is dropped (`src/replay/mod.rs:343-357`). If the index were updated after the `.await`, a cancelled node would leave a line in the file but not in memory: a fresh process would hit it and this one would miss it. See Open question 2.
- **Concurrent puts within a layer.** Nodes of a layer run concurrently through `join_all` (`src/engine/mod.rs:250-255`). Today each `put` is one `write_all` on an append-mode file to keep lines whole (`src/replay/mod.rs:344-355`). The index update must not change that, and two `put`s of the same key must leave the index holding the one whose line is later in the file (AC4).
- **Loading needs `async` and can fail, but `new` is neither.** `ResponseCache::new` is synchronous and infallible (`src/replay/mod.rs:163-168`) and is called 14 times outside `src/replay/` (`src/main.rs`, `src/ui/`, `tests/`, `benches/`). Loading on first use keeps those calls unchanged; loading in `new` would change a public signature. (plan stage)
- **The benchmark's meaning changes.** `bench_lookup_group` reuses one `ResponseCache` for every iteration (`benches/core.rs:178-203`), so after this item `cache_lookup_1000*` measures index hits and the first-versus-last difference its doc comment describes (`benches/core.rs:140-142`) disappears. AC2's new `cache_load_1000_v1` keeps the full-read cost visible; the doc comment must be updated.
- **Item 01's lookup refused a newer line even if it was appended after the run started**, because every lookup re-read the file. After this item a newer line appended during a run is not seen by that run's lookups (Decision 08.1). Lines appended *between* runs are seen: each TUI run reads the file afresh (Decision 08.5), so the TUI's pre-run `check_version` (`src/ui/runner.rs:34-36`, `:45-46`), whose purpose is that "a live run never appends to a file written by a newer dag-agent", keeps working between runs (AC8). The cost is one full load per TUI run, bounded by AC2.
- **The load must not hold the whole file.** Today's `get` reads the file in one piece (`src/replay/mod.rs:258`). A load that did the same would hold about 40 MiB for AC10's 10,000-line file and fail AC10's 2 MiB bound, so the load has to read the file a piece at a time. (plan stage)
- **The index itself must fit in AC10's 2 MiB.** 10,000 entries with the key kept as a 64-character hex `String` plus an offset and a length cost roughly 1.4–1.5 MiB once table capacity and allocator overhead are counted, a tight margin under 2 MiB; keeping the key as its 32 raw bytes roughly halves that. Which to use is for the plan, with the number measured.
- **`put` must learn where its line landed.** An append-mode write (`src/replay/mod.rs:351-355`) does not report the offset it wrote at, and nodes of a layer append concurrently (`src/engine/mod.rs:250-255`). The plan must record each line's true offset; a wrong offset caused by another process appending at the same moment is caught by AC3's key check as an error, not returned as a wrong response.
- **A hit now does I/O.** Each hit reads one line back from disk, so AC1's 20 µs depends on that read; the stop rule in AC1 applies (Decision 08.2). As Decisions 08.4 and 08.6 stand, a deleted file is an error, so a hit has to open the file by path or otherwise notice the unlink, and that `open` counts against the 20 µs. Holding the file open for the whole run instead is Open question 3.
- **The key check does not catch every rewrite.** A rewrite that leaves a line with the same key and the same length at the same offset, but a different response, is returned. Accepted by Decision 08.4: the file is append-only by design, the key check covers realistic rewrites, and a per-hit hash would spend a real share of AC1's 20 µs.

## Decisions

Recorded from the person's answers on 2026-12-20.

- **08.1 Snapshot per run (answer to the first-round Open question 1, option (a)):** the file is read once. This is a guarantee, not a cost: a run sees the cache as it was when first read, plus its own writes, which follows the Critical Rule "same inputs + same cache → same outputs". Accepted consequence: lines appended by another process during a run are not seen by it.
- **08.2 Index holds positions (answer to the first-round Open question 2, option (b)):** the index stores each key's byte offset and length, not the response. A hit reads that one line and checks that its key matches the key looked up; a mismatch (the file was rewritten) is an error naming the file. The 20 µs target of AC1 stays. AC10 bounds memory: peak RSS for a lookup in a 10,000-line cache with 4 KB responses stays within 2 MiB of the same lookup in a 10-line cache. If the plan's measurements show (b) cannot meet 20 µs, the plan stops and brings the numbers back to the person; it does not switch to (a).
- **08.3 Proposals accepted (answer to the first-round Open question 3):** AC1's 20 µs and AC2's 1.2 × targets; a missing file or a failed load is not remembered (AC3); a newer-format line is reported by the first such line in the file (AC5).
- **Consequence of 08.1 with 08.3** (written down for the person, not a new decision): a run that starts on a missing file loads the file at its next use, so a file another process creates during that run is seen by it.
- **08.4 Unreadable lines and same-key rewrites (answer to the second-round Open question 3, 2026-12-20):** a cache line that cannot be read after the first read (file deleted, cut short or unreadable) is an error naming the file, like a key mismatch, never a miss. No per-hit hash check: the file is append-only by design, the key check covers realistic rewrites, and hashing each hit would spend a real share of the 20 µs budget. A rewrite that keeps a line with the same key and the same length at the same offset is an accepted, undetected case.
- **08.5 A run in the TUI (answer to the second-round Open question 4, option (a), 2026-12-20):** in the TUI each run reads the file afresh, so "run" means the same in the CLI and the TUI, and item 01's pre-run check (P6) keeps working between runs. AC8 tests that a newer-format line appended between two TUI runs is refused by the second run.
- **08.6 Losing a file the run knows (answer to the third-round Open question 3, 2026-12-20):** an error naming the file, as in 08.4. Rule: a missing file is a miss only while the run has never read from or written to it; once the run knows any line, losing it is an error. This covers a run that started on a missing file and wrote a line with `put` before its first load. Checked by `tests/cache_index.rs::line_written_before_first_load_then_deleted_is_an_error` (AC3).
- **Consequence of 08.1 with 08.6** (written down for the person, not a new decision): 08.6's rule is applied where the run touches the file. After a successful load, the run reads the file only on a hit, so it notices a lost file only on a hit; a lookup of a key it does not know is a miss from the snapshot, as for lines another process appends (AC3). Noticing the loss on every miss would cost a `stat` per lookup against AC1's 20 µs. A run that has written a line but has not yet loaded does touch the file on its next lookup, so there 08.6 gives an error for any key (AC3).

## Open questions

1. **How the index is shared and locked** (`tokio::sync::RwLock`, `std::sync::Mutex` used only inside `spawn_blocking`, or another design), how the key is stored, how the load streams the file, how `put` records its offset, and whether `check_version` stays a separate method or becomes the load itself. How a TUI run starts from a fresh load (Decision 08.5) while the clones used within that run share one index. Also what `check_version` does in a run that wrote a line before its first load and then finds the file gone (no current caller reaches that state: the TUI checks only before a live run, `src/ui/runner.rs:45-46`). Also what `put` does to the index while the cache is not yet loaded (for example a TUI session that starts with no file), so that AC4's "put overrides loaded line" holds whatever the order of load and put. (plan stage)
2. **A `put` whose node is cancelled mid-write** (Risks): whether an AC should require that, after a `put` future is dropped once its write has started, a later lookup on the same cache returns the response exactly when the file holds the line, and how a test can start the write deterministically before dropping the future. (plan stage)
3. **Hold the cache file open for the whole run** instead of opening it on each hit. On Linux a deleted file that is still open stays readable, which matches Decision 08.1's snapshot, and it takes the `open` off AC1's 20 µs path. If the plan adopts it, deleting the file mid-run becomes harmless rather than an error, which narrows the "file deleted" case of Decisions 08.4 and 08.6 and the deletion tests of AC3 (`unreadable_line_after_load_is_an_error`, `line_written_before_first_load_then_deleted_is_an_error`, and the known-key half of `unknown_key_after_loss_is_a_miss`); adopting it in the plan means amending 08.4, 08.6 and those AC3 tests, for the person to approve at plan approval. Cutting the file short still gives an error, since the open file sees it: before the line it is 08.4's "cannot be read" error (a short read), and only a file cut short and then appended to reaches the key check. A file replaced by a rename would also go unnoticed, since the open file still reads the old one. The plan also has to say how a run that starts on a missing file gets a handle once its first `put` creates the file. (plan stage)

## How

Line numbers below are from `master` at `4ad160d`, the commit that approved this spec; the citations in the approved sections still hold there.

### Measurement that settles AC1's stop rule

AC1 and Decision 08.2 say the plan stops if 20 µs cannot be met with the line read back from disk. A throwaway prototype (not committed: a `main` that writes the synthetic file, then times 20,000 calls of the hit as described, and 50 full loads with a `BufReader` and `read_until`, each with `std::time::Instant`; same release profile as `Cargo.toml`, same synthetic version 1 lines as `benches/core.rs:156-176`, this machine, `rustc 1.100.1`, 2026-12-20) timed one hit as the build will do it: open the file by path, seek to the recorded offset, read the line's bytes, parse it as a cache entry and compare the key. 20,000 iterations each:

| Hit path | 1,000-line file | 10,000-line file |
|---|---|---|
| Synchronous `std::fs` read on the calling thread | 3.16 µs | 3.21 µs |
| The same read inside one `tokio::task::spawn_blocking` (current-thread runtime, as the benches use) | 59.34 µs | 59.55 µs |
| The same, multi-thread runtime | 57.74 µs | 57.56 µs |

The same prototype loaded the 1,000-line file (buffered, line by line, full parse, building the index) in 1,453.6 µs per load, against `cache_lookup_1000_v1/first` = 1,544.0 µs on the release profile (item 05's table), so AC2's 1.2 × bound looks reachable; the 10,000-line load took 14.5 ms.

Conclusion: reading the line back meets 20 µs only if the hit reads synchronously on the task that calls `get`; a hop to the blocking pool alone costs about three times the budget, and `tokio::fs` makes one hop per operation (open, seek, read). The plan therefore reads hits synchronously (Design 4) and does not stop. The real numbers come from `cargo bench` in step 7; if they miss 20 µs there, the build stops and reports them, as AC1 says.

### Design

**1. Shared run state behind `ResponseCache` (Open question 1).** `ResponseCache` becomes

```rust
#[derive(Clone)]
pub struct ResponseCache {
    path: PathBuf,
    run: Arc<RunState>,
}

struct RunState {
    /// Serialises loads, so concurrent first lookups read the file once.
    load: tokio::sync::Mutex<()>,
    /// Locked only in synchronous code, never across an `.await`.
    state: std::sync::Mutex<State>,
}

struct State {
    loaded: bool,          // a load of an existing file succeeded (AC3)
    wrote: bool,           // a `put` of this run succeeded (Decision 08.6)
    index: Index,          // key -> position of its latest line
}
```

Clones share `run`, so within one run every clone sees one index and one loaded state (AC3, Risks "Clones must share one snapshot"). `Arc` plus two locks keeps the type `Send + Sync` for the tasks the TUI spawns (`src/ui/runner.rs:44`). Why two locks: the load awaits a blocking task, so the lock that serialises loads must be `tokio::sync::Mutex` (CLAUDE.md: no `std` guard across `.await`); the index is touched by `put`'s blocking task, which cannot await a tokio lock, and by `get`, which only copies one position out, so it is a `std::sync::Mutex` that is never held across an `.await`. A poisoned `std` lock becomes `ReplayError::IoError(io::Error::other("cache index lock poisoned"))` (Constraints: a poisoned lock becomes a `ReplayError`; no new variant needed).

`Debug` is written by hand and shows `path`, `loaded`, `wrote` and the number of index entries, not the entries; it reads them with `try_lock` and prints `<locked>` when the lock is held or poisoned, so it cannot deadlock and needs no `unwrap`; so a `{:?}` of a cache with 10,000 keys stays one line. `ResponseCache::new` stays synchronous and infallible (Risks "Loading needs async"): it builds an empty, unloaded `RunState`. No caller of `new` changes.

**2. A TUI run starts afresh (Decision 08.5).** New public method:

```rust
/// Returns a cache on the same path that has not read the file yet, for a
/// new run. Its clones share its state; `self` and its clones are unaffected.
pub fn new_run(&self) -> Self
```

`App::start_run` (`src/ui/mod.rs:309-327`) calls `let cache = self.cache.new_run();` once and hands clones of that to the pre-run check and the executor (today `src/ui/mod.rs:312-313` clone `self.cache` twice). So the two clones of one run share a load (AC3: `check_version` does not read the file again), and the next run reads the file afresh (AC8). `self.cache` itself never loads. CLI paths need no change: each invocation builds one `ResponseCache` (`src/main.rs:220`, `src/main.rs:310-313`), which is one run.

**3. The index (`src/replay/index.rs`, new private module).**

- `type Index = HashMap<IndexKey, Pos>`; `struct Pos { offset: u64, len: u64 }` (the line's first byte and its length without the newline; a valid last line with no newline, as `read_until` returns it at end of file, keeps its full length); `struct IndexKey([u8; 32])`.
- `IndexKey::of(key: &str)`: a key of 64 lowercase hex characters, which is what `ResponseCache::key` returns (`src/replay/mod.rs:199`), is decoded to its 32 bytes; any other key (version 0 lines and tests may hold any string) is hashed with SHA-256 (`sha2` is already a dependency). Raw bytes instead of the 64-character `String`, per Risks "The index itself must fit": an entry is 48 bytes plus hashbrown's control byte, so 10,000 entries are a 16,384-bucket table of about 800 KiB, about 1.2 MiB at the peak of the last resize, under AC10's 2 MiB. If two different keys ever mapped to one `IndexKey`, the hit's key check (Design 4) would report an error, never return the other key's response. If AC10's measurement fails, the fallback is a 16-byte `IndexKey` (first half), measured again; nothing else changes.
- `insert_latest(index, key, pos)`: keeps the entry with the larger `offset`. This is how "last line wins" holds whatever the order in which loads and `put`s reach the index (AC4, Risks "Concurrent puts within a layer"). Accepted edge: if the file is deleted after a load and a `put` recreates it, the new line starts at a smaller offset than the stale entry, so the stale entry stays and a hit on that key reports the file changed (an error, never a wrong response).
- `load(path) -> Result<Loaded, LoadError>`, synchronous, run in `spawn_blocking`: opens the file, reads it with a `BufReader` (8 KiB buffer) line by line with `read_until(b'\n')` into one reused `Vec<u8>`, tracking each line's byte offset. Each line goes through `CacheEntry::from_json_line` (`src/replay/mod.rs:117-128`), so the index follows exactly today's rules: a valid line is inserted with `insert_latest`; `LineError::Malformed` is skipped; the first `LineError::Newer` stops the load and returns its line number (counted from 1) and version. Only one line is ever held in memory (Risks "The load must not hold the whole file"). Results: `Ok(index)`, `Err(LoadError::Io(io::Error))` (missing or unreadable, at open or while reading), `Err(LoadError::Newer { line, found })`.

**4. `get` (`src/replay/mod.rs:257-279`).**

1. `ensure_loaded` (below).
2. Lock `state`, copy out `index.get(&IndexKey::of(key))`, unlock. `None` is `Ok(None)` without touching the file (AC3: an unknown key after a successful load is a miss even if the file is gone).
3. On `Some(pos)`: read the line synchronously on the calling task with `std::fs`: `File::open(&self.path)`, `seek(SeekFrom::Start(pos.offset - 1))` and `read_exact` of `pos.len + 1` bytes (or from 0 and `pos.len` bytes when `pos.offset == 0`), check that the extra first byte is `\n`, then `CacheEntry::from_json_line` on the rest and `entry.key == key`. Any failure (open fails, short read, no newline before the line, line not a valid entry, other key) is `ReplayError::FileChanged` naming the file (AC3, Decisions 08.2, 08.4, 08.6). Otherwise `Ok(Some(entry.response))`.

The newline check catches a recorded offset that no longer starts a line, which only a file changed underneath the run produces: `put` never glues its line onto a partial one (Design 6, Decision P2), so every line this run indexes starts after a newline or at byte 0. The one exception is another process leaving a partial line between this `put`'s last-byte check and its write (for example by crashing mid-append); the run's own line then fails the check as `FileChanged`, a fresh process skips it as malformed, and that case falls under coordination between processes, a non-goal.

Why synchronous: the measurement above (3.2 µs on the thread versus about 58 µs through `spawn_blocking`). The read is one `open`, one `seek` and one read of one line, a few microseconds on a local file, which is shorter than one hop to the blocking pool. A comment at the call says so and cites this section. Opening by path on each hit is what makes a deleted file an error (Decisions 08.4, 08.6).

**`ensure_loaded`:** if `state.loaded`, return at once (one uncontended lock). Otherwise take `run.load`, check `loaded` again (another clone may have loaded meanwhile), note `wrote_before = state.wrote` and drop that `std` guard before any `.await` (CLAUDE.md), run `index::load` in `spawn_blocking`, then:

- `Ok(loaded)`: lock `state`, fold the entries `put` already made into `loaded` with `insert_latest` (usually none, so the table is moved, not copied), store it, set `loaded = true`.
- `Err(Io)`: if `wrote_before`, the run knows a line it can no longer read: `ReplayError::FileChanged` (Decision 08.6, AC3 `line_written_before_first_load_then_deleted_is_an_error`). Otherwise `Ok(())` with `loaded` still false, so the next use reads the file again (AC3 "missing file is not remembered", AC6). `wrote_before` is read before the load starts so that a `put` that creates the file while the load is reading cannot turn a correct miss into an error.
- `Err(Newer { line, found })`: `ReplayError::NewerVersion` with that line, `loaded` still false (AC3 "failed load is retried", AC5: the first newer line in the file).

**5. `check_version` (`src/replay/mod.rs:292-301`) becomes `ensure_loaded` (Open question 1).** It keeps its name and signature, so `src/ui/runner.rs:46` is unchanged. After a successful load it returns `Ok(())` without reading (AC3). On a missing file it passes while the run has not written (today's behaviour, `src/replay/mod.rs:293-295`); in a run that wrote a line before its first load and then finds the file gone it returns `FileChanged`, the same answer `get` gives (the sub-question of Open question 1; no current caller reaches that state). Its doc comment says it reads the file at most once per run. `first_newer` (`src/replay/mod.rs:141-147`) loses its last callers and is removed; `probe_version` stays (used by `from_json_line`).

**6. `put` (`src/replay/mod.rs:324-360`) starts on a new line (Decision P2) and records where its line landed (Open question 2, Risks "`put` must learn where its line landed").** The blocking task opens the file with `read(true).append(true).create(true)` (today `create` and `append`, `src/replay/mod.rs:351-354`). If the file's length is above 0, it reads the last byte (`seek(SeekFrom::End(-1))` and a 1-byte read; in append mode a seek moves only where reads happen, every write still goes to the end); if that byte is not `\n`, the buffer written is `\n` followed by the line, otherwise just the line. The check costs a metadata call, a seek and a 1-byte read per `put`, a few microseconds next to the network-bound LLM call each `put` follows; no benchmark covers `put`. Either way it is still one `write_all` (`src/replay/mod.rs:355`), so lines from concurrent `put`s do not interleave. The check and the write are not atomic: two `put`s that both see a partial last line both prefix a newline, which leaves one empty line, skipped as malformed like any other (AC6); a `put` that sees another's newline already written adds none. After the write, `(&file).stream_position()` gives the end of the line just written: with `O_APPEND` the kernel moves the file offset to the end of this write, whatever other appenders do, so `offset = end - line.len()`, where `line` is the entry and its newline without any prefix. Then, still inside the blocking task, it locks `state`, calls `insert_latest(key, Pos { offset, len: line.len() - 1 })` and sets `wrote = true`. Consequences:

- A `put` whose write fails returns before touching the index, so its response is never returned (AC7 `failed_put_is_not_returned`).
- The index update runs in the same blocking task as the write, so a node cancelled by its timeout after the write started still has its line indexed when the write succeeds, and not indexed when it fails (Open question 2): the index holds the response exactly when the file holds the line. This needs no new AC; it is pinned by the unit test `replay::tests::dropped_put_is_still_indexed` (Test plan). Whether to add an AC for it is the person's call at plan approval.
- A `put` before the first load inserts into the unloaded index; the load later folds it in with `insert_latest`, so AC4's "put overrides loaded line" holds in either order (Open question 1).
- A line another process appends at the same instant cannot shift this offset (the position comes from this write), and if a `write_all` were ever split by the kernel and interleaved, AC3's key check turns the bad position into an error, never a wrong response.

**7. Error (`src/replay/error.rs`).** New variant:

```rust
/// The cache file changed during the run: a line the run knows is gone or
/// holds another key. Run again to read the file afresh.
#[error("cache file `{}` changed during this run ({detail}); run again to read it afresh", path.display())]
FileChanged {
    /// The cache file.
    path: PathBuf,
    /// What was found instead of the expected line.
    detail: String,
},
```

`detail` is one of "it can no longer be opened: {io error}", "the line at byte {offset} can no longer be read: {io error}", "the line at byte {offset} no longer holds the expected key", "the line at byte {offset} no longer starts a line". `From<ReplayError> for NodeError` maps it to `NodeError::ValidationError` with the whole message, like `NewerVersion` (`src/replay/error.rs:61-63`): the input file is at fault and the user must see which one. The `From` impl's doc comment (`src/replay/error.rs:55-60`) is updated to name both variants. `ReplayError` is not `#[non_exhaustive]`, so the new variant is a breaking change for code matching it exhaustively outside the crate; the crate is unpublished (item 06 is later), so this is noted, not contained.

**8. Benchmarks (`benches/core.rs`).** `bench_lookup_group` takes the line count and the cases. Existing IDs stay (AC1). Added: `cache_lookup_10000_v1/first` (10,000 version 1 lines, one case) and `cache_load_1000_v1` (each iteration builds `ResponseCache::new` on the 1,000-line version 1 file and answers its first-line lookup, AC2; `new`'s `create_dir_all` on an existing directory is part of what is timed, as it is part of every real run's first lookup). The doc comment at `benches/core.rs:136-142`, which says the scan makes the first line the worst case, is rewritten: after this item the lookup groups measure index hits (one line read back) and `cache_load_1000_v1` measures the one full read. The file header's ID list (`benches/core.rs:8-10`) gains the two new IDs.

**9. AC10 script (`bench/cache_rss.py`, new).** Python 3 standard library only, like `bench/compare.py`. `python3 bench/cache_rss.py [--binary target/release/dag-agent] [--runs 5]`: in a temporary directory it writes `cache_10.jsonl` (7 synthetic version 1 lines with 4,096-byte responses, then the 3 lines of `ci/baseline.jsonl`) and `cache_10000.jsonl` (9,997 synthetic lines, then the same 3), checking that no synthetic key equals a baseline key; runs AC10's command (`/usr/bin/time -v <binary> --config pipeline.toml --replay --cache <file>`, `FREELLMAPI_API_KEY` and `DAG_AGENT_API_KEY` removed from the environment) `--runs` times per file; fails if any stdout differs from `ci/expected.txt`; prints each median "Maximum resident set size" in KiB and the difference. The files are generated, never committed. On `master` each of the replay's 3 lookups reads the 40 MiB file whole (`src/replay/mod.rs:258`), so `master`'s number is recorded for reference only.

**10. Docs.** `README.md` and `bench/README.md`: any text that says a lookup reads the file is updated in step 6 (`grep -n -i 'cache' README.md bench/README.md` at that step). CLAUDE.md unchanged.

### Files touched

- `src/replay/mod.rs`: `ResponseCache` fields, `new_run`, `get`, `check_version`, `put`, `ensure_loaded`, the hit read; `first_newer` removed; unit tests added.
- `src/replay/mod.rs` also gains `mod index;`, and `put`'s doc comment (`src/replay/mod.rs:312-323`) says it starts on a new line when the file ends mid-line (Decision P2).
- `src/replay/index.rs` (new, private): `Index`, `IndexKey`, `Pos`, `insert_latest`, `load`; unit tests.
- `src/replay/error.rs`: `ReplayError::FileChanged` and its `From` arm.
- `src/ui/mod.rs`: `start_run` uses `new_run`.
- `benches/core.rs`: two new benchmarks, doc comments.
- `bench/cache_rss.py` (new); `bench/README.md`: one paragraph on running it.
- `tests/cache_index.rs` (new), `tests/ui.rs`, `tests/per_node_hashing.rs`: new tests.
- This spec: Benchmarks and Memory sections, ticks.

Public API changes: new `ResponseCache::new_run(&self) -> ResponseCache`; new variant `ReplayError::FileChanged { path, detail }`; `ResponseCache::get` and `check_version` keep their signatures with changed docs (snapshot per run, file changed is an error); `ResponseCache` stays `Clone`, `Debug`, `Send + Sync`. CLI flags and output: unchanged, apart from the new error message when a cache file changes during a run.

### Test plan

New tests are written first and fail before the step that makes them pass. Each test in `tests/cache_index.rs` builds its file in a `tempfile` directory with helpers that write version 1 lines with chosen keys.

| AC | Tests |
|---|---|
| AC1 | `cargo bench` filter `cache_lookup_`, release profile, `master` then branch; medians in Benchmarks, each ≤ 20 µs. |
| AC2 | Filter `cache_load_1000_v1` on the branch and `cache_lookup_1000_v1/first` on `master`, same session; branch median ≤ 1.2 × `master`'s. |
| AC3 | `tests/cache_index.rs::appended_lines_are_not_seen` (load, append a line by hand, its key misses on the cache and on a clone); `::newer_line_after_load_is_not_seen` (load, append a version 2 line, a loaded key still hits, `check_version` passes; a fresh `ResponseCache` refuses it); `::rewritten_file_is_an_error` (load, rewrite with the key's line moved, hit is `FileChanged` naming the file); `::unreadable_line_after_load_is_an_error` (load; delete the file, hit is `FileChanged`; then rewrite the file, load it with a fresh `ResponseCache`, cut it short before the line, hit is `FileChanged`); `::same_length_rewrite_is_returned` (load, replace the response with one of equal length at the same offset, the new response is returned, with a comment that this is Decision 08.4's accepted case); `::line_written_before_first_load_then_deleted_is_an_error` (missing file, `put`, delete, the written key and an unknown key are both `FileChanged`); `::unknown_key_after_loss_is_a_miss` (two cases, file deleted and file cut to 0 bytes after a successful load: unknown key is `Ok(None)`, known key is `FileChanged`); `::missing_file_is_not_remembered` (lookup on a missing file misses, write the file by hand, the same cache then hits); `::failed_load_is_retried` (file with a version 2 line: `NewerVersion`; rewrite without it: the same cache hits); `check_version` not reading again is covered by `newer_line_after_load_is_not_seen`. `tests/ui.rs::deleted_between_tui_runs_is_a_miss` (live run, wait for it, delete the file, replay: the screen shows the offline "no cached response" error and not "changed during this run"). |
| Decision P2 | `tests/cache_index.rs::put_after_unterminated_line_is_found` (a file whose last line is cut short without a newline, in two cases, `put` before the first load and after it; the `put`'s key is returned by the same cache and by a fresh `ResponseCache`; the file's lines are the original ones, the fragment as its own malformed line, then the new line; an earlier valid key still hits). |
| AC4 | `tests/cache_index.rs::last_line_wins_from_file` (three lines of one key, the last returned); `::put_overrides_loaded_line` (two cases: put then first lookup; first lookup then put); unit test `replay::tests::index_holds_one_entry_per_key`, at the path AC4 names, in `src/replay/mod.rs`'s test module (a file with one key written 5 times among others: one entry, at the last line's offset). |
| AC5 | Existing `replay::tests::get_refuses_newer_version`, `replay::tests::check_version_refuses_newer_line` and the newer-line tests in `tests/per_node_hashing.rs`, unchanged; new `tests/cache_index.rs::first_newer_line_is_reported` (two version 2 lines at lines 2 and 4; key absent, key on line 1, key on line 5: each `NewerVersion { line: 2, found: 2 }`). |
| AC6 | `tests/cache_index.rs::missing_file_is_a_miss`; `::unreadable_file_is_a_miss` (a directory at the path; `get` is `Ok(None)` and `check_version` is `Ok(())`); `::malformed_lines_are_skipped` (a truncated line and a non-JSON line between valid ones; both valid keys hit). Existing `replay::tests::malformed_lines_are_skipped` stays. |
| AC7 | `tests/cache_index.rs::concurrent_puts_are_all_kept` (two cases, puts before and after the first load: 32 `put`s with distinct keys via `join_all` on clones; the file has 32 well-formed lines; each key hits on the cache and on a fresh `ResponseCache`); `::failed_put_is_not_returned` (load an existing file; rename it aside; create a directory at the path; `put` of a new key is `IoError`; remove the directory, rename the file back, assert bytes and length unchanged; the new key misses on the same cache). Existing `replay::tests::concurrent_puts_are_all_stored` stays. |
| AC8 | `tests/ui.rs::replay_after_live_run_returns_its_responses` (live run with the gated executor, then replay in the same `App`: every node shows the live run's output); `tests/per_node_hashing.rs::tui::newer_line_between_tui_runs_is_refused` beside `newer_version_blocks_tui_live_run` (`tests/per_node_hashing.rs:716`): the cache file is written before the first run with the 3 lines of `ci/baseline.jsonl`, so the first run's `check_version` loads it successfully; this precondition is what makes the test fail without `new_run` (on a missing file the first run never loads, and the second run's load would refuse the line anyway). Then a first live run, then a version 2 line appended by hand (line 7: 3 baseline lines plus the first run's 3; `assert_names_newer_line` is given the number counted from the file at that moment), then (case 1) a second live run: the screen shows the run failed naming the file and the newer line, the executor's call count is unchanged, the file's bytes are the first run's plus the appended line; (case 2) a replay: the screen shows the same failure and the file is unchanged. Existing `ui::tests::replay_never_calls_the_live_executor` and `ui::tests::live_runs_ignore_recorded_responses` stay. |
| AC9 | `/verify`'s replay diff; `git diff master...HEAD --exit-code -- ci/ Cargo.lock`; `git diff master...HEAD -- Cargo.toml` empty. |
| AC10 | `python3 bench/cache_rss.py` on the branch's release binary and on `master`'s; medians in the Memory section, 10,000-line median ≤ 10-line median + 2,048 KiB. |

Further unit tests, not tied to one AC: `replay::index::tests::index_key_decodes_hex_and_hashes_others` (a 64-character lowercase hex key decodes to its bytes; "key", an uppercase hex key and a 63-character key are hashed; distinct inputs give distinct `IndexKey`s); `replay::tests::file_changed_maps_to_validation_error` (the `From` arm, and the message contains the path); `replay::tests::dropped_put_is_still_indexed` (`#[tokio::test(flavor = "multi_thread")]`: load an existing file; poll a `put` of a new key once with `futures::poll!`, which starts its blocking task, then drop the future; within 5 s a lookup of that key on the same cache returns the response, and the file holds its line); `replay::tests::dropped_failed_put_is_not_indexed` (same, with a directory at the path after the load so the write fails: after the blocking task has had 1 s, the key misses and the file is unchanged; a one-sided check: a blocking task that has not run yet also gives a miss). Proptest: `replay::index::tests::load_matches_linear_scan`: for any sequence of up to 50 lines drawn from {valid line with one of 5 keys, malformed line}, every key's lookup through the index equals the response of the last valid line with that key in the sequence, or a miss, which is today's `get` rule.

### Cache format and determinism

The line format, `FORMAT_VERSION`, the key and the line `put` writes are unchanged; the only new byte `put` may write is a `\n` before its line when the file ends without one (Decision P2), which ends the fragment as its own malformed line, exactly what a reader already assumes. So every existing file, `ci/baseline.jsonl` included, reads as before: the load applies `CacheEntry::from_json_line` to every line, the same function today's `get` uses, with the same outcomes (last valid line wins, malformed skipped, newer refused). AC9's replay diff checks it byte for byte. Within a run the index makes lookups depend only on the file as first read plus the run's own writes (Decision 08.1), never on timing; the `HashMap`'s iteration order is never observed, only point lookups. The one deliberate difference is AC5's line number for `get` on files with more than one newer line.

### Binary size and build time

No dependency is added (`sha2`, `tokio`, `serde_json` are already used), so build time is not expected to change. Per CLAUDE.md the size is not estimated: step 1 measures the stripped release binary on `master` and step 7 on the branch (item 05's method: `strip -o` a copy and `stat -c %s`; `[profile.release]` already has `strip = true`, `Cargo.toml:62`, so the copy is the same size, kept only to match item 05), and both numbers go in the Memory section with the commit.

### Ordered steps

Branch `feat/08-cache-in-memory-index` from `master`. Each step writes its failing tests first, ends with `cargo check`, and is one commit.

1. **Baseline (AC1, AC2, AC10 before numbers).** Add `bench/cache_rss.py`. On `master`'s sources (the branch has only the script): `cargo bench` with AC1's command, filter `cache_lookup_`; `cargo build --release --locked`; `python3 bench/cache_rss.py` (master reference for the 10,000-line file); stripped release size. Record in Benchmarks and Memory. Commit `bench: add cache RSS script and record item 08 baseline`.
2. **Error variant.** `ReplayError::FileChanged`, its `From` arm, `file_changed_maps_to_validation_error`. Commit `feat(replay): add FileChanged error`.
2b. **`put` starts on a new line (Decision P2; a bug that predates this item).** Test first: `tests/cache_index.rs::put_after_unterminated_line_is_found`, which fails on today's `put` (the new line is glued onto the fragment and both are skipped). Then the last-byte check and newline prefix of Design 6 in today's `put`. Commit `fix(replay): start each put on a new line`.
3. **Index module.** `src/replay/index.rs` with `IndexKey`, `Pos`, `insert_latest`, `load`, and its unit and proptest tests. Until step 4a uses it, the module carries `#![cfg_attr(not(test), allow(dead_code))]`, removed in 4a, so every commit passes clippy with `-D warnings`. Commit `feat(replay): streaming index of cache line positions`.
4a. **Lookups from the index.** `RunState`, manual `Debug`, `ensure_loaded`, `get` with the hit read, `check_version`, `new_run`; `first_newer` removed; `put` still appends as after step 2b (with its newline prefix) and only sets `wrote` and inserts its entry with an offset read the same way (Design 6), so the index stays right. Tests first: the AC3, AC4, AC5, AC6 and AC7 tests of `tests/cache_index.rs` (`put_after_unterminated_line_is_found` included, as a regression guard after step 2b), `index_holds_one_entry_per_key` and `dropped_failed_put_is_not_indexed`. All existing tests must still pass; any that depended on a cache seeing a file changed by hand after its first load within one run is listed in the hand-off with how it was adjusted (none is known: the two `replay::tests` that reuse a cache only meet failed or missing loads, as AC5 notes). Commit `feat(replay): load the cache once per run`.
4b. **`put` and cancellation.** Moves the index update into the blocking task after the write (Design 6). Test first: `dropped_put_is_still_indexed`, the one test that fails before this step (in 4a the index is updated after the `.await`, so a dropped future loses it). The AC7 tests from 4a stay as regression guards. Commit `feat(replay): index each put inside its write`.
5. **TUI runs start afresh (AC8).** Tests first: `replay_after_live_run_returns_its_responses`, `deleted_between_tui_runs_is_a_miss`, `newer_line_between_tui_runs_is_refused` (the last fails before this step: without `new_run` the TUI's shared cache would already be loaded). Then `App::start_run` uses `new_run`. Commit `feat(ui): read the cache afresh for each run`.
6. **Benchmarks and docs.** `cache_lookup_10000_v1/first`, `cache_load_1000_v1`, the doc comments; README if needed (Design 10). Commit `bench: measure index hits and the one-time cache load`.
7. **Measurements.** AC1 and AC2 benchmarks on the branch, back to back with `master` per AC1's command; `cargo build --release --locked`, AC10 via the script, stripped size; record all with commit and `rustc --version`. If any AC1 median exceeds 20 µs or AC2 or AC10 fail, stop here and report the numbers to the person (AC1, Decision 08.2) instead of changing the design. Commit `docs(specs): record item 08 measurements`.
8. `/verify`; rust-reviewer on `git diff master...HEAD`; fix and re-run; tick the proven ACs with test names; `Ready to merge`.

### Plan-stage answers to the open questions

Proposals for the person to accept or change at plan approval:

- **Open question 1:** Design 1–6: `Arc<RunState>` shared by clones; a `tokio::sync::Mutex` that serialises loads and a `std::sync::Mutex` over the index that is never held across an `.await`; the key stored as 32 raw bytes; the load streamed line by line in `spawn_blocking`; `put` records its offset from the append's resulting file position and updates the index inside its blocking task; `check_version` becomes the load; `ResponseCache::new_run` gives each TUI run a fresh state; a `put` before the first load goes into the index and is folded into the load by "larger offset wins"; `check_version` after a pre-load `put` and a lost file returns `FileChanged`.
- **Open question 2:** no new AC. Updating the index in the same blocking task as the write makes "indexed exactly when written" hold by construction; `replay::tests::dropped_put_is_still_indexed` pins it by starting the write with one poll before dropping the future.
- **Open question 3:** not adopted. The file is opened by path on each hit, so Decisions 08.4 and 08.6 and the AC3 deletion tests stand as approved. The measurement above shows the open fits: the whole synchronous hit, open included, took 3.2 µs.

### Decisions on the plan (2026-12-20)

Recorded from the person's answers.

- **P1 Hits read on the calling task:** approved. A hit's one-line read is synchronous `std::fs` I/O on the task that calls `get` (about 3 µs measured), not in `spawn_blocking` (about 58 µs). AC1 stays at 20 µs.
- **P2 `put` starts on a new line (replaces the plan's earlier choice of a `FileChanged` error for a run's own line written after an unterminated line):** if the file is non-empty and its last byte is not `\n`, `put` prefixes its line with `\n` in the same single write (Design 6). The key is then found in the same run and by a fresh process, and the fragment stays an ordinary malformed line, skipped (AC6). This fixes a bug that predates item 08: today `put` (`src/replay/mod.rs:351-355`) appends without that check, so after a crash leaves a partial last line, the next `put`'s line is glued onto it, becomes malformed, and is silently skipped by every later lookup. Checked by `tests/cache_index.rs::put_after_unterminated_line_is_found` (step 2b).
- **P3 Open questions 1–3:** the proposals above are approved: the shared index as designed (Design 1–6), a unit test for the dropped write instead of a new AC, and the file is not held open.

### Benchmarks

Filled in steps 1 and 7. Command: AC1's, criterion's median point estimate (`target/criterion/<id>/new/estimates.json`, `median.point_estimate`), as item 05 did. Machine: Intel Core i5-10300H, 8 threads, WSL2 Linux 6.6.87.2, x86_64; `rustc 1.100.1 (20ddd0171 2026-11-25)`. `master` numbers from `80d8ab9` sources, 2026-12-20.

| Benchmark | `master` median | Branch median |
|---|---|---|
| `cache_lookup_1000/last` | 431.9 µs | |
| `cache_lookup_1000/first` | 633.6 µs | |
| `cache_lookup_1000_v1/last` | 836.1 µs | |
| `cache_lookup_1000_v1/first` | 1,524.8 µs | |
| `cache_lookup_10000_v1/first` | n/a | |
| `cache_load_1000_v1` | n/a (AC2 bound: 1.2 × 1,524.8 µs = 1,829.8 µs) | |

### Memory

Filled in steps 1 and 7. `python3 bench/cache_rss.py` (5 runs per file) on `target/release/dag-agent` from `cargo build --release --locked`; stripped size by `strip -o` a copy and `stat -c %s`. `master` from `80d8ab9` sources.

| Measurement | `master` | Branch |
|---|---|---|
| Median max RSS, 10-line file (KiB) | 6,144 | |
| Median max RSS, 10,000-line file (KiB) | 50,704 | |
| Difference (AC10 bound: 2,048 KiB) | 44,560 | |
| Stripped release binary (bytes) | 7,824,968 | |
