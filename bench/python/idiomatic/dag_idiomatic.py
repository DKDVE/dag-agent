"""Idiomatic Python baseline for the dag-agent benchmarks (spec 00).

What a Python user would ship instead of dag-agent: the pipeline is a langgraph
`StateGraph`, the config is checked with pydantic, and an `openai.OpenAI` client
is ready for live calls. In `--replay` it reads every response from the JSONL
cache and never calls the client: a cache miss is an error. `--validate` builds
and compiles the graph, then prints the same layer listing as dag-agent.

Python 3.11+, in a venv with requirements.txt installed. Shares no code with
the standard-library baseline in ../minimal/.
"""

import sys

if sys.version_info < (3, 11):
    sys.stderr.write("error: dag_idiomatic.py needs Python 3.11 or later\n")
    sys.exit(2)

import argparse
import hashlib
import json
import operator
import tomllib
from pathlib import Path
from typing import Annotated, TypedDict

import openai
from langgraph.graph import END, START, StateGraph
from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator

# Same defaults and texts as dag-agent (src/nodes/llm.rs).
BASE_URL = "http://localhost:3001/v1"
NO_INPUTS_PROMPT = "Complete the task described in your instructions."
U32_MAX = 2**32 - 1
# The toml crate reads integers as i64 first, so larger ones are rejected.
I64_MAX = 2**63 - 1
# Characters Rust's `str::trim` removes (Unicode White_Space); `str.strip()`
# would also remove \x1c-\x1f, which Rust keeps.
RUST_WHITESPACE = "\t\n\x0b\x0c\r \x85\xa0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000"


# --- Config ------------------------------------------------------------------


