"""Standard-library-only Python baseline for the dag-agent benchmarks (spec 00).

Does the same work as `dag-agent --validate` and `dag-agent --replay`: loads and
checks the pipeline, orders it into layers, and replays every node from a JSONL
response cache. It never calls a provider: a cache miss is an error.

Runs under `python3 -I -S` (no site-packages, no environment), Python 3.11+.

Known difference from dag-agent: a cache line holding a lone surrogate escape
such as "\\ud800" is accepted here and skipped by serde_json.
"""

import sys

if sys.version_info < (3, 11):
    sys.stderr.write(
        "error: dag_minimal.py needs Python 3.11 or later (for tomllib); "
        "this is Python %d.%d\n" % sys.version_info[:2]
    )
    sys.exit(2)

import argparse
import hashlib
import json
import tomllib

# Mirrors `NO_INPUTS_PROMPT` in src/nodes/llm.rs.
NO_INPUTS_PROMPT = "Complete the task described in your instructions."
DEFAULT_BUDGET = {"max_tokens": 4096, "max_tool_calls": 10, "timeout_ms": 60_000}
U32_MAX = 2**32 - 1
# The toml crate reads integers as i64 first, so larger ones are rejected.
I64_MAX = 2**63 - 1
# Characters Rust's `str::trim` removes (Unicode White_Space); `str.strip()`
# would also remove \x1c-\x1f, which Rust keeps.
RUST_WHITESPACE = "\t\n\x0b\x0c\r \x85\xa0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000"


class PipelineError(Exception):
    """The pipeline cannot be loaded, ordered or replayed."""


# --- Loading (mirrors `Dag::from_toml` in src/config/mod.rs) ----------------


def require_str(table, field, where):
    value = table.get(field)
    if not isinstance(value, str):
        raise PipelineError("%s: `%s` must be a string" % (where, field))
    return value


def require_int(value, field, where, maximum):
    if isinstance(value, bool) or not isinstance(value, int) or not 0 <= value <= maximum:
        raise PipelineError("%s: `%s` must be an integer from 0 to %d" % (where, field, maximum))
    return value


def parse_node(table, position):
    where = "node %d" % (position + 1)
    if not isinstance(table, dict):
        raise PipelineError("%s: must be a table" % where)
    node_id = require_str(table, "id", where)
    where = "node `%s`" % node_id
    model = require_str(table, "model", where)
    preamble = require_str(table, "preamble", where)

    inputs = table.get("inputs", [])
    if not isinstance(inputs, list) or not all(isinstance(i, str) for i in inputs):
        raise PipelineError("%s: `inputs` must be a list of strings" % where)

    tools = table.get("tools", [])
    if not isinstance(tools, list):
        raise PipelineError("%s: `tools` must be a list" % where)
    for tool in tools:
        if not isinstance(tool, dict):
            raise PipelineError("%s: each tool must be a table" % where)
        unknown = set(tool) - {"name", "description"}
        if unknown:
            raise PipelineError("%s: unknown tool field `%s`" % (where, sorted(unknown)[0]))
        require_str(tool, "name", where + " tool")
        require_str(tool, "description", where + " tool")

    budget = dict(DEFAULT_BUDGET)
    given = table.get("budget", {})
    if not isinstance(given, dict):
        raise PipelineError("%s: `budget` must be a table" % where)
    for field, value in given.items():
        if field not in DEFAULT_BUDGET:
            raise PipelineError("%s: unknown budget field `%s`" % (where, field))
        maximum = I64_MAX if field == "timeout_ms" else U32_MAX
        budget[field] = require_int(value, field, where, maximum)

    return {
        "id": node_id,
        "model": model,
        "preamble": preamble,
        "inputs": inputs,
        "max_tokens": budget["max_tokens"],
    }


def load_pipeline(path):
    try:
        with open(path, "rb") as file:
            document = tomllib.load(file)
    except OSError as error:
        raise PipelineError("could not read `%s`: %s" % (path, error.strerror))
    except tomllib.TOMLDecodeError as error:
        raise PipelineError("could not parse `%s`: %s" % (path, error))

    unknown = set(document) - {"nodes"}
    if unknown:
        raise PipelineError("unknown top-level field `%s`" % sorted(unknown)[0])
    tables = document.get("nodes")
    if not isinstance(tables, list):
        raise PipelineError("missing `nodes` array of tables")
    nodes = [parse_node(table, i) for i, table in enumerate(tables)]

    ids = set()
    for node in nodes:
        if node["id"] in ids:
            raise PipelineError("duplicate node ID `%s`" % node["id"])
        ids.add(node["id"])
    for node in nodes:
        prefix, _, name = node["model"].partition(":")
        if prefix != "openai" or not name.strip(RUST_WHITESPACE):
            raise PipelineError("node `%s`: unsupported model prefix `%s`" % (node["id"], prefix))
        for input_id in node["inputs"]:
            if input_id not in ids:
                raise PipelineError(
                    "node `%s` references unknown input `%s`" % (node["id"], input_id)
                )
    return nodes


# --- Ordering (mirrors `engine::topological_sort`) --------------------------


