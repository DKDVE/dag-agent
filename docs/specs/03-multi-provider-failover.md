# 03 — Multi-provider failover

**Status:** In review
**Backlog item:** 03 · **Depends on:** 01, 02 · **Must land before:** 06

## What

A pipeline defines named OpenAI-compatible providers once (for example `[providers.primary]` and `[providers.backup]`), and a node lists the ones it may use in order (`providers = ["primary", "backup"]`). When the first provider is down (it still fails after the retries from item 02), the node is served by the next one, the run continues, stderr names the node and the provider that served it, and the cache records which provider answered. A replay returns the same response without contacting any provider. `--strict` turns any failover into a failed run.

## Why

- **Problem:** a node has exactly one model string, and only one provider prefix is accepted: config validation allows only `openai:` (`src/config/mod.rs:82-92`) and the executor rejects anything else as `unsupported provider` (`src/nodes/llm.rs:114-117`). All calls go to one endpoint (`src/nodes/llm.rs:19`, `src/nodes/llm.rs:125-129`). If it is down, every live node fails.
- **Who hits it:** CLI and CI users whose single endpoint has an outage or exhausted quota; TUI users mid-session; library users, because recording "served by" changes a public API (see Risks).
- **Cost of not doing it:** a whole run fails for an outage that a second configured endpoint could have absorbed.

The cache constraint (from the backlog, confirmed): the model string is part of the cache key (`src/replay/mod.rs:72`, called with `spec.agent.model` at `src/replay/mod.rs:173`). If a fallback's response were stored under the fallback's model, a replay that asks for the requested model would miss; if it were stored under the requested model with no record of who served it, the cache would hide that the response came from a different provider or model.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | No change on the success path or on replay. During an outage, a run completes instead of failing. |
| Reliable | + | A single provider outage no longer fails the run; `--strict` lets CI treat a failover as a failure. |
| Lightweight | 0 | Adds configuration and one optional cache field. No new dependency: only OpenAI-compatible endpoints are in scope (Decision 03.4), which rig already supports. |

## Why Rust helps here

Nothing specific. Failover is control flow; Python does it as easily.

## Non-goals

- Load balancing or picking the fastest provider.
- Racing several providers in parallel for one node.
- Native (non-OpenAI-compatible) provider APIs (Decision 03.4).
- Retries within one provider (item 02).
- Failing over on 401, 403 or any other 4xx error (Decision 03.2).

## Acceptance criteria

- [ ] AC1 — With providers A then B listed for a node, `timeout_ms = 120000` (enough for 3 × 30 s attempts on A, item 02's worst-case backoff and one call to B), and A answering every request with 503, the node is served by B and the run exits 0. A receives exactly 3 requests (item 02's default attempt count), B receives 1. The same holds when A answers 429, when A refuses the connection, and when every request to A hangs past item 02's 30 s per-attempt timeout. (checked by: `tests/failover.rs::falls_over_to_next_provider`, one case each for 503, 429, refused connection and hang; two mock servers with request counters; hang case under `tokio::time::pause`)
- [ ] AC2 — After a failover, stderr contains exactly one warning line for that node naming the node and the provider that served it (B), and the exit code is 0. With `--strict`, the same run exits non-zero. A run with no failover prints no such warning and exits 0 with or without `--strict`. (checked by: `tests/failover.rs::failover_warns_and_exits_zero`, `tests/failover.rs::strict_fails_on_failover`, `tests/failover.rs::strict_is_silent_without_failover`)
- [ ] AC3 — The cache line for that node is stored under the key of the node's *requested* model and records the provider that served it. (checked by: `tests/failover.rs::cache_records_requested_key_and_served_by`)
- [ ] AC4 — A `--replay` of that cache with both mock servers stopped prints the same output as the live run, byte for byte, and makes 0 requests. (checked by: `tests/failover.rs::failover_response_replays_offline`)
- [ ] AC5 — When every provider in the list fails, the node fails with `NodeError::ProviderError` whose message lists each provider tried and its last error. (checked by: `tests/failover.rs::all_providers_failing_is_reported`)
- [ ] AC6 — When A answers 400, 401, 403 or 404, the node fails with `NodeError::ProviderError` naming A, and B receives 0 requests. (checked by: `tests/failover.rs::client_errors_do_not_fail_over`, one case per status)
- [ ] AC7 — A node with no `providers` list uses the first provider defined in the pipeline file, by order in the file. (checked by: `tests/failover.rs::default_is_first_defined_provider`, with the providers defined in non-alphabetical order)
- [ ] AC8 — Same model by default: without the node's opt-in, every provider in its list receives the node's own model name, and a configuration under which a fallback would serve a different model name fails `--validate` with an error naming the node and the provider. With the opt-in, the fallback serves its model and AC3 still holds (key of the requested model; served-by records provider and model). Where the other model name is declared is Open question 4. (checked by: `tests/failover.rs::different_model_needs_opt_in`, `--validate` exit code non-zero without the opt-in and 0 with it)
- [ ] AC9 — A pipeline that defines no providers (every existing pipeline) behaves exactly as before: same keys, same cache lines apart from the optional new field, and `ci/baseline.jsonl` replays to `ci/expected.txt`. (checked by: `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged; the CI replay, `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0 (`.github/workflows/dag-agent.yml:15-16`))
- [ ] AC10 — `--diff` between a run served by A and one served by B for the same node shows the response diff and names the serving provider on each side. (checked by: `tests/failover.rs::diff_names_serving_provider`)
- [ ] AC11 — The node's single time budget (item 02, Decision 02.4) covers all providers: with `timeout_ms = 500` and both A and B always answering 503, the node fails within 600 ms. (checked by: `tests/failover.rs::budget_covers_all_providers`)

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: failover happens inside the executor wrapped by `CachedExecutor` (`src/replay/mod.rs:178-183`), so a hit never triggers any provider.
- Same inputs + same cache → same outputs: the key does not depend on which provider served, so a replay finds the entry whatever happened live. The "served by" field is recorded for people and `--diff`; it must not be part of the lookup.
- Cache format: the new field is optional when read. Lines without it (including all of `ci/baseline.jsonl`) must still parse, since unparseable lines are skipped as misses (`src/replay/mod.rs:92`). It should use item 01's format-version field rather than a marker of its own.
- Topological sort and cycle rejection are untouched.

