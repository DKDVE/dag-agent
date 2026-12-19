"""Compares dag-agent with its two Python baselines (spec 00, AC2-AC4, AC6).

Usage, from any directory (Linux only, Python 3.11+):

    python3 bench/compare.py --binary target/release/dag-agent [--runs N] [--json-out FILE]
    python3 bench/compare.py stability A.json B.json

The first form checks that all three implementations print the same bytes,
then measures start-up time (fresh process, warm file cache), peak RSS and
installed size, and writes a Markdown table to stdout. It exits non-zero only
when setup fails (venv creation, `pip install`, a missing tool) or the output
check fails: outputs differ, a measured run exits non-zero, or a replay changes
its cache copy. No measured number ever fails it. The second form compares the timing
medians of two JSON results and always exits 0.

Standard library only. See bench/README.md.
"""

import sys

if sys.version_info < (3, 11):
    sys.stderr.write(
        "error: bench/compare.py needs Python 3.11 or later (the minimal baseline "
        "uses tomllib); this is Python %d.%d\n" % sys.version_info[:2]
    )
    sys.exit(2)

import argparse
import difflib
import hashlib
import json
import os
import platform
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORK = ROOT / "target" / "bench"
PIPELINE = ROOT / "pipeline.toml"
BASELINE = ROOT / "ci" / "baseline.jsonl"
MINIMAL_DIR = ROOT / "bench" / "python" / "minimal"
IDIOMATIC_DIR = ROOT / "bench" / "python" / "idiomatic"
REQUIREMENTS = IDIOMATIC_DIR / "requirements.txt"
GNU_TIME = "/usr/bin/time"

WARMUP_RUNS = 3
MIN_RUNS = 20
# 50 rather than 20: with 20, one CI run missed AC4 (Decision 00.12).
DEFAULT_RUNS = 50
STABILITY_LIMIT = 0.10
CONTROL_RSS_LIMIT = 2 * 1024 * 1024
IMPLEMENTATIONS = ("dag-agent", "minimal", "idiomatic")
MODES = ("validate", "replay")
# Removed from every child's environment, so no run can go live or send traces.
SECRET_VARS = ("FREELLMAPI_API_KEY", "DAG_AGENT_API_KEY", "OPENAI_API_KEY")
SECRET_PREFIXES = ("LANGCHAIN_", "LANGSMITH_")


class SetupError(Exception):
    """Something the measurement needs could not be prepared."""


class OutputMismatch(Exception):
    """An implementation failed or printed different bytes (AC2)."""


def rel(path: Path) -> str:
    try:
        return str(path.relative_to(ROOT))
    except ValueError:
        return str(path)


def child_env() -> dict:
    return {
        name: value
        for name, value in os.environ.items()
        if name not in SECRET_VARS and not name.startswith(SECRET_PREFIXES)
    }


def run_setup(command: list, what: str) -> None:
    result = subprocess.run(command, cwd=ROOT, env=child_env(), capture_output=True, text=True)
    if result.returncode != 0:
        raise SetupError(f"{what} failed ({' '.join(command)}):\n{result.stderr.strip()}")


# --- Setup -------------------------------------------------------------------


def make_venv(name: str, requirements: Path | None) -> Path:
    """Creates target/bench/venv-<name>, or reuses it if nothing changed."""
    venv = WORK / f"venv-{name}"
    stamp = WORK / f"venv-{name}.stamp"
    fingerprint = hashlib.sha256(sys.version.encode() + str(sys.base_prefix).encode())
    if requirements is not None:
        fingerprint.update(requirements.read_bytes())
    fingerprint = fingerprint.hexdigest()
    python = venv / "bin" / "python"
    if python.exists() and stamp.exists() and stamp.read_text() == fingerprint:
        return python

    stamp.unlink(missing_ok=True)
    shutil.rmtree(venv, ignore_errors=True)
    run_setup([sys.executable, "-m", "venv", "--without-pip", str(venv)], "venv creation")
    if requirements is not None:
        # The outer pip installs into the venv, so pip itself is not counted.
        run_setup(
            [sys.executable, "-m", "pip", "--disable-pip-version-check", "--python", str(python),
             "install", "--quiet", "--require-hashes", "-r", str(requirements)],
            "pip install",
        )
    stamp.write_text(fingerprint)
    return python


def strip_binary(binary: Path) -> Path:
    if not binary.is_file():
        raise SetupError(f"no binary at {binary}; build it with `cargo build --release`")
    stripped = WORK / "dag-agent"
    stripped.unlink(missing_ok=True)
    run_setup(["strip", "-o", str(stripped), str(binary)], "strip")
    return stripped


