# 00 — Evidence for "why Rust" (benchmarks)

**Status:** In review
**Backlog item:** 00 · **Depends on:** none for the benchmarks; 05 for the README numbers (Decision 00.5)

## What

Anyone can run one documented command and get reproducible numbers that compare dag-agent with two Python implementations: a standard-library-only one that does equal work, and an idiomatic one using `openai` and `langgraph`, as a Python user would ship it. The numbers cover start-up time (fresh process, warm file cache), replay time, peak memory and installed size. CI publishes them on every run as a report, and the README shows them with the machine they were measured on and a note on where Rust does not help (live LLM calls).

## Why

- **Problem:** the README argues for Rust with slogans ("No GC. No GIL. No surprises.", `README.md:248`) and no measurement. `criterion` is declared as a dev-dependency (`Cargo.toml:27`), but there is no `benches/` directory (checked with `ls benches` on 2026-12-18), so no benchmark exists. The figures in `docs/specs/BACKLOG.md` (about 5 ms and 13 MB for a 3-node `--replay` run; about 1.0 s and 52 MB to import `openai` in Python) were taken informally on 2 cores and compare a full run with bare imports, so they are not equal work and cannot be quoted.
- **Who hits it:** people deciding whether to adopt dag-agent; contributors asked "why not Python?".
- **Cost of not doing it:** the project's main claim is unfalsifiable, and later specs (01–07) have no baseline against which to show they did not make the binary slower or heavier.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | Measures speed; changes no runtime code path. Gives later features a regression baseline. |
| Reliable | + | Regressions in start-up, replay time, memory or size become visible as numbers in every CI run's job summary (AC6). |
| Lightweight | 0 | Benchmarks and both Python baselines are dev-only: nothing is added to the shipped binary or `[dependencies]` (`Cargo.toml:7-23`), and `bench/python/` is excluded from the published crate (AC7). The extra CI job costs CI time, not user weight. |

## Why Rust helps here

Specific, measurable claims this item must confirm or refute, all on work that does not touch the network:

- Start-up time (fresh process, warm file cache): a compiled binary has no interpreter start-up or module import cost. Measured as wall time of `--validate` and of a `--replay` run.
- Peak memory: no interpreter or imported library graph resident. Measured as peak RSS.
- Installed size: one stripped binary versus a virtual environment. Measured in bytes on disk.

Where Rust does **not** help: a live run is dominated by network-bound LLM latency, which Rust does not change. The spec requires the README to say so next to the numbers.

## Non-goals

- Benchmarking live LLM calls or comparing providers.
- Optimising dag-agent; this item only measures it.
- Comparing against every Python agent framework; the two baselines in Decision 00.1 are enough.
- Failing CI on benchmark numbers (Decision 00.4).

## Acceptance criteria

- [ ] AC1 — `cargo bench` runs at least three criterion benchmarks offline (no network, no API key set): topological sort, cache key computation, and a full replay of the 3-node `pipeline.toml` from `ci/baseline.jsonl`. Exit code 0. (checked by: `env -u FREELLMAPI_API_KEY -u DAG_AGENT_API_KEY cargo bench`, exit code 0)
- [ ] AC2 — Two Python baselines exist under `bench/python/`: `minimal` (standard library only; `python3 -I -S` can run it) and `idiomatic` (uses `openai` and `langgraph`). Each reads the same `pipeline.toml` and JSONL cache, computes the same SHA-256 cache keys, and has two modes, each byte-identical on stdout to dag-agent: replay, matching `dag-agent --config pipeline.toml --replay --cache ci/baseline.jsonl`; and validate, matching `dag-agent --config pipeline.toml --validate` (the layer listing written by `write_plan`, `src/main.rs:213-223`). (checked by: the comparison script runs all three implementations in both modes and `diff`s stdout; exit code 0)
- [ ] AC3 — One command produces a results table with, for each of the three implementations (dag-agent, minimal, idiomatic), reported separately: median wall time over ≥ 20 runs of `--validate` and of `--replay`, each a fresh process with a warm file cache, reported as start-up time (fresh process, warm file cache) and not as cold start; peak RSS in bytes; installed size in bytes, as two separate figures for the Python baselines: (a) the baseline's own files plus a virtual environment created with `python3 -m venv --without-pip` holding only that baseline's dependencies, measured with `du -sb` without following symlinks, so the venv's `bin/python` link to the interpreter is not counted here (for `minimal` this is its own files and an empty venv); (b) the Python interpreter installation it runs on (the tree under `sys.base_prefix`; the CI job installs Python 3.13 with `actions/setup-python` (`python-version: "3.13"`) so that this tree holds only Python, since the system Python's `sys.base_prefix` on `ubuntu-latest` is `/usr`), measured with `du -sb` and reported on its own row. For dag-agent: the *stripped* release binary, by `stat -c %s`. It also records CPU model, core count, total memory, OS, `rustc --version` and the exact version of the Python interpreter that ran the baselines (the `actions/setup-python` one, from `python3 --version`, not the system `/usr` Python). (checked by: running the comparison script and checking the table has one column per implementation (3), rows for `--validate` median, `--replay` median, peak RSS and installed size, a separate row for the Python interpreter installation, and the environment block, whose Python version starts with `3.13`; `grep -n 'python-version' .github/workflows/*.yml` shows `3.13`)
- [ ] AC4 — Two consecutive runs of the comparison script in the same CI job (same runner VM) give medians within 10 % of each other for every timing metric. This checks the script's method, not a performance threshold. (checked by: a CI step that runs the script twice and compares the two tables; this step's result is reported, and per Decision 00.4 does not fail the job)
- [ ] AC5 — Before item 05 is `Done`, this spec's "Pre-05 baseline" section holds one results table from the reference machine (Decision 00.3). After item 05 is `Done`, the README contains a results table from the reference machine, the command that produced it, the CPU and memory of the runner, and a sentence stating that live LLM latency is network-bound and not improved by Rust. (checked by: `grep` in this spec for the table before 05; `grep` in `README.md` for the command and for the network-bound sentence after 05)
- [ ] AC6 — The CI workflow runs the comparison script on `ubuntu-latest` and writes the results table to the job summary (`$GITHUB_STEP_SUMMARY`). The job's exit status does not depend on any number in the table. (checked by: the job summary of a CI run shows the table; the benchmark step in `.github/workflows/` compares no number with a threshold and its exit code is that of the comparison script's AC2 output check only)
- [ ] AC7 — `[dependencies]` in `Cargo.toml` is unchanged; only `[dev-dependencies]`, `[[bench]]` and the package's `exclude` list may change, and `cargo package --list` contains no file under `bench/`. `ci/baseline.jsonl` and `ci/expected.txt` are unchanged. (checked by: `git diff master -- Cargo.toml` touches no line between `[dependencies]` and the next section header; `cargo package --list | grep -c '^bench/'` prints `0`; `git diff --exit-code master -- ci/` exits 0)