class Budget(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    max_tokens: int = Field(4096, ge=0, le=U32_MAX)
    max_tool_calls: int = Field(10, ge=0, le=U32_MAX)
    timeout_ms: int = Field(60_000, ge=0, le=I64_MAX)


class Tool(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    name: str
    description: str


class Node(BaseModel):
    model_config = ConfigDict(extra="ignore", strict=True)
    id: str
    model: str
    preamble: str
    tools: list[Tool] = []
    inputs: list[str] = []
    budget: Budget = Budget()

    @field_validator("model")
    @classmethod
    def openai_model(cls, model: str) -> str:
        prefix, _, name = model.partition(":")
        if prefix != "openai" or not name.strip(RUST_WHITESPACE):
            raise ValueError(f"unsupported model prefix `{prefix}` (expected 'openai:')")
        return model


class Pipeline(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    nodes: list[Node]

    def check(self) -> None:
        ids = [node.id for node in self.nodes]
        duplicates = sorted({i for i in ids if ids.count(i) > 1})
        if duplicates:
            raise PipelineError(f"duplicate node ID `{duplicates[0]}`")
        for node in self.nodes:
            for input_id in node.inputs:
                if input_id not in ids:
                    raise PipelineError(f"node `{node.id}` references unknown input `{input_id}`")


class PipelineError(Exception):
    """The pipeline cannot be loaded, ordered or replayed."""


class CacheMiss(PipelineError):
    """A node's response is not in the cache; replay never goes live."""


def load_pipeline(path: Path) -> Pipeline:
    try:
        pipeline = Pipeline.model_validate(tomllib.loads(path.read_text(encoding="utf-8")))
    except OSError as error:
        raise PipelineError(f"could not read `{path}`: {error.strerror}") from error
    except (tomllib.TOMLDecodeError, ValidationError) as error:
        raise PipelineError(f"invalid pipeline `{path}`: {error}") from error
    pipeline.check()
    return pipeline


def layers_of(nodes: list[Node]) -> list[list[Node]]:
    """Layers in which each node follows all its inputs, in declaration order.

    langgraph has no layer API, so this is dag-agent's layered Kahn algorithm.
    """
    position = {node.id: i for i, node in enumerate(nodes)}
    waiting = [sum(1 for i in node.inputs if i in position) for node in nodes]
    consumers: dict[int, list[int]] = {i: [] for i in range(len(nodes))}
    for i, node in enumerate(nodes):
        for input_id in node.inputs:
            if input_id in position:
                consumers[position[input_id]].append(i)

    layers = []
    ready = [i for i, count in enumerate(waiting) if count == 0]
    while ready:
        layers.append([nodes[i] for i in ready])
        unlocked = []
        for producer in ready:
            for consumer in consumers[producer]:
                waiting[consumer] -= 1
                if waiting[consumer] == 0:
                    unlocked.append(consumer)
        ready = sorted(unlocked)
    if any(waiting):
        raise PipelineError("the pipeline's inputs form a cycle")
    return layers


# --- Response cache ------------------------------------------------------------


class _Object(dict):
    """A JSON object that remembers which of its field names were repeated."""

    repeated: frozenset = frozenset()


def _object(pairs):
    names = [name for name, _ in pairs]
    value = _Object(pairs)
    value.repeated = frozenset(n for n in names if names.count(n) > 1)
    return value


def _finite_only(name):
    raise ValueError(f"{name} is not valid JSON")


class ResponseCache:
    """Responses from a dag-agent JSONL cache file, latest line per key."""

    FIELDS = ("key", "node_id", "response", "ts")

    def __init__(self, path: Path):
        self.responses: dict[str, str] = {}
        for raw in path.read_bytes().split(b"\n"):
            entry = self._parse(raw)
            if entry is not None:
                self.responses[entry["key"]] = entry["response"]

    @classmethod
    def _parse(cls, raw: bytes) -> dict | None:
        # Lines dag-agent's serde_json would reject are skipped, as it does.
        try:
            value = json.loads(
                raw.decode("utf-8"),
                object_pairs_hook=_object,
                parse_constant=_finite_only,
            )
        except (ValueError, RecursionError):
            return None
        if isinstance(value, list) and len(value) == len(cls.FIELDS):
            value = dict(zip(cls.FIELDS, value))
        # serde rejects a repeated entry field; other fields are ignored unchecked.
        if isinstance(value, _Object) and value.repeated & set(cls.FIELDS):
            return None
        if isinstance(value, dict) and all(isinstance(value.get(f), str) for f in cls.FIELDS):
            return value
        return None

    @staticmethod
    def key(node: Node, user_input: str) -> str:
        text = f"{node.id}|{user_input}|{node.model}|{node.preamble}|{node.budget.max_tokens}"
        return hashlib.sha256(text.encode("utf-8")).hexdigest()


# --- Graph -------------------------------------------------------------------


class State(TypedDict):
    # Nodes of one superstep each add their own output; `or_` merges the dicts.
    outputs: Annotated[dict[str, str], operator.or_]


def user_message(node: Node, outputs: dict[str, str]) -> str:
    if not node.inputs:
        return NO_INPUTS_PROMPT
    return "\n\n".join(f"## {i}\n\n{outputs[i]}" for i in node.inputs)


def make_step(node: Node, cache: ResponseCache | None, client: openai.OpenAI):
    def step(state: State) -> dict:
        if cache is None:
            raise PipelineError("no response cache")
        key = ResponseCache.key(node, user_message(node, state["outputs"]))
        response = cache.responses.get(key)
        if response is None:
            # A live run would call `client.chat.completions.create` here.
            raise CacheMiss(f"cache miss for node `{node.id}` (not calling {client.base_url})")
        return {"outputs": {node.id: response}}

    return step


def build_graph(pipeline: Pipeline, cache: ResponseCache | None):
    client = openai.OpenAI(api_key="unused-in-replay", base_url=BASE_URL, max_retries=0)
    graph = StateGraph(State)
    consumed = {i for node in pipeline.nodes for i in node.inputs}
    for node in pipeline.nodes:
        graph.add_node(node.id, make_step(node, cache, client))
    for node in pipeline.nodes:
        sources = list(dict.fromkeys(node.inputs))
        if not sources:
            graph.add_edge(START, node.id)
        elif len(sources) == 1:
            graph.add_edge(sources[0], node.id)
        else:
            # A join: runs once, after all of its inputs.
            graph.add_edge(sources, node.id)
        if node.id not in consumed:
            graph.add_edge(node.id, END)
    return graph.compile()


# --- Command line --------------------------------------------------------------


def main() -> int:
    parser = argparse.ArgumentParser(description="langgraph baseline of dag-agent")
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--validate", action="store_true")
    parser.add_argument("--replay", action="store_true")
    parser.add_argument("--cache", type=Path)
    parser.add_argument("--input", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.input is not None:
        parser.error("--input is not supported by the benchmark baseline")
    if args.validate and (args.replay or args.cache):
        parser.error("--validate cannot be used with --replay or --cache")
    if not (args.validate or args.replay):
        parser.error("live runs are not supported; pass --validate or --replay")
    if args.replay and args.cache is None:
        parser.error("--replay needs --cache")

    try:
        pipeline = load_pipeline(args.config)
        layers = layers_of(pipeline.nodes)
        if args.validate:
            if pipeline.nodes:
                build_graph(pipeline, cache=None)
            widest = max(map(len, layers), default=0)
            lines = [f"Layer {n}: {', '.join(x.id for x in layer)}" for n, layer in enumerate(layers, 1)]
            lines.append(f"Parallelism: max {widest} {'node' if widest == 1 else 'nodes'} per layer")
            lines.append(f"Total nodes: {len(pipeline.nodes)}")
        else:
            try:
                cache = ResponseCache(args.cache)
            except OSError as error:
                raise PipelineError(f"could not read cache file `{args.cache}`: {error.strerror}") from error
            outputs = {}
            if pipeline.nodes:
                app = build_graph(pipeline, cache)
                limit = len(layers) + 1
                outputs = app.invoke({"outputs": {}}, {"recursion_limit": limit})["outputs"]
            consumed = {i for node in pipeline.nodes for i in node.inputs}
            finals = [x.id for layer in layers for x in layer if x.id not in consumed]
            lines = []
            for node_id in finals:
                if len(finals) > 1:
                    lines.append(f"=== {node_id} ===")
                lines.append(outputs[node_id])
    except PipelineError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    sys.stdout.buffer.write("".join(f"{line}\n" for line in lines).encode("utf-8"))
    sys.stdout.buffer.flush()
    return 0


if __name__ == "__main__":
    sys.exit(main())