def check_tools() -> None:
    if not Path("/proc/meminfo").exists():
        raise SetupError("bench/compare.py runs on Linux only (it reads /proc)")
    if not os.access(GNU_TIME, os.X_OK):
        raise SetupError(f"GNU time not found at {GNU_TIME} (Debian/Ubuntu: apt install time)")
    if shutil.which("strip") is None:
        raise SetupError("`strip` not found (Debian/Ubuntu: apt install binutils)")


# --- Output check (AC2) ----------------------------------------------------------


def mode_args(mode: str, cache: Path) -> list:
    config = ["--config", rel(PIPELINE)]
    if mode == "validate":
        return config + ["--validate"]
    return config + ["--replay", "--cache", rel(cache)]


def commands(binary: Path, pythons: dict, mode: str, cache: Path) -> dict:
    args = mode_args(mode, cache)
    return {
        "dag-agent": [rel(binary)] + args,
        "minimal": [rel(pythons["minimal"]), "-I", rel(MINIMAL_DIR / "dag_minimal.py")] + args,
        "idiomatic": [rel(pythons["idiomatic"]), "-I", rel(IDIOMATIC_DIR / "dag_idiomatic.py")]
        + args,
    }


def check_outputs(binary: Path, pythons: dict, cache: Path) -> None:
    for mode in MODES:
        runs = commands(binary, pythons, mode, cache)
        # The minimal baseline must also run without `site` (AC2).
        runs["minimal -I -S"] = [str(Path(sys.executable)), "-I", "-S"] + runs["minimal"][2:]
        outputs = {}
        for name, command in runs.items():
            result = subprocess.run(command, cwd=ROOT, env=child_env(), capture_output=True)
            if result.returncode != 0:
                raise OutputMismatch(
                    f"{name} --{mode} exited with {result.returncode}:\n"
                    + result.stderr.decode("utf-8", "replace")
                )
            outputs[name] = result.stdout
        expected = outputs["dag-agent"]
        for name, actual in outputs.items():
            if actual != expected:
                diff = difflib.unified_diff(
                    expected.decode("utf-8", "replace").splitlines(keepends=True),
                    actual.decode("utf-8", "replace").splitlines(keepends=True),
                    f"dag-agent --{mode}",
                    f"{name} --{mode}",
                )
                raise OutputMismatch(f"{name} --{mode} differs from dag-agent:\n" + "".join(diff))


# --- Measurement (AC3) -----------------------------------------------------------


