# 03 — Multi-provider failover

**Status:** In review
**Backlog item:** 03 · **Depends on:** 02

## What

A pipeline can list more than one provider for a node. When the first provider is down (it still fails after the retries from item 02), the node is served by the next one, the run continues, and the cache records which provider actually answered. A replay returns the same response without contacting any provider.

## Why

- **Problem:** a node has exactly one model string, and only one provider prefix is accepted: config validation allows only `openai:` (`src/config/mod.rs:82-92`) and the executor rejects anything else as `unsupported provider` (`src/nodes/llm.rs:114-117`). All calls go to one endpoint (`src/nodes/llm.rs:19`, `src/nodes/llm.rs:125-129`). If it is down, every live node fails.
- **Who hits it:** CLI and CI users whose single endpoint has an outage or exhausted quota; TUI users mid-session; library users, because recording "served by" changes a public API (see Risks).
- **Cost of not doing it:** a whole run fails for an outage that a second configured endpoint could have absorbed.

The cache constraint (from the backlog, confirmed): the model string is part of the cache key (`src/replay/mod.rs:72`, called with `spec.agent.model` at `src/replay/mod.rs:173`). If a fallback's response were stored under the fallback's model, a replay that asks for the requested model would miss; if it were stored under the requested model with no record of who served it, the cache would hide that the response came from a different model.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | No change on the success path or on replay. During an outage, a run completes instead of failing. |
| Reliable | + | A single provider outage no longer fails the run. |
| Lightweight | 0 | Adds configuration and one optional cache field; no new dependency if all providers are OpenAI-compatible (see Open questions). |

## Why Rust helps here

Nothing specific. Failover is control flow; Python does it as easily.

## Non-goals

- Load balancing or picking the fastest provider.
- Racing several providers in parallel for one node.
- Native (non-OpenAI-compatible) provider APIs, unless decided otherwise in Open questions.
- Retries within one provider (item 02).

## Acceptance criteria

- [ ] AC1 — With providers A then B configured and A failing every request with 503, the node is served by B and the run exits 0. A receives the number of attempts set by item 02's retry policy, B receives 1. (checked by: `tests/failover.rs::falls_over_to_next_provider`, two mock servers with request counters)
- [ ] AC2 — The cache line for that node is stored under the key of the *requested* model and records the provider that served it. (checked by: `tests/failover.rs::cache_records_requested_key_and_served_by`)
- [ ] AC3 — A `--replay` of that cache with both mock servers stopped prints the same output as the live run, byte for byte, and makes 0 requests. (checked by: `tests/failover.rs::failover_response_replays_offline`)
- [ ] AC4 — When every provider fails, the node fails with `NodeError::ProviderError` whose message lists each provider tried and its last error. (checked by: `tests/failover.rs::all_providers_failing_is_reported`)
- [ ] AC5 — An error that item 02 classes as permanent (e.g. 400) on provider A does or does not trigger failover according to the policy decided in Open question 2; the test pins that decision. (checked by: `tests/failover.rs::permanent_error_policy`)
- [ ] AC6 — A pipeline with one provider per node (every existing pipeline) behaves exactly as before: same keys, same cache lines apart from the optional new field, and `ci/baseline.jsonl` replays to `ci/expected.txt`. (checked by: `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged; the CI replay, `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0 (`.github/workflows/dag-agent.yml:15-16`))
- [ ] AC7 — `--diff` between a run served by A and one served by B for the same node shows the response diff and names the serving provider on each side. (checked by: `tests/failover.rs::diff_names_serving_provider`)

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: failover happens inside the executor wrapped by `CachedExecutor` (`src/replay/mod.rs:178-183`), so a hit never triggers any provider.
- Same inputs + same cache → same outputs: the key does not depend on which provider served, so a replay finds the entry whatever happened live. The "served by" field is recorded for people and `--diff`; it must not be part of the lookup.
- Cache format: the new field is optional when read. Lines without it (including all of `ci/baseline.jsonl`) must still parse, since unparseable lines are skipped as misses (`src/replay/mod.rs:92`).
- Topological sort and cycle rejection are untouched.

## Risks and catches

- Recording "served by" needs a public API change: `NodeExecutor::execute` returns only `Result<String, NodeError>` (`src/engine/mod.rs:18-28`) and `ResponseCache::put` takes only key, node ID and response (`src/replay/mod.rs:107`), so neither `CachedExecutor` (`src/replay/mod.rs:181-182`) nor the TUI's `RecordingExecutor` (`src/ui/runner.rs:147-148`) can learn which provider answered. Library users implementing `NodeExecutor` are affected.
- A fallback may be a *different model*. Storing its response under the requested model's key means a later replay returns a weaker model's answer for the requested one. That is correct for determinism but must be visible (AC2, AC7).
- A failover response is cached, so later live runs with the same cache also return it instead of retrying the primary; a live run refuses an existing cache file (`src/main.rs:309-320`), which limits this to `--replay` and the TUI's replay mode.
- The TUI's `RecordingExecutor` writes cache lines itself (`src/ui/runner.rs:139-148`); it must record "served by" too.
- The total time budget (defined by item 02) must cover all providers; a slow first provider can leave no time for the second.
- The `model` string today mixes provider and model (`openai:auto`, `src/config/mod.rs:39`); how a provider list is written in TOML interacts with that format and with the planner, which always emits `openai:auto` (`src/planner.rs:19`).
- Overlaps with item 01's format changes; both add optional fields, so they should agree on one format version scheme.

## Open questions

1. How is a provider list written: per node, per pipeline, or named providers defined once and referenced by nodes?
2. Which errors trigger failover: only those item 02 retries (429, 5xx, connection) after retries are exhausted, or also auth errors (401/403) that mean "this provider is unusable"?
3. May a fallback serve a *different model* than requested, or must every provider in the list serve the same model name?
4. Are only OpenAI-compatible endpoints in scope, or also native provider APIs through rig (larger dependency surface)?
5. Should a run that needed failover exit 0 silently, warn on stderr, or offer a strict flag that fails instead?
6. Is a breaking change to the public `NodeExecutor::execute` signature (and possibly `ResponseCache::put`) acceptable for library users so that "served by" can be recorded, or must it travel another way? This interacts with item 06.

## How

_Left empty until Status is `Approved`._