def topological_sort(nodes):
    """Groups nodes into layers with the layered Kahn algorithm of dag-agent."""
    index = {node["id"]: i for i, node in enumerate(nodes)}
    producers = [[index[i] for i in node["inputs"] if i in index] for node in nodes]
    consumers = [[] for _ in nodes]
    for consumer, inputs in enumerate(producers):
        for producer in inputs:
            consumers[producer].append(consumer)

    pending = [len(inputs) for inputs in producers]
    ready = [i for i in range(len(nodes)) if pending[i] == 0]
    layers = []
    while ready:
        following = []
        for producer in ready:
            for consumer in consumers[producer]:
                pending[consumer] -= 1
                if pending[consumer] == 0:
                    following.append(consumer)
        following.sort()
        layers.append([nodes[i] for i in ready])
        ready = following

    stuck = [node["id"] for node, count in zip(nodes, pending) if count > 0]
    if stuck:
        raise PipelineError("cycle detected through `%s`" % stuck[0])
    return layers


def plan_lines(layers):
    """Returns the lines of `write_plan` in src/main.rs."""
    lines = [
        "Layer %d: %s" % (i + 1, ", ".join(node["id"] for node in layer))
        for i, layer in enumerate(layers)
    ]
    widest = max((len(layer) for layer in layers), default=0)
    lines.append(
        "Parallelism: max %d %s per layer" % (widest, "node" if widest == 1 else "nodes")
    )
    lines.append("Total nodes: %d" % sum(len(layer) for layer in layers))
    return lines


# --- Replay (mirrors `CachedExecutor` and `ResponseCache`) ------------------


def format_inputs(node, outputs):
    """Mirrors `format_inputs` in src/nodes/llm.rs."""
    if not node["inputs"]:
        return NO_INPUTS_PROMPT
    return "\n\n".join("## %s\n\n%s" % (i, outputs[i]) for i in node["inputs"])


def cache_key(node, user_input):
    """Mirrors `ResponseCache::key` for a run without a source document."""
    fields = [node["id"], user_input, node["model"], node["preamble"], str(node["max_tokens"])]
    return hashlib.sha256("|".join(fields).encode("utf-8")).hexdigest()


class JsonObject(dict):
    """A JSON object that remembers which of its field names were repeated."""

    duplicated = frozenset()


def record_duplicates(pairs):
    names = [name for name, _ in pairs]
    value = JsonObject(pairs)
    value.duplicated = frozenset(n for n in names if names.count(n) > 1)
    return value


def reject_constant(name):
    raise ValueError("non-finite number %s" % name)


ENTRY_FIELDS = ("key", "node_id", "response", "ts")


def parse_entry(line):
    """Returns a cache entry as a dict, or None where serde_json would fail."""
    try:
        value = json.loads(
            line.decode("utf-8"),
            object_pairs_hook=record_duplicates,
            parse_constant=reject_constant,
        )
    except (ValueError, RecursionError):
        return None
    # serde's derived `Deserialize` also accepts the fields as a sequence.
    if isinstance(value, list) and len(value) == len(ENTRY_FIELDS):
        value = dict(zip(ENTRY_FIELDS, value))
    if not isinstance(value, dict):
        return None
    # serde rejects a repeated entry field; other fields are ignored unchecked.
    if getattr(value, "duplicated", frozenset()) & set(ENTRY_FIELDS):
        return None
    if not all(isinstance(value.get(field), str) for field in ENTRY_FIELDS):
        return None
    return value


def cache_get(contents, key):
    """Returns the latest response stored under `key`, or None."""
    for line in reversed(contents.split(b"\n")):
        entry = parse_entry(line)
        if entry is not None and entry["key"] == key:
            return entry["response"]
    return None


def replay(nodes, layers, cache_path):
    try:
        with open(cache_path, "rb") as file:
            contents = file.read()
    except OSError as error:
        raise PipelineError("could not read cache file `%s`: %s" % (cache_path, error.strerror))

    outputs = {}
    order = []
    for layer in layers:
        for node in layer:
            key = cache_key(node, format_inputs(node, outputs))
            response = cache_get(contents, key)
            if response is None:
                raise PipelineError("cache miss for node `%s`" % node["id"])
            outputs[node["id"]] = response
            order.append(node["id"])

    consumed = {i for node in nodes for i in node["inputs"]}
    finals = [node_id for node_id in order if node_id not in consumed]
    lines = []
    for node_id in finals:
        if len(finals) > 1:
            lines.append("=== %s ===" % node_id)
        lines.append(outputs[node_id])
    return lines


# --- Command line ------------------------------------------------------------


def parse_args(argv):
    parser = argparse.ArgumentParser(
        prog="dag_minimal.py",
        description="Standard-library baseline of dag-agent --validate and --replay.",
    )
    parser.add_argument("--config", required=True)
    parser.add_argument("--validate", action="store_true")
    parser.add_argument("--replay", action="store_true")
    parser.add_argument("--cache")
    parser.add_argument("--input", help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    if args.input is not None:
        parser.error("--input is not supported by the benchmark baseline")
    if args.validate and (args.replay or args.cache is not None):
        parser.error("--validate cannot be used with --replay or --cache")
    if not args.validate and not args.replay:
        parser.error("live runs are not supported; pass --validate or --replay")
    if args.replay and args.cache is None:
        parser.error("--replay needs --cache")
    return args


def main(argv):
    args = parse_args(argv)
    try:
        nodes = load_pipeline(args.config)
        layers = topological_sort(nodes)
        if args.validate:
            lines = plan_lines(layers)
        else:
            lines = replay(nodes, layers, args.cache)
    except PipelineError as error:
        sys.stderr.write("error: %s\n" % error)
        return 1
    # Bytes, so the locale (ignored under -I) cannot change the output.
    sys.stdout.buffer.write("".join(line + "\n" for line in lines).encode("utf-8"))
    sys.stdout.buffer.flush()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