## Constraints from CLAUDE.md

- Determinism: all measured runs use `--replay` against the committed `ci/baseline.jsonl`, so outputs are fixed and no provider is contacted. Every node still goes through `CachedExecutor` (`src/main.rs:141-144`), so "every LLM call goes through ResponseCache" holds.
- The cache file format is read, not changed, so `ci/baseline.jsonl` keeps replaying.
- "Claims that Rust helps must be specific and measurable; LLM latency is network-bound": this item is that rule applied to the README.
- Async benchmarks must not hold a `std::sync::Mutex` across `.await`.

## Risks and catches

- `ci/baseline.jsonl` holds 3 placeholder lines (checked with `wc -l` and `head` on 2026-12-18). Replay time on 3 tiny responses mostly measures start-up, not cache throughput. A larger synthetic cache may be needed for the cache-lookup benchmark.
- `ResponseCache::get` re-reads and scans the whole file on every lookup (`src/replay/mod.rs:89-93`), so replay time grows with cache size. The benchmark will expose this; fixing it is out of scope.
- Both Python baselines must reproduce `ResponseCache::key` exactly (`src/replay/mod.rs:59-82`) and the input formatting of `format_inputs` (`src/nodes/llm.rs:176-194`), or AC2 fails for reasons unrelated to speed.
- The idiomatic baseline pays import costs a replay does not need. That is intended (Decision 00.1): it answers "what would I ship instead?", and the table reports it separately from the equal-work `minimal` baseline so the two are not mixed up.
- Shared GitHub runners are noisy and their hardware changes between runs. That is why CI only reports (Decision 00.4), why the CPU and memory are recorded with each table (Decision 00.3), and why AC4 compares two runs inside one job rather than across jobs.
- Item 01 adds a format-version field to cache lines and item 02 renames the API key variable. Both Python baselines must still read `ci/baseline.jsonl` (old format) and must not need the key, so neither change should break them; AC2 detects it if one does.
- `criterion = "0.5"` (`Cargo.toml:27`) is a major-version-0 pin and may need updating; item 05 covers version pinning.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **00.1 Python baseline:** both. A standard-library-only version is the equal-work comparison; an idiomatic `openai`/`langgraph` version shows what people ship. Their results are reported separately.
- **00.2 Location:** this repo, under `bench/python/`, excluded from the published crate.
- **00.3 Reference machine:** a GitHub Actions `ubuntu-latest` runner. Its CPU and memory are recorded with the results. The numbers are re-run at each release.
- **00.4 CI:** CI reports the numbers as a job summary and never fails on them; shared runners are too noisy for a gate.
- **00.5 Installed size and timing:** installed size is the stripped release binary. Numbers go into the README only after item 05 is done; before then they are recorded in this spec as a pre-05 baseline.
- **00.6 Python installed size (accepted reading, 2026-12-18):** the baseline's files plus a `--without-pip` venv of its dependencies, measured with `du -sb` (originally written with `--dereference`; changed so the interpreter, which the venv links to, is not counted twice); the Python interpreter installation is reported on its own row (AC3).
- **00.7 Corrected size measurement (accepted 2026-12-18):** the venv is measured with `du -sb` without following symlinks, and CI installs Python with `actions/setup-python` so the interpreter row measures only Python (AC3).
- **00.8 Start-up time and Python version (review finding, 2026-12-18):** "cold start" is renamed "start-up time (fresh process, warm file cache)" everywhere, since the median of 20 runs does not measure a cold disk cache. CI pins Python 3.13 in `actions/setup-python`, and the results record the version; the minimal baseline needs `tomllib`, Python 3.11 or later.

## Open questions

1. (plan stage) Which CI job builds the stripped release binary for the comparison: reuse the binary from item 05's size-check job (05 allows one release build in CI, Decision 05.6), or build its own?
2. (plan stage) The comparison script should check for Python 3.11 or later (the minimal baseline needs `tomllib`) and give a clear message on an older local `python3`.

## How

_Left empty until Status is `Approved`._