def measure_once(command: list, rss_file: Path) -> tuple:
    """Runs `command` once; returns (wall time in ns, peak RSS in bytes)."""
    start = time.perf_counter_ns()
    result = subprocess.run(
        [GNU_TIME, "-f", "%M", "-o", str(rss_file)] + command,
        cwd=ROOT,
        env=child_env(),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    elapsed = time.perf_counter_ns() - start
    if result.returncode != 0 and command == ["/bin/true"]:
        raise SetupError("the /bin/true control run failed")
    if result.returncode != 0:
        raise OutputMismatch(
            f"`{' '.join(command)}` exited with {result.returncode} while measured:\n"
            + result.stderr.decode("utf-8", "replace")
        )
    # GNU time writes only `%M` (KiB) to its own file, never mixed with stderr.
    try:
        kib = int(rss_file.read_text().split()[-1])
    except (OSError, ValueError, IndexError) as error:
        raise SetupError(f"could not read GNU time's peak RSS from {rss_file}: {error}") from error
    return elapsed, kib * 1024


def measure(command: list, runs: int, rss_file: Path) -> dict:
    for _ in range(WARMUP_RUNS):
        measure_once(command, rss_file)
    samples = [measure_once(command, rss_file) for _ in range(runs)]
    times = [ns for ns, _ in samples]
    return {
        "command": " ".join(command),
        "median_ns": int(statistics.median(times)),
        "samples_ns": times,
        "peak_rss_bytes": max(rss for _, rss in samples),
    }


def du_bytes(*paths: Path) -> int:
    """Apparent size of `paths`, symlinks not followed (`du -sbc`)."""
    result = subprocess.run(
        ["du", "-sbc", *map(str, paths)], capture_output=True, text=True, check=False
    )
    if result.returncode != 0:
        raise SetupError(f"du failed: {result.stderr.strip()}")
    return int(result.stdout.strip().splitlines()[-1].split()[0])


def environment(python: Path) -> dict:
    cpu = "unknown"
    with open("/proc/cpuinfo", encoding="utf-8") as file:
        for line in file:
            if line.startswith("model name"):
                cpu = line.split(":", 1)[1].strip()
                break
    memory = "unknown"
    with open("/proc/meminfo", encoding="utf-8") as file:
        for line in file:
            if line.startswith("MemTotal:"):
                memory = int(line.split()[1]) * 1024
                break
    os_name = platform.system()
    try:
        with open("/etc/os-release", encoding="utf-8") as file:
            for line in file:
                if line.startswith("PRETTY_NAME="):
                    os_name = line.split("=", 1)[1].strip().strip('"')
    except OSError:
        pass
    try:
        rustc = subprocess.run(
            ["rustc", "--version"], capture_output=True, text=True, check=True
        ).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        rustc = "unknown"
    probe = subprocess.run(
        [str(python), "-I", "-c",
         "import platform, sys; print(platform.python_version()); print(sys.base_prefix)"],
        capture_output=True, text=True, check=False,
    ).stdout.splitlines()
    return {
        "cpu_model": cpu,
        "cpu_cores": os.cpu_count(),
        "memory_total_bytes": memory,
        "os": f"{os_name} (kernel {platform.release()})",
        "rustc": rustc,
        "python_version": probe[0] if probe and probe[0] else "unknown",
        "python_base_prefix": probe[1] if len(probe) > 1 and probe[1] else "unknown",
    }


def compare(args) -> int:
    check_tools()
    WORK.mkdir(parents=True, exist_ok=True)
    binary = strip_binary(Path(args.binary).resolve())
    pythons = {
        "minimal": make_venv("minimal", None),
        "idiomatic": make_venv("idiomatic", REQUIREMENTS),
    }
    # Every run reads a copy, so a replay could never append under ci/.
    cache = WORK / "baseline.jsonl"
    shutil.copyfile(BASELINE, cache)

    check_outputs(binary, pythons, cache)

    results = {}
    with tempfile.TemporaryDirectory(dir=WORK) as scratch:
        rss_file = Path(scratch) / "rss"
        control = measure(["/bin/true"], args.runs, rss_file)
        for mode in MODES:
            for name, command in commands(binary, pythons, mode, cache).items():
                results.setdefault(name, {})[mode] = measure(command, args.runs, rss_file)
    if cache.read_bytes() != BASELINE.read_bytes():
        raise OutputMismatch("a measured run changed the cache copy; replay must not write")

    base_prefix = Path(sys.base_prefix)
    sizes = {
        "dag-agent": binary.stat().st_size,
        "minimal": du_bytes(MINIMAL_DIR, pythons["minimal"].parent.parent),
        "idiomatic": du_bytes(IDIOMATIC_DIR, pythons["idiomatic"].parent.parent),
    }
    report = {
        "runs": args.runs,
        "warmup_runs": WARMUP_RUNS,
        "control": control,
        "implementations": {
            name: {
                "validate": results[name]["validate"],
                "replay": results[name]["replay"],
                "installed_size_bytes": sizes[name],
            }
            for name in IMPLEMENTATIONS
        },
        "python_installation": {"path": str(base_prefix), "size_bytes": du_bytes(base_prefix)},
        "environment": environment(pythons["minimal"]),
    }
    sys.stdout.write(markdown(report))
    if args.json_out:
        Path(args.json_out).write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    return 0


# --- Report ------------------------------------------------------------------------


def ms(ns: int) -> str:
    return f"{ns / 1e6:,.2f} ms"


def size(count: int) -> str:
    for unit, scale in (("GiB", 2**30), ("MiB", 2**20), ("KiB", 2**10)):
        if count >= scale:
            return f"{count:,} B ({count / scale:,.1f} {unit})"
    return f"{count:,} B"


def markdown(report: dict) -> str:
    impl = report["implementations"]
    runs = report["runs"]
    env = report["environment"]
    python = report["python_installation"]
    control = report["control"]

    def row(label: str, cells: list) -> str:
        return f"| {label} | " + " | ".join(cells) + " |"

    lines = [
        "## dag-agent vs Python: start-up, memory and size",
        "",
        "Start-up time is a fresh process with a warm file cache, not a cold start. "
        f"Medians of {runs} runs after {report['warmup_runs']} discarded warm-up runs. "
        "No run touches the network: replay reads a copy of `ci/baseline.jsonl`.",
        "",
        row("Metric", [f"`{name}`" for name in IMPLEMENTATIONS]),
        row("---", ["---:"] * len(IMPLEMENTATIONS)),
        row(
            "Start-up time (fresh process, warm file cache), `--validate`, median",
            [ms(impl[n]["validate"]["median_ns"]) for n in IMPLEMENTATIONS],
        ),
        row(
            "Start-up time (fresh process, warm file cache), `--replay`, median",
            [ms(impl[n]["replay"]["median_ns"]) for n in IMPLEMENTATIONS],
        ),
        row(
            "Peak RSS, `--replay` (max over runs)",
            [size(impl[n]["replay"]["peak_rss_bytes"]) for n in IMPLEMENTATIONS],
        ),
        row(
            "Installed size (dag-agent: stripped binary; Python: own files + venv)",
            [size(impl[n]["installed_size_bytes"]) for n in IMPLEMENTATIONS],
        ),
        row(
            f"Python interpreter installation (`{python['path']}`)",
            ["n/a", size(python["size_bytes"]), size(python["size_bytes"])],
        ),
        "",
    ]
    if python["path"] == "/usr":
        lines += [
            "> **Warning:** the interpreter is a system Python under `/usr`, so its row "
            "counts far more than Python. CI uses `actions/setup-python`.",
            "",
        ]
    control_note = (
        f"Control (`/bin/true`, launch overhead of the method): median "
        f"{ms(control['median_ns'])}, peak RSS {size(control['peak_rss_bytes'])}."
    )
    if control["peak_rss_bytes"] > CONTROL_RSS_LIMIT:
        control_note += " **Broken method: control peak RSS is above 2 MiB.**"
    lines += [control_note, "", "Timed commands (run from the repository root):", ""]
    for name in IMPLEMENTATIONS:
        for mode in MODES:
            lines.append(f"- `{impl[name][mode]['command']}`")
    lines += [
        "",
        "Environment:",
        "",
        f"- CPU: {env['cpu_model']}, {env['cpu_cores']} cores",
        f"- Memory: {size(env['memory_total_bytes']) if isinstance(env['memory_total_bytes'], int) else env['memory_total_bytes']}",
        f"- OS: {env['os']}",
        f"- Rust: {env['rustc']}",
        f"- Python (runs the baselines): {env['python_version']} (`{env['python_base_prefix']}`)",
        "",
        "Live runs are not measured: their time is network-bound LLM latency, "
        "which Rust does not change.",
        "",
    ]
    return "\n".join(lines)


# --- Stability (AC4) ------------------------------------------------------------


def timing_medians(report: dict) -> dict:
    medians = {"control /bin/true": report["control"]["median_ns"]}
    for name, modes in report["implementations"].items():
        for mode in MODES:
            medians[f"{name} --{mode}"] = modes[mode]["median_ns"]
    return medians


def stability(paths: list) -> int:
    """Compares two reports; never fails on numbers (Decision 00.4)."""
    try:
        first, second = (
            timing_medians(json.loads(Path(p).read_text(encoding="utf-8"))) for p in paths
        )
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"## Stability of two runs\n\nCould not compare {paths}: {error}\n")
        return 0
    lines = [
        "## Stability of two runs (same runner)",
        "",
        "Relative difference = |run 1 - run 2| / the smaller median. "
        f"Over {STABILITY_LIMIT:.0%} is marked; this never fails the job.",
        "",
        "| Timing | Run 1 | Run 2 | Difference | Within 10 % |",
        "| --- | ---: | ---: | ---: | :---: |",
    ]
    stable = True
    for metric, a in first.items():
        b = second.get(metric)
        if b is None:
            lines.append(f"| {metric} | {ms(a)} | missing | | no |")
            stable = False
            continue
        difference = abs(a - b) / max(min(a, b), 1)
        within = difference <= STABILITY_LIMIT
        stable = stable and within
        lines.append(
            f"| {metric} | {ms(a)} | {ms(b)} | {difference:.1%} | {'yes' if within else '**no**'} |"
        )
    lines += ["", f"All timings within 10 %: {'yes' if stable else 'no'}", ""]
    print("\n".join(lines))
    return 0


# --- Command line -----------------------------------------------------------------


def main(argv: list) -> int:
    if argv[:1] == ["stability"]:
        if len(argv) != 3:
            print("usage: compare.py stability A.json B.json", file=sys.stderr)
            return 0
        return stability(argv[1:])

    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--binary", required=True, help="release build of dag-agent")
    parser.add_argument("--runs", type=int, default=DEFAULT_RUNS,
                        help=f"measured runs (default {DEFAULT_RUNS}, at least {MIN_RUNS})")
    parser.add_argument("--json-out", help="also write the raw numbers as JSON")
    args = parser.parse_args(argv)
    if args.runs < MIN_RUNS:
        parser.error(f"--runs must be at least {MIN_RUNS}")
    try:
        return compare(args)
    except SetupError as error:
        print(f"setup failed: {error}", file=sys.stderr)
        return 1
    except OutputMismatch as error:
        print(f"output check failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