## Risks and catches

- Recording "served by" needs a public API change: `NodeExecutor::execute` returns only `Result<String, NodeError>` (`src/engine/mod.rs:18-28`) and `ResponseCache::put` takes only key, node ID and response (`src/replay/mod.rs:107`), so neither `CachedExecutor` (`src/replay/mod.rs:181-182`) nor the TUI's `RecordingExecutor` (`src/ui/runner.rs:147-148`) can learn which provider answered. Decision 03.6 accepts the breaking change because nothing is published; it must land before item 06 freezes the API.
- With the opt-in from Decision 03.3, a later replay returns a different model's answer for the requested one. That is correct for determinism but must stay visible (AC3, AC10).
- A failover response is cached, so later runs with the same cache also return it instead of retrying the primary; a live run refuses an existing cache file (`src/main.rs:309-320`), which limits this to `--replay` and the TUI's replay mode.
- The TUI's `RecordingExecutor` writes cache lines itself (`src/ui/runner.rs:139-148`); it must record "served by" too.
- A slow first provider can use the whole node budget and leave no time for the next (AC11 pins the budget, not a share per provider). Under the default budget (`timeout_ms = 60000`, `src/config/mod.rs:75`), a primary that hangs never fails over: two 30 s attempts (Decision 02.7) use the whole budget, so the next provider is never tried. Failover on hangs works only with a larger `timeout_ms`, as in AC1.
- "First provider" means first in the file (AC7). `Dag` is deserialised with serde (`src/config/mod.rs:13-15`) and the config module uses `HashMap` (`src/config/mod.rs:5`); a TOML table read into a `HashMap` loses its order, so the How must read providers into an order-preserving structure.
- The `model` string today mixes provider and model (`openai:auto`, `src/config/mod.rs:39`), and the planner always emits `openai:auto` (`src/planner.rs:19`). Named providers must fit with that prefix.
- `--strict`'s exact non-zero exit code is left to the How; AC2 checks only that it is not 0.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **03.1 Provider list:** named providers defined at pipeline level, for example `[providers.primary]`. Each node may list an ordered fallback, for example `providers = ["primary", "backup"]`. Nodes without a list use the first provider.
- **03.2 Failover trigger:** fail over on connection errors, timeouts, and 429 or 5xx after item 02's retries are used up. Never on 401, 403 or other 4xx errors.
- **03.3 Model:** by default a fallback must serve the same model name. A different model is allowed only when the node opts in explicitly.
- **03.4 Scope:** OpenAI-compatible endpoints only.
- **03.5 Exit status:** exit 0 and print a warning naming the node and the provider that served it. A `--strict` flag makes a failover exit non-zero.
- **03.6 API change:** a breaking change to `NodeExecutor` is acceptable, because nothing is published yet. Item 03 must land before item 06.

## Open questions

1. Item 02 adds a single `[provider]` section (`base_url`, `api_key_env`, retry settings) and lets `DAG_AGENT_BASE_URL` override it. How does that relate to `[providers.<name>]`: is `[provider]` shorthand for one provider named, say, `default`; is it replaced by `[providers.*]`; or may a file have both? And does `DAG_AGENT_BASE_URL` override every named provider, only the first, or none?
2. Do retry settings (item 02's attempt count and backoff) live per named provider or once per pipeline?
3. When no provider is defined at all (every existing pipeline), what is "the first provider" of Decision 03.1? AC9 assumes the item 02 endpoint (`[provider]`, `DAG_AGENT_BASE_URL` or the default).
4. With the opt-in of Decision 03.3, where is the fallback's other model name declared: on the `[providers.<name>]` entry, on the node per provider, or elsewhere? And does it keep the `openai:` prefix of today's `model` string (`src/config/mod.rs:39`)?

## How

_Left empty until Status is `Approved`._
