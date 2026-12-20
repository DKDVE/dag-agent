"""Peak memory of a replay on a small and a large cache file (spec 08, AC10).

Usage, from the repository root (Linux only, Python 3.11+, GNU time):

    python3 bench/cache_rss.py [--binary target/release/dag-agent] [--runs 5]

Writes two cache files in a temporary directory: `cache_10.jsonl` (7 synthetic
version 1 lines with 4,096-byte responses, then the 3 lines of
`ci/baseline.jsonl`) and `cache_10000.jsonl` (9,997 synthetic lines, then the
same 3). Replays `pipeline.toml` against each `--runs` times under
`/usr/bin/time -v`, with `FREELLMAPI_API_KEY` and `DAG_AGENT_API_KEY` removed
from the environment, fails if any output differs from `ci/expected.txt`, and
prints the median "Maximum resident set size" of each file in KiB and their
difference. The files are generated, never committed.

Standard library only.
"""

import sys

if sys.version_info < (3, 11):
    sys.stderr.write("error: bench/cache_rss.py needs Python 3.11 or later\n")
    sys.exit(2)

import argparse
import json
import os
import re
import statistics
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BASELINE = ROOT / "ci" / "baseline.jsonl"
EXPECTED = ROOT / "ci" / "expected.txt"
RESPONSE_BYTES = 4096
RSS = re.compile(r"Maximum resident set size \(kbytes\): (\d+)")


def synthetic_line(i: int) -> str:
    """Returns synthetic version 1 cache line `i`, with a 4,096-byte response."""
    hash_ = lambda n: format(i * 4 + n, "064x")
    entry = {
        "version": 1,
        "key": format(i, "064x"),
        "node_id": f"node-{i}",
        "response": (f"r{i} " * RESPONSE_BYTES)[:RESPONSE_BYTES],
        "ts": "2026-01-01T00:00:00+00:00",
        "components": {
            "input_hash": hash_(1),
            "preamble_hash": hash_(2),
            "document_hash": None,
            "model": "openai:auto",
            "max_tokens": 4096,
        },
        "upstream": {f"node-{max(i - 1, 0)}": hash_(3)},
    }
    return json.dumps(entry, separators=(",", ":"))


def write_cache(path: Path, synthetic: int, baseline: list[str]) -> None:
    """Writes `synthetic` synthetic lines followed by the baseline lines."""
    baseline_keys = {json.loads(line)["key"] for line in baseline}
    with path.open("w", encoding="utf-8") as out:
        for i in range(synthetic):
            line = synthetic_line(i)
            if format(i, "064x") in baseline_keys:
                sys.exit(f"error: synthetic key {i} equals a baseline key")
            out.write(line + "\n")
        for line in baseline:
            out.write(line + "\n")


def max_rss(binary: str, cache: Path, env: dict[str, str], expected: bytes) -> int:
    """Runs one replay and returns its peak RSS in KiB."""
    result = subprocess.run(
        ["/usr/bin/time", "-v", binary, "--config", "pipeline.toml", "--replay", "--cache", str(cache)],
        cwd=ROOT,
        env=env,
        capture_output=True,
        check=False,
    )
    if result.returncode != 0:
        sys.exit(f"error: replay of {cache.name} exited {result.returncode}:\n{result.stderr.decode()}")
    if result.stdout != expected:
        sys.exit(f"error: replay of {cache.name} differs from ci/expected.txt")
    match = RSS.search(result.stderr.decode())
    if match is None:
        sys.exit("error: /usr/bin/time -v printed no maximum resident set size")
    return int(match.group(1))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", default="target/release/dag-agent")
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    binary = str((ROOT / args.binary).resolve()) if not os.path.isabs(args.binary) else args.binary

    baseline = BASELINE.read_text(encoding="utf-8").splitlines()
    expected = EXPECTED.read_bytes()
    env = {k: v for k, v in os.environ.items() if k not in ("FREELLMAPI_API_KEY", "DAG_AGENT_API_KEY")}

    medians = {}
    with tempfile.TemporaryDirectory() as tmp:
        for name, synthetic in (("cache_10.jsonl", 7), ("cache_10000.jsonl", 9997)):
            path = Path(tmp) / name
            write_cache(path, synthetic, baseline)
            samples = [max_rss(binary, path, env, expected) for _ in range(args.runs)]
            medians[name] = statistics.median(samples)
            print(f"{name}: median max RSS {medians[name]:.0f} KiB (samples {samples})")
    diff = medians["cache_10000.jsonl"] - medians["cache_10.jsonl"]
    print(f"difference: {diff:.0f} KiB (AC10 bound: 2048 KiB)")


if __name__ == "__main__":
    main()
