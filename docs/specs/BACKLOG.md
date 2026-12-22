# Backlog

These are the inputs for the specs: the goal of each item and what the code shows today.
They are starting points, not decisions. Check every claim against the code before you rely on it, since the code may have changed since this was written.

The project goals: **faster, reliable, lightweight**, and every choice must hold up to the question "why Rust and not Python?"

---

## 00 — Evidence for "why Rust"

**Goal:** back the choice of Rust with reproducible numbers instead of slogans.

What the code shows today:
- `criterion` is in `[dev-dependencies]` in `Cargo.toml`, but there is no `benches/` directory.
- An informal measurement on 2 cores (not reproducible yet): a full 3-node `--replay` run took about 5 ms with 13 MB peak memory. In Python, importing `openai` alone took about 1.0 s and 52 MB, and importing `langgraph` about 0.8 s and 71 MB. These figures compare a full run with bare imports, so they are not an equal-work comparison.

To settle in the spec: an equal-work Python baseline (same TOML, same JSONL cache, same output), what to measure (cold start, replay time, peak memory, size of the installed artefact), and how results go into the README. Be honest about where Rust does not help: LLM latency is network-bound.

## 01 — Per-node input hashing

**Goal:** a diff that says what changed in a node and why.

What the code shows today:
- `ResponseCache::key` (`src/replay/mod.rs:59`) hashes node ID, input, model, preamble and `max_tokens` into one key, and adds the document hash.
- `--diff` matches entries only by that key (`src/main.rs:263`). When a prompt changes, the node appears as `removed` plus `added` instead of a diff. The README says so as well.
- Cache lines have no format version, and `ci/baseline.jsonl` is committed. Any change to the format must keep old baselines readable or migrate them.

## 02 — Configurable provider, retries and backoff

**Goal:** a run survives a 429 or 5xx error, and the endpoint can be changed without rebuilding.

What the code shows today:
- `BASE_URL` is a constant (`src/nodes/llm.rs:19`), and the API key variable `FREELLMAPI_API_KEY` is defined twice (`src/nodes/llm.rs:18`, `src/main.rs:24`).
- No retries anywhere in `src/`: one provider error fails the whole run.
- The same `budget.timeout_ms` is applied twice: by the engine (`src/engine/mod.rs:185`) and by the LLM executor (`src/nodes/llm.rs:89`). Retries inside the executor would be cut off by the engine's timer, so the spec must define a single time budget.

## 03 — Multi-provider failover

**Goal:** a node is served by the next provider when one is down.

What the code shows today:
- Depends on 02.
- The model string is part of the cache key. A response from a fallback provider must be stored under the model that was *requested*, plus a "served by" field. Otherwise a replay misses or stops being deterministic.

## 04 — Iterative plan refinement

**Goal:** `plan` repairs its own invalid output, and a person can refine an existing plan.

What the code shows today:
- `plan` validates once and gives up (`src/main.rs:185`).
- `Planner::validate` limits plans to 7 nodes (`src/planner.rs:14`).
- Every attempt must go through `ResponseCache` (Critical Rules), so a refinement can be replayed.

## 05 — Toolchain and build hygiene

**Goal:** anyone can build it the first time, and the binary is as small as possible.

What the code shows today:
- `rig 0.47.2` requires rustc 1.97.1 exactly. On 1.97.0 the build refuses to start without `--ignore-rust-version`. There is no `rust-toolchain.toml` and no `rust-version` in `Cargo.toml`.
- Dependencies use major versions (`tokio = "1"`), against the CLAUDE.md rule to pin to minor versions.
- No `[profile.release]`: the binary is 17 MB, or 14 MB after `strip`.
- CI (`.github/workflows/dag-agent.yml`) only runs the replay diff, not tests, clippy or fmt.

## 08 — Load the cache once (in-memory index)

**Goal:** `ResponseCache` reads and checks its file once, then serves lookups from a `HashMap` and updates it on `put`, so lookups no longer re-read the file.

What the code shows today:
- `ResponseCache::get` (`src/replay/mod.rs:252`) reads the whole file on every lookup, parses lines from the end until it finds the key, then runs the version probe over every earlier line (AC9 of item 01), so each lookup costs time in proportion to the file's size.
- Item 00 already named this as a risk: `get` re-reads and scans the whole file on every lookup, so replay time grows with cache size (`docs/specs/00-why-rust-benchmarks.md`, Risks).
- Item 01's benchmark table (`docs/specs/01-per-node-input-hashing.md`, Benchmarks; Decision 01.15) measured `cache_lookup_1000/last` at 163 µs before and 768 µs after the version check, and `/first` at about 1.0 ms. The TUI appends every run to one cache file, so its lookups slow down as the file grows.
- The index must keep today's rules: the last line of a key wins, a newer-format line anywhere in the file is refused (item 01, AC9), and concurrent `put`s from one layer must not interleave or be lost.

