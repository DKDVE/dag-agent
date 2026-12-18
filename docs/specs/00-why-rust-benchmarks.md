# 00 — Evidence for "why Rust" (benchmarks)

**Status:** In review
**Backlog item:** 00 · **Depends on:** none

## What

Anyone can run one documented command and get reproducible numbers that compare dag-agent with an equal-work Python implementation: cold start, replay time, peak memory and installed size. The README shows those numbers, the machine they were measured on, and where Rust does not help (live LLM calls).

## Why

- **Problem:** the README argues for Rust with slogans ("No GC. No GIL. No surprises.", `README.md:248`) and no measurement. `criterion` is declared as a dev-dependency (`Cargo.toml:27`), but there is no `benches/` directory (checked with `ls benches` on 2026-12-18), so no benchmark exists. The figures in `docs/specs/BACKLOG.md` (about 5 ms and 13 MB for a 3-node `--replay` run; about 1.0 s and 52 MB to import `openai` in Python) were taken informally on 2 cores and compare a full run with bare imports, so they are not equal work and cannot be quoted.
- **Who hits it:** people deciding whether to adopt dag-agent; contributors asked "why not Python?".
- **Cost of not doing it:** the project's main claim is unfalsifiable, and later specs (01–07) have no baseline against which to show they did not make the binary slower or heavier.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | Measures speed; changes no runtime code path. Gives later features a regression baseline. |
| Reliable | + | Regressions in start-up, replay time or memory become visible as numbers. |
| Lightweight | 0 | Benchmarks and the Python baseline are dev-only; nothing is added to the shipped binary or `[dependencies]` (`Cargo.toml:7-23`). |

## Why Rust helps here

Specific, measurable claims this item must confirm or refute, all on work that does not touch the network:

- Cold start: a compiled binary has no interpreter start-up or module import cost. Measured as wall time of `--validate` and of a `--replay` run.
- Peak memory: no interpreter or imported library graph resident. Measured as peak RSS.
- Installed size: one binary versus a virtual environment. Measured in bytes on disk.

Where Rust does **not** help: a live run is dominated by network-bound LLM latency, which Rust does not change. The spec requires the README to say so next to the numbers.

## Non-goals

- Benchmarking live LLM calls or comparing providers.
- Optimising dag-agent; this item only measures it.
- Comparing against every Python agent framework; one equal-work baseline is enough.
- Running benchmarks in CI as a pass/fail gate (see Open questions).

## Acceptance criteria

- [ ] AC1 — `cargo bench` runs at least three criterion benchmarks offline (no network, no API key set): topological sort, cache key computation, and a full replay of the 3-node `pipeline.toml` from `ci/baseline.jsonl`. Exit code 0. (checked by: `env -u FREELLMAPI_API_KEY cargo bench --no-run && env -u FREELLMAPI_API_KEY cargo bench`)
- [ ] AC2 — An equal-work Python baseline exists: it reads the same `pipeline.toml`, the same JSONL cache, computes the same SHA-256 cache keys and prints the same final output. It has two modes, each byte-identical on stdout to dag-agent: replay, matching `dag-agent --config pipeline.toml --replay --cache ci/baseline.jsonl`; and validate, matching `dag-agent --config pipeline.toml --validate` (the layer listing written by `write_plan`, `src/main.rs:213-223`). (checked by: a comparison script that runs both implementations in both modes and `diff`s stdout; exit code 0)
- [ ] AC3 — One command produces a results table with, for both implementations: median wall time over ≥ 20 runs for cold `--validate` and for `--replay`; peak RSS in bytes; installed size in bytes (release binary vs. virtual environment with only the baseline's dependencies). It also records CPU model, core count, OS, `rustc --version` and Python version. (checked by: running the comparison script and checking the table has all 4 metrics × 2 implementations plus the environment block)
- [ ] AC4 — Two consecutive runs of the comparison script on the same machine give medians within 10 % of each other for every timing metric. (checked by: running the script twice and comparing the two tables)
- [ ] AC5 — The README contains the results table, the command that produced it, the machine description, and a sentence stating that live LLM latency is network-bound and not improved by Rust. (checked by: `grep` in `README.md` for the command and for the network-bound sentence)
- [ ] AC6 — `[dependencies]` in `Cargo.toml` is unchanged; only `[dev-dependencies]` and `[[bench]]` sections may change. `ci/baseline.jsonl` and `ci/expected.txt` are unchanged. (checked by: `git diff master -- Cargo.toml` touches no line between `[dependencies]` and the next section header; `git diff --exit-code master -- ci/` exits 0)

## Constraints from CLAUDE.md

- Determinism: all measured runs use `--replay` against the committed `ci/baseline.jsonl`, so outputs are fixed and no provider is contacted. Every node still goes through `CachedExecutor` (`src/main.rs:141-144`), so "every LLM call goes through ResponseCache" holds.
- The cache file format is read, not changed, so `ci/baseline.jsonl` keeps replaying.
- "Claims that Rust helps must be specific and measurable; LLM latency is network-bound": this item is that rule applied to the README.
- Async benchmarks must not hold a `std::sync::Mutex` across `.await`.

## Risks and catches

- `ci/baseline.jsonl` holds 3 placeholder lines (checked with `wc -l` and `head` on 2026-12-18). Replay time on 3 tiny responses mostly measures start-up, not cache throughput. A larger synthetic cache may be needed for the cache-lookup benchmark.
- `ResponseCache::get` re-reads and scans the whole file on every lookup (`src/replay/mod.rs:89-93`), so replay time grows with cache size. The benchmark will expose this; fixing it is out of scope.
- The Python baseline must reproduce `ResponseCache::key` exactly (`src/replay/mod.rs:59-82`) and the input formatting of `format_inputs` (`src/nodes/llm.rs:176-194`), or AC2 fails for reasons unrelated to speed.
- A Python baseline that imports `openai` or `langgraph` is not equal work for a replay: it pays import costs it would not need. Whether to include such imports changes the result, so it is an open question.
- Numbers from shared CI runners are noisy; AC4 is defined on one machine.
- `criterion = "0.5"` (`Cargo.toml:27`) is a major-version-0 pin and may need updating; item 05 covers version pinning.

## Open questions

1. Should the Python baseline be minimal (standard library only), or idiomatic (using `openai`/`langgraph`, as a real Python user would)? The first is fair on equal work; the second answers "what would I use instead?". Both?
2. Where does the Python baseline live: in this repo (e.g. under `benches/`), or in a separate repo so the crate stays Rust-only?
3. Which reference machine do the README numbers come from, and who re-runs them when they go stale?
4. Should benchmarks run in CI, and if so as a report only or as a gate with a threshold?
5. Is "installed size" the stripped release binary, or the size after `cargo install`? Item 05 may change the binary size, so should 00 publish numbers before or after 05?

## How

_Left empty until Status is `Approved`._
