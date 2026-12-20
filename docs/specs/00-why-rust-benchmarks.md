# 00 — Evidence for "why Rust" (benchmarks)

**Status:** Done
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

- [x] AC1 — `cargo bench` runs at least three criterion benchmarks offline (no network, no API key set): topological sort, cache key computation, and a full replay of the 3-node `pipeline.toml` from `ci/baseline.jsonl`. Exit code 0. (checked by: `env -u FREELLMAPI_API_KEY -u DAG_AGENT_API_KEY cargo bench`, exit code 0) — **Proven by:** `env -u FREELLMAPI_API_KEY -u DAG_AGENT_API_KEY cargo bench --bench core` exits 0 with `topological_sort`, `cache_key`, `replay_pipeline`, `cache_lookup_1000/last` and `cache_lookup_1000/first` (`benches/core.rs`; its `main` fails unless replay matches `ci/expected.txt`).
- [x] AC2 — Two Python baselines exist under `bench/python/`: `minimal` (standard library only; `python3 -I -S` can run it) and `idiomatic` (uses `openai` and `langgraph`). Each reads the same `pipeline.toml` and JSONL cache, computes the same SHA-256 cache keys, and has two modes, each byte-identical on stdout to dag-agent: replay, matching `dag-agent --config pipeline.toml --replay --cache ci/baseline.jsonl`; and validate, matching `dag-agent --config pipeline.toml --validate` (the layer listing written by `write_plan`, `src/main.rs:213-223`). (checked by: the comparison script runs all three implementations in both modes and `diff`s stdout; exit code 0) — **Proven by:** `tests/benchmarks.rs::minimal_baseline_matches_dag_agent` (minimal, `python3 -I -S`, both modes) and the output check of `bench/compare.py` (all three, both modes), which passed locally on Python 3.13; the idiomatic baseline also matched on 3.11.
- [x] AC3 — One command produces a results table with, for each of the three implementations (dag-agent, minimal, idiomatic), reported separately: median wall time over ≥ 20 runs of `--validate` and of `--replay`, each a fresh process with a warm file cache, reported as start-up time (fresh process, warm file cache) and not as cold start; peak RSS in bytes; installed size in bytes, as two separate figures for the Python baselines: (a) the baseline's own files plus a virtual environment created with `python3 -m venv --without-pip` holding only that baseline's dependencies, measured with `du -sb` without following symlinks, so the venv's `bin/python` link to the interpreter is not counted here (for `minimal` this is its own files and an empty venv); (b) the Python interpreter installation it runs on (the tree under `sys.base_prefix`; the CI job installs Python 3.13 with `actions/setup-python` (`python-version: "3.13"`) so that this tree holds only Python, since the system Python's `sys.base_prefix` on `ubuntu-latest` is `/usr`), measured with `du -sb` and reported on its own row. For dag-agent: the *stripped* release binary, by `stat -c %s`. It also records CPU model, core count, total memory, OS, `rustc --version` and the exact version of the Python interpreter that ran the baselines (the `actions/setup-python` one, from `python3 --version`, not the system `/usr` Python). (checked by: running the comparison script and checking the table has one column per implementation (3), rows for `--validate` median, `--replay` median, peak RSS and installed size, a separate row for the Python interpreter installation, and the environment block, whose Python version starts with `3.13`; `grep -n 'python-version' .github/workflows/*.yml` shows `3.13`) — **Proven by:** `python3.13 bench/compare.py --binary target/release/dag-agent` run locally: 3 implementation columns, the four metric rows, the interpreter row and the environment block, Python `3.13.12`; `grep -n python-version .github/workflows/dag-agent.yml` shows `"3.13"`. The CI run on the draft pull request produced the same table with Python `3.13.18` (`## Pre-05 baseline`).
- [x] AC4 — Two consecutive runs of the comparison script in the same CI job (same runner VM) give medians within 10 % of each other for every timing metric. This checks the script's method, not a performance threshold. (checked by: a CI step that runs the script twice and compares the two tables; this step's result is reported, and per Decision 00.4 does not fail the job) — **Proven by:** CI run [50451365323](https://github.com/DKDVE/dag-agent/actions/runs/50451365323) on commit `c609a82`, 50 measured runs per case (Decision 00.12): the stability table showed every timing within 10 %.
- [x] AC5 — Before item 05 is `Done`, this spec's "Pre-05 baseline" section holds one results table from the reference machine (Decision 00.3). After item 05 is `Done`, the README contains a results table from the reference machine, the command that produced it, the CPU and memory of the runner, and a sentence stating that live LLM latency is network-bound and not improved by Rust. (checked by: `grep` in this spec for the table before 05; `grep` in `README.md` for the command and for the network-bound sentence after 05) — **Proven by (first half):** the `## Pre-05 baseline` section holds the reference table from the CI run on the draft pull request. **Proven by (second half, index row 00b):** `README.md`'s `## Performance` section holds the results table, the command, the runner's CPU and memory and the network-bound sentence, from the `release` job of [CI run 50645472159, attempt 2](https://github.com/DKDVE/dag-agent/actions/runs/50645472159/attempts/2#summary-156284251182) on merge commit `78c9d34`; every figure was checked against that job summary, and the stripped-binary figure against its size step. `tests/benchmarks.rs::readme_has_reference_numbers` guards the section's parts.
- [x] AC6 — The CI workflow runs the comparison script on `ubuntu-latest` and writes the results table to the job summary (`$GITHUB_STEP_SUMMARY`). No measured number can fail the job; a setup failure (venv creation, `pip install`) or an AC2 output-check failure does (Decision 00.11). (checked by: the job summary of a CI run shows the table; the benchmark steps in `.github/workflows/` compare no number with a threshold, and `bench/compare.py` exits non-zero only on a setup or output-check failure) — **Proven by:** the job summary of the CI run on the draft pull request shows the results table and the stability table (recorded in `## Pre-05 baseline`); the benchmark steps in `.github/workflows/dag-agent.yml` compare no number with a threshold, and the stability step reported AC4 as not met without failing the job.
- [x] AC7 — `[dependencies]` in `Cargo.toml` is unchanged; only `[dev-dependencies]`, `[[bench]]` and the package's `exclude` list may change, and `cargo package --list` contains no file under `bench/`. `ci/baseline.jsonl` and `ci/expected.txt` are unchanged. (checked by: `git diff master -- Cargo.toml` touches no line between `[dependencies]` and the next section header; `cargo package --list | grep -c '^bench/'` prints `0`; `git diff --exit-code master -- ci/` exits 0) — **Proven by:** `git diff master -- Cargo.toml` adds only `exclude` and `[[bench]]`; `cargo package --list --allow-dirty | grep -c '^bench/'` prints `0`; `git diff --exit-code master -- ci/` exits 0.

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
- **00.9 Reference numbers (answered 2026-12-19):** item 00 stays at `Ready to merge` until a CI run on the pushed branch has produced the reference numbers. The person pastes that run's job summary into a later session, which records the `## Pre-05 baseline` table and ticks AC4, AC5 (first half) and AC6.
- **00.10 README numbers (answered 2026-12-19):** the README numbers (AC5, second half) are a follow-up after item 05, tracked as its own index row, "00b — README numbers (after 05)", placed after 05 with Status `Approved`, so `/next-feature` reaches it in order.
- **00.11 Setup failures (answered 2026-12-19):** setup failures (venv creation, `pip install`) fail the CI step. No measured number can fail the job; a setup or output-check failure does (AC6).
- **00.12 Default number of runs (2026-12-19):** the first CI run on the draft PR did not meet AC4: `minimal --replay` differed by 14.1 % between the two runs in one job, over the 10 % limit. The limit stays at 10 %. `bench/compare.py` now makes 50 measured runs by default instead of 20, so each median rests on more samples; `--runs` still accepts 20 as its minimum, and AC3's "≥ 20 runs" is unchanged. AC4 stays unticked until a CI run meets it.

## Open questions

1. (plan stage) Which CI job builds the stripped release binary for the comparison: reuse the binary from item 05's size-check job (05 allows one release build in CI, Decision 05.6), or build its own?
2. (plan stage) The comparison script should check for Python 3.11 or later (the minimal baseline needs `tomllib`) and give a clear message on an older local `python3`.

## Pre-05 baseline

Reference numbers for AC5 (first half; Decision 00.3), from the job summary of the CI run on the draft pull request for this item (2026-12-19), produced by `python3 bench/compare.py --binary target/release/dag-agent` with 20 measured runs, the default at the time (Decision 00.12). Not for the README until item 05 is `Done` (Decision 00.5; index row 00b). The post-05 numbers are in `README.md`, section `## Performance` (index row 00b); this table stays as the before-05 record.

| Metric | `dag-agent` | `minimal` | `idiomatic` |
| --- | ---: | ---: | ---: |
| Start-up time (fresh process, warm file cache), `--validate`, median | 2.36 ms | 36.61 ms | 1,041.52 ms |
| Start-up time (fresh process, warm file cache), `--replay`, median | 2.59 ms | 43.16 ms | 1,115.44 ms |
| Peak RSS, `--replay` (max over runs) | 7,266,304 B (6.9 MiB) | 18,968,576 B (18.1 MiB) | 96,862,208 B (92.4 MiB) |
| Installed size (dag-agent: stripped binary; Python: own files + venv) | 13,744,168 B (13.1 MiB) | 26,593 B (26.0 KiB) | 93,479,735 B (89.1 MiB) |
| Python interpreter installation (`/opt/hostedtoolcache/Python/3.13.18/x64`) | n/a | 333,399,251 B (318.0 MiB) | 333,399,251 B (318.0 MiB) |

The minimal baseline's own files are 26 KiB, but it needs a Python interpreter (318 MiB here); dag-agent needs nothing else.

Environment:

- CPU: AMD EPYC 9V74 80-Core Processor, 2 cores
- Memory: 8,316,989,440 B (7.7 GiB)
- OS: Ubuntu 26.04.1 LTS (kernel 7.0.0-1024-azure)
- Rust: rustc 1.100.1 (20ddd0171 2026-11-25)
- Python (runs the baselines): 3.13.18 (`/opt/hostedtoolcache/Python/3.13.18/x64`)

## How

### Design

**1. Criterion benchmarks (AC1).** New file `benches/core.rs`, registered in `Cargo.toml` as `[[bench]] name = "core"`, `harness = false`. It uses only the public library API (`config::Dag`, `engine::topological_sort`, `engine::execute`, `replay::{ResponseCache, CachedExecutor}`, `nodes::MockNodeExecutor`, `state::RunContext`). The inner executor behind `CachedExecutor` is `MockNodeExecutor::new(Vec::<(String, String)>::new())` (`src/nodes/mock.rs:21`), which fails every call, never `RigNodeExecutor`: a cache miss becomes an error, never a live call. The replay and lookup benchmarks work on copies of `ci/baseline.jsonl` and of the synthetic cache in a `tempfile` directory, so nothing can be appended under `ci/`. Benchmark IDs, which item 05's AC9 greps for:

| ID | What it measures |
|---|---|
| `topological_sort` | `engine::topological_sort` on the nodes of `pipeline.toml` |
| `cache_key` | `ResponseCache::key` for the `writer` node's real arguments; its input is built by hand as `"## researcher\n\n<researcher response>"`, since `format_inputs` is crate-private |
| `replay_pipeline` | a full `engine::execute` of `pipeline.toml` through `CachedExecutor` over `ci/baseline.jsonl`, on a current-thread tokio runtime built once outside the timed loop with `Builder::new_current_thread().enable_all()`, since `run_node` wraps every node in `tokio::time::timeout` (`src/engine/mod.rs:185`) and panics without the time driver |
| `cache_lookup_1000/last` and `cache_lookup_1000/first` | one `ResponseCache::get` hit on the last line (best case: `get` scans lazily from the end, `src/replay/mod.rs:90-94`) and on the first line (worst case: every line parsed) of a synthetic 1,000-line cache (Risks) |

`main` is written by hand (`fn main() -> anyhow::Result<()>`, building `Criterion::default().configure_from_args()` and ending with `final_summary()`) instead of `criterion_main!`, so fixture loading uses `?` and no `.unwrap()`/`.expect()` is needed (CLAUDE.md). Timed async work is `b.iter(|| rt.block_on(...))`, so criterion's `async_tokio` feature is not needed and `[dev-dependencies]` stays unchanged. Before timing `replay_pipeline` it runs the replay once and returns an error unless it succeeds and the output of the one node no other node consumes (`critic`), plus `"\n"`, equals `ci/expected.txt`. Inside timed closures results are passed to `criterion::black_box`, not unwrapped. Paths come from `env!("CARGO_MANIFEST_DIR")`. No `std::sync::Mutex` is used.

**2. Python baselines (AC2).** Both read the same flags as dag-agent (`--config`, `--validate`, `--replay`, `--cache`); `--input` is not supported and is a usage error (exit 2), since no measured run uses it.

- `bench/python/minimal/dag_minimal.py`: one file, standard library only (`tomllib`, `json`, `hashlib`, `argparse`), runs under `python3 -I -S`. Checks the Python version before importing `tomllib` and exits 2 with a clear message on Python older than 3.11. Known differences from serde_json, none of which occur in `ci/baseline.jsonl`: Python's `json` keeps the last of duplicate fields and accepts lone surrogate escapes, where serde_json rejects both, Python's `json` also accepts `NaN` and `Infinity`, which serde_json rejects; and serde's derived `Deserialize` accepts a four-string JSON array as an entry. The baselines reject duplicate fields and non-finite numbers, accept a four-string array, and leave lone surrogates as the one documented difference.
  - Load: `tomllib`, then the same checks as `Dag::validate` (`src/config/mod.rs`): unknown top-level keys, unknown `budget`/`tools` keys, duplicate IDs, the `openai:<name>` model rule, unknown inputs, cycles. Failure prints an error to stderr and exits 1; error texts need not match dag-agent's.
  - Order: the same layered Kahn algorithm as `engine::topological_sort` (`src/engine/mod.rs:53`), including sorting each next layer by declaration index.
  - `--validate`: prints the lines of `write_plan` (`src/main.rs:213-223`).
  - `--replay`: for each node in layer order, builds the input as `format_inputs` does (`src/nodes/llm.rs:176-194`; the fixed `NO_INPUTS_PROMPT` text for a node without inputs), computes `ResponseCache::key` (`src/replay/mod.rs:59-82`: SHA-256 of node ID, input, the full `model` string with its `openai:` prefix, preamble and the node's `budget.max_tokens` in decimal (default 4096), joined by `|`, no document), and looks it up like `ResponseCache::get`: read the file as bytes, split on `b"\n"`, decode and parse each line on its own inside `try/except ValueError`, skip lines that are not JSON objects with string `key`, `node_id`, `response` and `ts` (extra fields accepted), latest match wins. A miss exits 1 ("cache miss for node …"); it never calls a provider. Prints final outputs as `write_final_outputs` does: nodes no other node consumes, in execution (layer) order, `=== id ===` headers only when there are several, written as UTF-8 to `sys.stdout.buffer` so the locale under `-I` cannot change the bytes.
- `bench/python/idiomatic/dag_idiomatic.py` with `requirements.in` (listing only `openai` and `langgraph`) and `requirements.txt`, generated from it by pip-tools' `pip-compile --generate-hashes` under Python 3.13 (pip-tools runs in a throwaway venv and is not a project dependency). That pins the full dependency tree and records the hash of every published file of each pinned version, wheels for all platforms and Python versions included, so `pip install --require-hashes` works on the CI runner and on local machines alike, and venv size and import time do not drift between releases. The pins must install on Python 3.13 (CI) and on 3.11 or later (local runs, Open question 2). It does the same work the way a Python user would ship it: a `langgraph.graph.StateGraph` with one node function per pipeline node, a join edge (`add_edge([inputs…], node)`) for each node with inputs so it runs once after all of them, and a dict-merge reducer on the state so nodes in one superstep do not conflict, compiled once; outputs are printed in dag-agent's layer order, not completion order; each node function computes the key and reads the cache, and an `openai.OpenAI` client is constructed (with a dummy key and dag-agent's default base URL) for the miss path but never called in replay: a miss exits 1. `--validate` builds and compiles the graph (so the import and graph-building cost is paid) and prints the same layer listing, computed with the same algorithm as `minimal`, since langgraph has no layer API. The two baselines share no code, so each is self-contained.

**3. Comparison script (AC3, AC4, AC6).** `bench/compare.py`, standard library only, Linux only (reads `/proc`). All paths are resolved from `Path(__file__).resolve().parent.parent`, so it runs from any directory. It is the "one documented command": `python3 bench/compare.py --binary target/release/dag-agent`. Steps:

1. Checks Python ≥ 3.11 and exits 2 with a clear message otherwise (Open question 2).
2. Builds two venvs under `target/bench/` (already git-ignored), or reuses them if they already hold the same `requirements.txt` (so the second CI run skips `pip install`), with `python3 -m venv --without-pip`: `minimal` stays empty; `idiomatic` gets `requirements.txt` installed with the outer interpreter's pip, `python3 -m pip --python <venv>/bin/python install -r …`, so pip itself is not counted in the venv.
3. Every child process is started with an environment from which `FREELLMAPI_API_KEY`, `DAG_AGENT_API_KEY`, `OPENAI_API_KEY` and every `LANGCHAIN_*`/`LANGSMITH_*` variable are removed, and every run uses a copy of `ci/baseline.jsonl` in `target/bench/`, so a cache miss cannot go live, send tracing data, or append to `ci/`.
4. Output check (AC2): runs dag-agent, `minimal` (also once under `-I -S`) and `idiomatic` in both modes on `pipeline.toml` and `ci/baseline.jsonl`, and compares stdout bytes. Any difference prints a unified diff and exits 1. Only this check and setup failures (venv creation, `pip install`) give a non-zero exit; no measured number ever does (AC6, Decision 00.11).
5. Timing and memory: for each implementation and mode, 3 discarded warm-up runs, then `--runs` measured runs (default 50, minimum 20; Decision 00.12). Each run is a fresh process launched through GNU time, `/usr/bin/time -f %M -o <file> <command>`, so the figure is read from its own file and never mixed with the child's stderr; wall time is `time.perf_counter_ns` around the whole launch, and peak RSS is GNU time's `%M` (KiB × 1024 = bytes). Peak RSS is not taken from Python's `os.wait4`: on Linux a child's `ru_maxrss` includes the pre-exec address space copied from the parent, and a measured `/bin/true` reported 11,136 KiB that way against 1,152 KiB through GNU time (checked 2026-12-19). A control row measures `/bin/true` the same way, showing the launch overhead in both time and memory; a control peak RSS above 2 MiB is flagged in the table as a broken method. Timed command lines, shown in the table: `target/bench/dag-agent <args>`, `target/bench/venv-minimal/bin/python -I bench/python/minimal/dag_minimal.py <args>` and `target/bench/venv-idiomatic/bin/python -I bench/python/idiomatic/dag_idiomatic.py <args>`; `site` is not skipped for either Python baseline, so their start-up costs compare fairly. Reported: median wall time per mode, labelled "start-up time (fresh process, warm file cache)", and the maximum peak RSS over the `--replay` runs.
6. Sizes: dag-agent is a stripped copy of `--binary` (`strip -o` into `target/bench/`, then `os.stat().st_size`; after item 05, `strip = true` makes this a no-op copy). For each Python baseline: (a) `du -sb` of its own files plus its venv, symlinks not followed; (b) `du -sb` of `sys.base_prefix`, on its own row, with a warning in the table when that is `/usr` (a system Python, which over-counts).
7. Environment block: CPU model (`/proc/cpuinfo`), `os.cpu_count()`, `MemTotal` (`/proc/meminfo`), OS (`/etc/os-release` `PRETTY_NAME` and `platform.release()`), `rustc --version`, and `platform.python_version()` plus `sys.base_prefix` of the interpreter running the baselines.
8. Writes the table as Markdown to stdout and, with `--json-out FILE`, the raw numbers as JSON.

A second mode, `python3 bench/compare.py stability A.json B.json`, prints for every timing metric the two medians and their relative difference, marks those over 10 % (AC4), and always exits 0 (Decision 00.4).

**4. CI (AC3, AC4, AC6; Open question 1).** The existing `replay` job in `.github/workflows/dag-agent.yml` already builds `--release` for its replay diff. The new steps go in that same job and reuse its `target/release/dag-agent`, so this item adds no second release build. When item 05 adds its size-check job, its plan moves these steps there or keeps a single release build some other way (05's Open question 1). New steps, after the replay diff:

```yaml
- uses: actions/setup-python@v5
  with:
    python-version: "3.13"
- run: test -x /usr/bin/time || (sudo apt-get update && sudo apt-get install -y time)
- run: python3 bench/compare.py --binary target/release/dag-agent --json-out bench1.json > bench1.md
- run: python3 bench/compare.py --binary target/release/dag-agent --json-out bench2.json > bench2.md
- run: python3 bench/compare.py stability bench1.json bench2.json > stability.md
- if: always()
  run: for f in bench1.md stability.md; do [ -f "$f" ] && cat "$f"; done >> "$GITHUB_STEP_SUMMARY"
```

No step compares a number with a threshold.

**5. Documentation.** `bench/README.md` gives the one command, its prerequisites (Linux; Python ≥ 3.11 with the `venv` module, which Debian and Ubuntu ship separately as `python3-venv`; `pip` 22.3 or later for `pip --python`; GNU `time` at `/usr/bin/time`; `strip`; a release build), how memory is measured and why (step 5), and what each row means, including that start-up time is a fresh process with a warm file cache, not a cold start. The README results table (AC5, second half) waits for item 05 (Decision 00.5); index row 00b, Decision 00.10.

### Files touched

- `Cargo.toml`: `[[bench]] name = "core"`, `harness = false`; `exclude = ["/bench/"]` under `[package]`, anchored to the package root. `[dependencies]` and `[dev-dependencies]` unchanged (`criterion` 0.5, `tempfile` and `anyhow` already available).
- New: `benches/core.rs`, `bench/README.md`, `bench/compare.py`, `bench/python/minimal/dag_minimal.py`, `bench/python/idiomatic/dag_idiomatic.py`, `bench/python/idiomatic/requirements.in`, `bench/python/idiomatic/requirements.txt`, `tests/benchmarks.rs`.
- `.github/workflows/dag-agent.yml`: the steps above.
- This spec: a new `## Pre-05 baseline` section (AC5).
- Not touched: `src/`, `ci/baseline.jsonl`, `ci/expected.txt`. No public API change.

### Test plan

| AC | Check |
|---|---|
| AC1 | `env -u FREELLMAPI_API_KEY -u DAG_AGENT_API_KEY cargo bench` (AC1's exact command) exits 0 and lists the benchmark IDs above; the pre-check in `main` fails the run if replay would miss the cache. |
| AC2 | `bench/compare.py` output check (step 4), run in CI; plus `tests/benchmarks.rs::minimal_baseline_matches_dag_agent`, an integration test that runs `python3 -I -S bench/python/minimal/dag_minimal.py` in both modes and checks that both exit with code 0 and that their stdout is identical, against `env!("CARGO_BIN_EXE_dag-agent")`. Paths are absolute, from `env!("CARGO_MANIFEST_DIR")`. It copies `ci/baseline.jsonl` into a `tempfile` directory and points both implementations at the copy, and runs dag-agent with `.env_remove("FREELLMAPI_API_KEY")` and `.env_remove("DAG_AGENT_API_KEY")`, as `tests/cli.rs:14` does. When no `python3` ≥ 3.11 is on `PATH` it prints `SKIPPED: minimal_baseline_matches_dag_agent needs python3 >= 3.11` to stderr and returns, so `cargo test` keeps working without Python; the CI comparison step always runs the full check. The idiomatic baseline needs its venv and is checked by `compare.py` only. |
| AC3 | Run `compare.py` locally and in CI; check the table has 3 columns, the four metric rows, the interpreter row and the environment block; CI's block shows Python `3.13.x`; `grep -n 'python-version' .github/workflows/*.yml` shows `3.13`. |
| AC4 | The two CI runs and the `stability` output in the job summary. |
| AC5 | `grep` for the `## Pre-05 baseline` table in this spec. |
| AC6 | The job summary of a CI run; the workflow diff contains no threshold. |
| AC7 | `git diff master -- Cargo.toml` (no line between `[dependencies]` and the next header changes), `cargo package --list --allow-dirty \| grep -c '^bench/'` prints `0`, `git diff --exit-code master -- ci/`. |

No proptest is added: this item changes no algorithm, and the topological-sort invariants already have proptests in `src/engine/mod.rs`.

### Cache format and determinism

The cache format is only read. Every measured dag-agent run is `--replay` over a copy of the committed `ci/baseline.jsonl`, through `CachedExecutor`, so outputs are fixed and no provider is contacted. Four guards keep a cache miss from going live or writing to `ci/`: the benches put `MockNodeExecutor` (which fails every call) behind `CachedExecutor`; `compare.py` removes every API-key and tracing variable from its children's environment; `tests/benchmarks.rs` removes both API-key variables and uses a copy; and all of them work on copies, never on `ci/baseline.jsonl` itself. The Python baselines exit 1 on a miss. `ci/baseline.jsonl` and `ci/expected.txt` are unchanged. Later items change what this item mirrors: item 01 makes `ResponseCache::get` return `Result` (Decision 01.12), so `benches/core.rs` needs a small update, and adds the format-version check, which both Python baselines must copy to stay equal work; item 07 adds tools to the key, which they must also follow. AC2's output check catches a baseline that falls behind.

### Size and build time

No dependency is added to `[dependencies]`, so the shipped binary is unchanged. `criterion` is already a dev-dependency that `cargo test` compiles today, so this item adds no new compile cost to `cargo test`; `cargo clippy --all-targets` in `/verify` now also compiles `benches/core.rs`. CI time grows by the Python setup and `pip install` (about 30 s) plus two comparison runs: about 3 implementations × 2 modes × 53 runs each (3 warm-up and the default 50, Decision 00.12), dominated by the idiomatic baseline's imports at roughly 1.25 s per run, so about 2.5 minutes per run and 5 minutes for both.

### Steps (one commit each)

1. `Cargo.toml` `[[bench]]` and `exclude`; `benches/core.rs` with the four benchmarks. Check: `cargo bench --bench core`, `cargo clippy --all-targets -- -D warnings`. (AC1, AC7)
2. `bench/python/minimal/dag_minimal.py` and `tests/benchmarks.rs`; the test first, failing until the script exists. (AC2)
3. `bench/python/idiomatic/` with `requirements.in` and the hashed `requirements.txt`. Check: install it with `--require-hashes` in scratch venvs on Python 3.13, 3.12 and 3.11; if 3.11 or 3.12 misses a dependency because pip-compile resolved markers for 3.13 only, recompile under 3.11 and recheck all three. Then run `dag_idiomatic.py` in both modes and `diff` against dag-agent. (AC2)
4. `bench/compare.py` and `bench/README.md`; run it locally against a release build. (AC2, AC3, AC4)
5. CI steps in `.github/workflows/dag-agent.yml`. (AC3, AC4, AC6)
6. `/verify`, rust-reviewer, tick AC1, AC2, AC3 and AC7, set `Ready to merge`. AC4, AC5 (first half) and AC6 wait for a CI run on the pushed branch (Decision 00.9).

### Settled by the person (2026-12-19)

- **Reference numbers (Decision 00.9).** The reference machine is an `ubuntu-latest` runner (Decision 00.3) and Claude never pushes, so at `Ready to merge` AC4, AC5 (first half) and AC6 stay unchecked. Item 00 stays at `Ready to merge` until the person has pushed the branch and pastes a CI run's job summary into a later session; that session adds the `## Pre-05 baseline` section with the table, ticks AC4, AC5 (first half) and AC6, and commits.
- **Setup failures (Decision 00.11).** `bench/compare.py` exits non-zero on a setup failure (venv creation, `pip install`) or an AC2 output-check failure, and on nothing else; AC6 is worded to match.
- **README numbers (Decision 00.10).** AC5's second half is not part of this build. It is index row 00b, after item 05, and re-runs `compare.py` on the reference machine once 05 is `Done`.

### 00b — README numbers (plan)

**Status (index row 00b):** Ready to merge. The `**Status:**` line at the top of this spec belongs to item 00, which is `Done`, and does not change. Row 00b's status lives in the index of `docs/specs/README.md` (Decision 00.10) and is repeated here.

Scope: AC5, second half only. After item 05 is `Done` (met, and item 08 is `Done` too), `README.md` gets a results table from the reference machine, the command that produced it, the CPU and memory of the runner, and a sentence stating that live LLM latency is network-bound and not improved by Rust. No code in `src/`, no new dependency, no CI change.

#### Design

**1. Where the numbers come from.** The reference machine is the `ubuntu-latest` runner of the `release` job in `.github/workflows/dag-agent.yml` (Decision 00.3), which already runs `python3 bench/compare.py --binary target/release/dag-agent` twice and writes the first table and the stability table to the job summary (lines 68-78). CI runs only `on: pull_request` (line 3) and Claude never pushes, so, as for the pre-05 baseline (Decision 00.9), the numbers reach the session from the person. The job summary holds no commit or run link, so the person pastes three things: the `release` job's summary, the run's URL, and the commit the job built. A `pull_request` run checks out `refs/pull/N/merge`, not the pull request's head, so the commit that counts is that merge commit, the SHA printed by the run's `actions/checkout` step ("HEAD is now at …"); if it is not in the local repository, `git fetch origin pull/N/merge` (a read, not a push) brings it. The paste is usable only if all of these hold, and the build checks each one before writing anything:

- the merge commit has the same `src/`, `Cargo.toml`, `Cargo.lock`, `pipeline.toml`, `ci/` and `bench/` as the branch: `git diff --exit-code <merge commit> HEAD -- src Cargo.toml Cargo.lock pipeline.toml ci bench` exits 0. A run on pull request #17's final head or on this item's own draft pull request can qualify, since the README change is not measured; the diff decides;
- the summary holds the results table, the environment block and the stability table, and the stability table marks no timing metric over 10 % (AC4's method held on that run). If one is over, the build stops and asks for another run, as Decision 00.12 did;
- the stripped-binary row of the table equals the `stripped release binary: N bytes` line of the same job's size step (item 05, AC4), so the figure is the post-05 binary (about 7.8 MB, item 05's Measurements), not the 13.7 MB pre-05 one.

If the summary, the run URL or the merge commit has not been pasted into the session when the build starts, the build stops at `Plan approved` (it does not set `In progress`) and asks the person for all three, naming the three checks.

**2. README section.** A new `## Performance` section in `README.md`, between `### Key Design Decisions` and `## CI Integration`, holds:

- one sentence saying what is compared: dag-agent against two Python programs that do the same offline work, a standard-library-only one and a langgraph/openai one, with a link to `bench/README.md`;
- the results table copied from the job summary with no figure changed, in the form of `## Pre-05 baseline` above: the four metric rows and the interpreter row, three implementation columns, bytes with the MiB figure in brackets. The `/bin/true` control line and compare.py's explanatory sentence are left out of the README (they check the method, and `bench/README.md` explains them);
- the command, in a `bash` block: `cargo build --release && python3 bench/compare.py --binary target/release/dag-agent` (the one command of `bench/README.md`);
- the runner: CPU model and core count, total memory, OS, `rustc --version` and Python version, copied from the environment block, plus the date, the commit and a link to the CI run;
- a sentence on what the numbers mean: start-up time is a fresh process with a warm file cache, not a cold start, and the minimal baseline's few KiB of files need a Python interpreter (the interpreter row), while dag-agent needs nothing else;
- the network-bound sentence, worded: "A live run is dominated by network-bound LLM latency, which Rust does not change; these numbers cover only the work around the calls: start-up, replay, memory and size."

The footer slogan ("No GC. No GIL. No surprises.", `README.md:339`) stays: AC5 does not ask for it to go. The README's `## CI Integration` example, which no longer matches the workflow's job names, is also left alone; it is outside AC5.

**3. Spec.** In this spec, AC5's "Proven by" gains the second half (the README section, with the run link), and a sentence under `## Pre-05 baseline` points to the README section for the post-05 numbers. The pre-05 table stays as it is, as the "before 05" record.

#### Files touched

- `README.md`: the new `## Performance` section.
- `tests/benchmarks.rs`: one new test (Test plan), and a line in its `//!` module doc naming the README check.
- This spec: this subsection, AC5's "Proven by", the pointer under `## Pre-05 baseline`, and a `#### Measurements` block (Size and build time).
- `docs/specs/README.md`: row 00b's status.
- Not touched: `src/`, `Cargo.toml`, `Cargo.lock`, `bench/`, `.github/`, `ci/baseline.jsonl`, `ci/expected.txt`. No public API change.

#### Test plan

| AC | Check |
|---|---|
| AC5 (second half) | New test `tests/benchmarks.rs::readme_has_reference_numbers`, written first and failing until the section exists. It reads `README.md` from `env!("CARGO_MANIFEST_DIR")`, takes the text from the `## Performance` heading up to the next line starting `## ` (or the end), and asserts that this section contains: the command `python3 bench/compare.py --binary target/release/dag-agent`; a table row starting `\| Start-up time (fresh process, warm file cache), \`--replay\`` whose three other cells each match `^[0-9][0-9,.]* ms$` after trimming; lines starting `- CPU:` and `- Memory:`; and one line containing both `network-bound` and `Rust does not change`. Plain `#[test]`: it does no async work. This guards the section against a later edit dropping a required part; it cannot check that the figures are the reference machine's, which is the build's check against the pasted summary (Design 1). |
| AC5 (second half), figures | During the build: every figure in the README table equals the pasted job summary's; the stripped-binary figure equals the size step's line. Recorded in AC5's "Proven by" with the run link. |

No proptest: no algorithm changes.

#### Cache format and determinism

Nothing that reads or writes the cache changes. `ci/baseline.jsonl` and `ci/expected.txt` are unchanged, so every old baseline replays as before; the CI replay diff and the AC2 output check of `bench/compare.py` still run on every pull request.

#### Size and build time

No dependency and no code in the binary changes, so the shipped binary should not change. Per CLAUDE.md it is measured, not assumed: in step 1 (before) and step 3 (after), on the same machine, `cargo build --release --locked`, then `T=$(mktemp) && strip -o "$T" target/release/dag-agent && stat -c %s "$T"`; both numbers, the commit and `rustc --version` go in a `#### Measurements` block under this subsection. `cargo test` compiles one more test function in an existing test file.

#### Steps (one commit each)

1. Check the pasted job summary against Design 1. If it fails a check or is missing, stop and ask the person (status stays `Plan approved`). Otherwise `git switch -c feat/00b-readme-numbers` from `master` once this plan's branch (`docs/00b-plan`) is merged there, or from `docs/00b-plan` if it is not, set row 00b to `In progress` here and in the index, and measure the stripped binary (Size and build time). Commit `docs(specs): start item 00b`.
2. Add `tests/benchmarks.rs::readme_has_reference_numbers`; run it and see it fail; add the `## Performance` section to `README.md`; run it and see it pass. Commit `docs(readme): add reference benchmark numbers`.
3. Measure the stripped binary again; record both numbers. Update AC5's "Proven by" and the pointer under `## Pre-05 baseline`. Commit `docs(specs): record item 00b numbers`.
4. `/verify`, rust-reviewer on `git diff master...HEAD` (or `git diff docs/00b-plan...HEAD` if step 1 branched from the unmerged plan branch); set row 00b to `Ready to merge` here and in the index. Commit `docs(specs): item 00b ready to merge`.

#### Measurements

Stripped release binary, `cargo build --release --locked` then `strip -o`, on the same local machine (WSL2, Linux 6.6.87.2), `rustc 1.100.1 (20ddd0171 2026-11-25)`:

- Before (commit `5ff3eff`, `master`): 7,839,208 B.
- After (commit `f8075e5`, README section and test added): 7,839,208 B. No change, as expected: neither `src/` nor `Cargo.*` changed.

Reference run used for the README (Design 1): <https://github.com/DKDVE/dag-agent/actions/runs/50645472159/attempts/2#summary-156284251182>, `release` job of pull request #17, merge commit `78c9d34` (fa6a29e into fc3c440). The commit was no longer fetchable (`pull/17/merge` is gone after the merge), so the check used its tree: GitHub's API gives tree `e842de5` for `78c9d34`, the same tree as `git merge-tree --write-tree fc3c440 fa6a29e` and as `c35a99d` on `master`; `git diff --exit-code e842de5 HEAD -- src Cargo.toml Cargo.lock pipeline.toml ci bench` exits 0. Stability table: largest difference 3.2 %, all within 10 %. Stripped-binary row 7,840,736 B equals the size step's `stripped release binary: 7840736 bytes`.