## 06 — `cargo publish` readiness

**Goal:** `cargo install dag-agent` works, and the library API is deliberate.

What the code shows today:
- Depends on 02 and 05: a hard-coded endpoint and loose dependency versions should not be published.
- `--seed` exists but nothing uses it (`src/main.rs:70`): remove it or give it a meaning before the CLI is published.
- The crate name `dag-agent` looked unclaimed on crates.io on 2026-12-18. Check again.

## 07 — WASM sandbox for tools

**Goal:** agents can call tools safely.

What the code shows today:
- Any node that declares a tool is rejected (`src/nodes/llm.rs:68`), and `max_tool_calls` (`src/config/mod.rs:65`) only sets rig's turn limit.
- wasmtime is large. It must go behind a Cargo feature that is off by default, or it breaks the "lightweight" goal.
- Tool results must be recorded and replayed, or determinism breaks.

## 09 — Stable replay timings in the benchmark

**Goal:** find, with measurements, why `bench/compare.py`'s stability check keeps flagging a timing over 10 %, before changing the script or the criterion.

What the code and CI show today:
- CI comparisons that flagged a row over 10 %:
  - item 00's first run: `minimal --replay` 14.1 %;
  - pull request #17 attempt 1: `dag-agent --validate` 10.4 %;
  - run 50651870053: `dag-agent --replay` 33.3 % (3.91 ms against 2.93 ms), while the `/bin/true` control moved 0.0 % and `dag-agent --validate` 1.8 %;
  - run 50654278135 (<https://github.com/DKDVE/dag-agent/actions/runs/50654278135>): `dag-agent --replay` 22.9 % (2.51 ms against 3.08 ms) and `minimal --replay` 15.5 % (36.87 ms against 42.60 ms), while every `--validate` row stayed within 4.4 % and the control within 0.8 %;
  - run 50723807229 (<https://github.com/DKDVE/dag-agent/actions/runs/50723807229>): `minimal --validate` 29.4 % (45.85 ms against 59.30 ms), while every other row stayed within 4.9 % and the control within 1.3 %.
- The check never fails the job (`bench/compare.py` stability form), but a flagged run cannot be used for reference numbers (item 00, Decision 00.12; item 00b, Design 1).
- CI runs `compare.py` twice in the `release` job and compares the two JSON reports (`.github/workflows/dag-agent.yml:137-139`). The relative difference is |run 1 - run 2| / the smaller median, with a fixed 10 % limit.
- The cache is copied with `shutil.copyfile` once per `compare.py` run (`bench/compare.py:290`), before the AC2 output check (`check_outputs`) and before any timed run, not before each timed replay. Timing order within one run is the control, then all three `--validate` measurements, then all three `--replay` measurements (`compare`, `MODES`), so `dag-agent --replay` is timed right after `idiomatic --validate`.
- At the end of every timed run, inside the measured window, GNU time writes peak RSS to a small file (`measure_once`, `-o rss_file`), and the script reads it back.

Hypotheses to test, not conclusions:
1. Copying the cache, and the disk writeback that follows, disturbs the timed replays that come after it.
2. A purely relative 10 % limit is fragile for processes that take a few milliseconds, where a 1 ms disturbance is already over 30 %.

Observation, not conclusion (corrected 2026-12-21): run 50723807229 flags a `--validate` row, so the earlier observation that only `--replay` rows were flagged, made from runs 50651870053 and 50654278135, no longer holds. Across the runs above, flagged rows cover both modes and both a Rust and a Python implementation (`dag-agent` and `minimal`; no listed run flags `idiomatic`). The large jumps are isolated (for example 13 ms on a 46 ms process) while the rest of the same run stays stable. `minimal --replay` is not timed right after `idiomatic --validate` (the order within a mode is `dag-agent`, `minimal`, `idiomatic`; `commands` in `bench/compare.py`), so its flag weakens the explanation that the slow measurement before `dag-agent --replay` disturbs it.

New observation, not conclusion: this pattern fits intermittent interference on the shared runner more than a cause in any one measurement. Candidate remedies for the spec to test include:
- trimmed or interquartile statistics;
- repeating the comparison and flagging only the rows that fail consistently.

New observation, not conclusion: `idiomatic` (about 1.4 s; source: CI job summaries, e.g. 1,401 ms in run 50723807229) has never been flagged, while much smaller jumps flag the short processes: 0.6 ms and 1.0 ms for `dag-agent --replay`, 5.7 ms and 13 ms for `minimal` (the runs above that list both medians). This fits interference of a roughly absolute size, which a relative-only limit penalises for short processes. An "X % or Y ms, whichever is larger" criterion is a candidate for the spec to test.

New observation, not conclusion: those four jumps grow with process length (about 1 ms or less on a process of about 3 ms, 6-13 ms on one of about 40 ms), which fits neither a purely relative nor a purely absolute limit. A single Y large enough to excuse 13 ms would hide a fourfold slowdown in `dag-agent --replay` (about 3 ms), so any absolute allowance may need to differ per row.

## 09b — Stable replay timings: the fix

**Goal:** from the data item 09 collects, decide why the stability check of `bench/compare.py` marks timings on unchanged code, and change the check only as far as that data justifies, or record that no change is justified.

Settled before this item starts (`docs/specs/09-stable-replay-timings.md`, Decisions 09.1–09.12):
- Depends on 09: its instrumentation (every sample uploaded with its start time, 90 days' retention, a `workflow_dispatch` trigger) must be merged first.
- "Ten CI runs decide the hypotheses" (Decision 09.1; confirmed in Decision 09.9: all on one commit with 09's instrumentation and today's check, after 09 is merged). "The analysis of the deciding runs (per-row statistics, sample timelines) is committed into the spec" (Decision 09.6; confirmed in Decision 09.9: this item's spec). The person starts the runs and passes their links; the artifacts expire after 90 days, so the analysis must be written before then.
- "Stability is proven by ten further runs, separate from the deciding runs, with no row flagged. The deciding runs must not be reused to validate" (Decision 09.2; confirmed in Decision 09.9: needed only when this item changes the check).
- "The 10 % rule may be replaced, but only by a rule fixed before the validation runs start, and AC6's ~0.3 ms limit for dag-agent --replay must hold" (Decision 09.3).
- The benchmark steps may take at most 3 minutes longer per CI run (Decision 09.4), measured against the median duration of the same steps over the last five `master` CI runs before item 09, from the Actions API's step timings (only successful `push` runs on `master`, the five most recent whose head commit is item 09's branch point or an ancestor of it, Decision 09.12); 09 and 09b share one 3-minute budget; "the benchmark steps" are every step that runs `bench/compare.py` or uploads its reports (Decision 09.10). Item 09's spec records how much of the budget 09 used.
- If the data supports no change, this item records the evidence and the conclusion, rewords the stability table's explanation accordingly, and closes as `Done` (Decision 09.8).

Acceptance criteria drafted in item 09's first review round and moved here (Decision 09.7), as inputs for this item's spec, not as approved text:
- Findings: a verdict (supported, refuted, not decided by the data) for each hypothesis, with run links and numbers from the artifacts.
- The change to the check cites, for each function or workflow step it changes, the finding that justifies it; a change with no supporting finding is not made.
- No row flagged on an unchanged commit across the validation runs.
- The first round's AC6, word for word: "AC6 — A real slowdown is still marked. For every row (control and all six), given two reports in which every sample of that row in the second report is 11 % slower than in the first and everything else is identical, the stability form marks that row and only that row. Given two identical reports, it marks nothing. (checked by: new tests in `tests/stable_timings.rs` that write synthetic reports to a temporary directory, run `python3 bench/compare.py stability A.json B.json`, and parse its output; skipped with a message when `python3` ≥ 3.11 is absent, as `tests/benchmarks.rs::minimal_baseline_matches_dag_agent` is)". The note that gave the 0.3 ms figure, word for word: "AC6 as drafted already narrows this: it requires an 11 % uniform slowdown to be marked in every row, so a per-row absolute allowance can be at most about 0.3 ms for `dag-agent --replay` (about 3 ms), and less for any shorter row; a larger allowance needs AC6 changed too."
- The benchmark steps stay within the time budget.
- `bench/README.md` and the stability output's header state the rule in numbers, and the output still ends with one line saying whether every timing is within it (`bench/compare.py:461`).


## 10 — Visible input truncation

**Goal:** never truncate silently: print a warning that names the node and both sizes (the document's and what was sent), and make the limit configurable per node, with the default unchanged.

What the code shows today:
- A node without inputs gets the `--input` document cut off after 8,000 characters (`MAX_DOCUMENT_CHARS`, `src/nodes/llm.rs:29`; `document_section`, `src/nodes/llm.rs:364`). The limit is a constant and counts characters, not bytes.
- The person running the pipeline gets no warning. Only the model is told, by a line `[Document truncated at 8000 chars]` at the end of the document. The README states the limit (`README.md:189`).
- Found while specifying ontoform's eval: a 12,563-byte ontology would lose about a third of its text.
- The cache key covers the hash of the whole document but not the limit or the text that was sent (`ResponseCache::key_for`, `src/replay/mod.rs:275`). If the limit could be changed and the key stayed as it is, a run with another limit would replay the answer to the old, shorter text. Nodes that keep the default must keep today's keys, so that `ci/baseline.jsonl` still replays.

To settle in the spec: whether a replay prints the warning too, and how the TUI shows it.
