# Benchmarks: dag-agent vs Python

This directory measures dag-agent against two Python programs that do the same
offline work, so the README's case for Rust rests on numbers
([spec 00](../docs/specs/00-why-rust-benchmarks.md)). It is not part of the
published crate.

| Implementation | What it is |
|---|---|
| `dag-agent` | the stripped release binary |
| `minimal` | [`python/minimal/dag_minimal.py`](python/minimal/dag_minimal.py): standard library only, the equal-work comparison; runs under `python3 -I -S` |
| `idiomatic` | [`python/idiomatic/dag_idiomatic.py`](python/idiomatic/dag_idiomatic.py): a langgraph `StateGraph`, pydantic config and an `openai` client, as a Python user would ship it |

All three read `pipeline.toml` and the JSONL cache, compute the same SHA-256
cache keys and print byte-identical output for `--validate` and `--replay`.
None of them contacts a provider: a cache miss is an error. All three read the
cache file once per run (dag-agent since item 08: an index of line positions,
then one line read back per hit).

Known differences in edge cases, none of which occur in `pipeline.toml` or
`ci/baseline.jsonl`: a cache line with a lone surrogate escape such as
`"\ud800"` is skipped by dag-agent and accepted by the baselines.

## The one command

```bash
cargo build --release && python3 bench/compare.py --binary target/release/dag-agent
```

It prints a Markdown table to stdout. Options: `--runs N` (measured runs per
case, default 50, minimum 20) and `--json-out FILE` (raw numbers and every
sample). To compare two JSON results, as CI does:

```bash
python3 bench/compare.py stability bench1.json bench2.json
```

The script exits non-zero only when setup fails (a missing tool, venv creation,
`pip install`) or the output check fails: the three implementations print
different bytes, a measured run exits non-zero, or a replay changes its cache
copy. No measured
number ever fails it; `stability` always exits 0.

For the micro-benchmarks of the Rust code alone (topological sort, cache key,
full replay, cache lookups in 1,000- and 10,000-line files, and the one-time
load of a 1,000-line file), run `cargo bench`.

For the peak memory of a replay on a 10-line and a 10,000-line cache file with
4 KB responses (item 08, AC10), run
`cargo build --release --locked && python3 bench/cache_rss.py`. It writes both
files in a temporary directory, checks every replay's output against
`ci/expected.txt` and prints each median "Maximum resident set size" over
`--runs` runs (default 5) and their difference. It needs GNU `time` at
`/usr/bin/time`.

## Prerequisites

- Linux (the script reads `/proc`).
- Python 3.11 or later with the `venv` module (Debian and Ubuntu ship it
  separately as `python3-venv`) and `pip` 22.3 or later, for `pip --python`.
  CI uses Python 3.13 from `actions/setup-python`.
- GNU `time` at `/usr/bin/time` (Debian and Ubuntu: `apt install time`).
- `strip` (binutils).
- Network access the first time, to install the idiomatic baseline's pinned
  dependencies from PyPI.

## What it does

1. Builds two venvs under `target/bench/` with `python3 -m venv --without-pip`.
   `venv-minimal` stays empty. `venv-idiomatic` gets
   [`requirements.txt`](python/idiomatic/requirements.txt) installed with
   `--require-hashes` by the outer interpreter's pip, so pip itself is not
   counted. Both are reused while the interpreter and `requirements.txt` are
   unchanged.
2. Removes `FREELLMAPI_API_KEY`, `DAG_AGENT_API_KEY`, `OPENAI_API_KEY` and every
   `LANGCHAIN_*` and `LANGSMITH_*` variable from every child's environment, and
   points every run at a copy of `ci/baseline.jsonl` in `target/bench/`.
3. Output check: runs all three implementations in both modes (the minimal one
   also under `-I -S`) and compares stdout bytes with dag-agent's.
4. Measures every case: 3 discarded warm-up runs, then the measured runs.
5. Measures installed sizes and records the environment.

## What each row means

- **Start-up time (fresh process, warm file cache)**: the median wall time of
  one whole process, from launch to exit, timed with `time.perf_counter_ns`
  around the launch. The files it reads are already in the page cache after
  the warm-up runs, so this is not a cold start. For `--replay` it includes
  reading the cache and replaying all three nodes; with three small responses
  that is mostly start-up.
- **Peak RSS**: the largest resident set size over the `--replay` runs. Each
  run is launched through `/usr/bin/time -f %M -o FILE`, which writes the peak
  to its own file. It is not taken from Python's `os.wait4`: on Linux a child's
  `ru_maxrss` includes the address space it was forked from, so a measured
  `/bin/true` reported 11,136 KiB that way and 1,152 KiB through GNU time.
- **Control (`/bin/true`)**: measured the same way, it shows the method's own
  overhead in time and memory. A control peak RSS above 2 MiB is flagged as a
  broken method.
- **Installed size**: for dag-agent, the stripped release binary
  (`strip -o`, then its size in bytes). For each Python baseline, `du -sb` of its
  own files plus its venv, symlinks not followed, so the venv's link to the
  interpreter is not counted.
- **Python interpreter installation**: `du -sb` of `sys.base_prefix`, on its
  own row, since both baselines need it. With a system Python this is `/usr`,
  which counts much more than Python; the table warns when that happens.
- **Environment**: CPU model, core count, memory, OS, `rustc --version` and the
  version of the Python that ran the baselines. Numbers from different machines
  are not comparable.

## Where Rust does not help

A live run spends nearly all of its time waiting for LLM responses over the
network. Rust does not change that latency, so live runs are not measured here.

## Updating the idiomatic baseline's pins

[`requirements.in`](python/idiomatic/requirements.in) lists the direct
dependencies. Regenerate the pinned, hashed tree with pip-tools under Python
3.13, in a throwaway venv, from `bench/python/idiomatic/`:

```bash
pip-compile --generate-hashes --strip-extras --output-file=requirements.txt requirements.in
```

Then check that it installs with `--require-hashes` on Python 3.11, 3.12 and
3.13, and that `bench/compare.py` still passes its output check.
