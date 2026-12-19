# 03 — Multi-provider failover

**Status:** In review
**Backlog item:** 03 · **Depends on:** 01, 02 · **Must land before:** 06

## What

A pipeline defines named OpenAI-compatible providers once (for example `[providers.primary]` and `[providers.backup]`), each with its own retry settings, and a node lists the ones it may use in order (`providers = ["primary", "backup"]`). Item 02's `[provider]` keeps working as shorthand for a single provider named `default`. When the first provider is down (a request hangs past its attempt cap, which is the remaining budget split evenly among the providers not yet tried, or the provider's `attempt_timeout_ms`; it asks for a `Retry-After` longer than the remaining budget, its next backoff would end past the deadline, or it still fails after item 02's retries), the node is served by the next one, the run continues, stderr names the node and the provider that served it, and the cache records which provider and model answered. A replay returns the same response without contacting any provider. A node may opt in to a different model on a fallback with `model_overrides`. `--strict` turns any failover into a failed run.

## Why

- **Problem:** a node has exactly one model string, and only one provider prefix is accepted: config validation allows only `openai:` (`src/config/mod.rs:82-92`) and the executor rejects anything else as `unsupported provider` (`src/nodes/llm.rs:114-117`). All calls go to one endpoint (`src/nodes/llm.rs:19`, `src/nodes/llm.rs:125-129`). If it is down, every live node fails.
- **Who hits it:** CLI and CI users whose single endpoint has an outage or exhausted quota; TUI users mid-session; library users, because recording "served by" changes a public API (see Risks).
- **Cost of not doing it:** a whole run fails for an outage that a second configured endpoint could have absorbed.

The cache constraint (from the backlog, confirmed): the model string is part of the cache key (`src/replay/mod.rs:72`, called with `spec.agent.model` at `src/replay/mod.rs:173`). If a fallback's response were stored under the fallback's model, a replay that asks for the requested model would miss; if it were stored under the requested model with no record of who served it, the cache would hide that the response came from a different provider or model.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | No change on the success path or on replay. During an outage, a run completes instead of failing; with a hanging primary and two providers, the fallback is reached after 30 s (half the default 60 s budget) instead of the node failing at the budget; `attempt_timeout_ms` on the primary shortens that wait. |
| Reliable | + | A single provider outage, including a hanging one under the default 60 s budget, no longer fails the run; `--strict` lets CI treat a failover as a failure; a missing `default_provider` is caught at load time. |
| Lightweight | 0 | Adds configuration and optional cache fields (served provider and model). No new dependency: only OpenAI-compatible endpoints are in scope (Decision 03.4), which rig already supports. |

## Why Rust helps here

Nothing specific. Failover is control flow; Python does it as easily.

## Non-goals

- Load balancing or picking the fastest provider.
- Racing several providers in parallel for one node.
- Native (non-OpenAI-compatible) provider APIs (Decision 03.4).
- Retries within one provider (item 02).
- Failing over on 401, 403 or any other 4xx error except 429 (Decision 03.2).
- Relying on the order of provider tables in the TOML file (Decision 03.9).
- Per-provider environment variables for endpoints (Decision 03.12).

## Acceptance criteria

- [ ] AC1 — With the default `timeout_ms = 60000`, providers A then B listed for a node, and A answering every request with 503, the node is served by B and the run exits 0; A receives exactly 3 requests (item 02's default attempt count), B receives 1. The same counts hold when A answers 429 or refuses the connection. When every request to A hangs, A receives exactly 1 request, abandoned at 30 s (60 s budget / 2 providers not yet tried) and not retried, and B is called with the remaining 30 s and serves the node; B's own attempt is capped at those 30 s (1 provider left). With `attempt_timeout_ms = 10000` on A's entry, A's hang is abandoned at 10 s and B gets 50 s. With three providers A, B and C all hanging, each attempt is cut after 20 s (at t = 20, 40 and 60 s), and the node fails at t = 60 s with `NodeError::Timeout` naming A, B and C. (checked by: `tests/failover.rs::falls_over_to_next_provider`, one case each for 503, 429 and refused connection; `tests/failover.rs::hang_goes_straight_to_next_provider`, `tests/failover.rs::attempt_timeout_ms_on_primary`, `tests/failover.rs::cap_splits_budget_across_three_providers`; two mock servers with request counters, under `tokio::time::pause`)
- [ ] AC2 — After a failover, stderr contains exactly one warning line for that node naming the node and the provider that served it (B), and the exit code is 0. With `--strict`, the same run exits non-zero. A run with no failover prints no such warning and exits 0 with or without `--strict`. (checked by: `tests/failover.rs::failover_warns_and_exits_zero`, `tests/failover.rs::strict_fails_on_failover`, `tests/failover.rs::strict_is_silent_without_failover`)
- [ ] AC3 — The cache line for that node is stored under the key of the node's *requested* model and records the provider and the model that served it. (checked by: `tests/failover.rs::cache_records_requested_key_and_served_by`)
- [ ] AC4 — A `--replay` of that cache with both mock servers running prints the same output as the live run, byte for byte, and both servers' request counters stay at 0. (checked by: `tests/failover.rs::failover_response_replays_offline`)
- [ ] AC5 — When every provider in the list fails with errors (not by running out of budget), the node fails with `NodeError::ProviderError` whose message lists each provider tried and its last error. When the last provider's attempt instead hits its cap (Decision R1), the node fails with `NodeError::Timeout` naming the attempts and providers, as a single provider does in item 02's AC9. (checked by: `tests/failover.rs::all_providers_failing_is_reported`, `tests/failover.rs::all_providers_hanging_is_timeout`, the latter with A and B both hanging under the default 60 s budget and `tokio::time::pause`: A is cut at t = 30 s, B at t = 60 s, and the node fails at t = 60 s)
- [ ] AC5a — Over-budget `Retry-After`: with A answering `429` with `Retry-After: 3600` and the default budget, A receives exactly 1 request, B is called at once (no sleep) and serves the node, and the run exits 0 with the failover warning of AC2. When B also answers that way, the node fails with `NodeError::ProviderError` whose message names each provider, its status, the `Retry-After` value and the remaining budget, e.g. `primary: 429, Retry-After 3600 s exceeds remaining budget 55 s`. (checked by: `tests/failover.rs::over_budget_retry_after_fails_over`, `tests/failover.rs::over_budget_retry_after_on_all_providers`, under `tokio::time::pause`)
- [ ] AC6 — When A answers 400, 401, 403 or 404, the node fails with `NodeError::ProviderError` naming A, and B receives 0 requests. (checked by: `tests/failover.rs::client_errors_do_not_fail_over`, one case per status)
- [ ] AC7 — Default provider: a node with no `providers` list uses the default provider. With exactly one provider defined (as `[provider]` or as one `[providers.<name>]`), that provider is the default. With two or more, the top-level `default_provider = "<name>"` selects it, and a file without it fails `--validate` with an error naming `default_provider`. A `default_provider` or a node `providers` entry that names an undefined provider fails `--validate` naming it. (checked by: `tests/failover.rs::single_provider_is_default`, `tests/failover.rs::default_provider_selects`, `tests/failover.rs::missing_default_provider_is_rejected`, `tests/failover.rs::unknown_provider_name_is_rejected`)
- [ ] AC8 — One schema: a file that has both `[provider]` and `[providers.<name>]` fails `--validate` with an error naming both. A file with only `[provider]` loads and behaves as in item 02, with the provider named `default`. (checked by: `tests/failover.rs::shorthand_and_full_form_together_are_rejected`, `tests/failover.rs::shorthand_still_works`)
- [ ] AC9 — Retry settings per provider: with A's entry setting 5 attempts and B's entry setting none, A receives exactly 5 requests and B uses item 02's defaults (3 attempts, 500 ms base, 8 s cap). (checked by: `tests/failover.rs::retry_settings_are_per_provider`)
- [ ] AC10 — Model overrides: without a `model_overrides` entry, every provider in the node's list receives the node's own model name. With `model_overrides = { B = "<model>" }` on the node, B receives `<model>`, A still receives the node's model, the cache key is that of the node's requested model, and the cache line records B and `<model>` as provider and served model. A `model_overrides` key that names a provider not in the node's list fails `--validate`. (checked by: `tests/failover.rs::same_model_without_override`, `tests/failover.rs::override_serves_other_model`, `tests/failover.rs::override_for_unlisted_provider_is_rejected`)
- [ ] AC11 — A pipeline that defines no providers (every existing pipeline) behaves exactly as before: same keys, same cache lines apart from the optional new fields, and `ci/baseline.jsonl` replays to `ci/expected.txt`. (checked by: `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged; the CI replay, `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0 (`.github/workflows/dag-agent.yml:15-16`))
- [ ] AC12 — `--diff` between a run served by A and one served by B for the same node shows the response diff and names the serving provider on each side. (checked by: `tests/failover.rs::diff_names_serving_provider`)
- [ ] AC12a — `DAG_AGENT_BASE_URL` overrides the `base_url` of the default provider only: the `[provider]` shorthand's `default`, or the provider named by `default_provider`. With providers `primary` (default) and `backup`, the variable set to a third mock, and `primary` failing with 503: `primary`'s requests go to the third mock, and `backup`'s go to `backup`'s own `base_url`. (checked by: `tests/failover.rs::env_overrides_default_provider_only`)
- [ ] AC13 — The node's single time budget (item 02, Decision 02.4) covers all providers: with `timeout_ms = 500` and both A and B always answering 503, the node fails within 500 ms + 100 ms of paused time. Each attempt on A is capped at half of what remains (250 ms for the first), and B's at all that remains. When the next computed backoff on A would end past the deadline, A's turn ends without sleeping and B is called at once, so B receives at least 1 request; when B's turn ends the same way, the node fails with `NodeError::ProviderError` naming each provider and why its turn ended (e.g. `primary: 503, backoff 412 ms exceeds remaining budget 230 ms`) (Decision 03.13). When the budget runs out during an attempt, the error is `NodeError::Timeout` naming the attempts made and the providers they went to (Decision 02.11). (checked by: `tests/failover.rs::budget_covers_all_providers`, with item 02's injected random source set so A's next backoff ends past the deadline, under `tokio::time::pause`)

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: failover happens inside the executor wrapped by `CachedExecutor` (`src/replay/mod.rs:178-183`), so a hit never triggers any provider.
- Same inputs + same cache → same outputs: the key does not depend on which provider or model served, so a replay finds the entry whatever happened live. The served provider and model are recorded for people and `--diff`; they are not part of the lookup.
- Cache format: the new fields (such as who served the response) are optional when read, and lines stay at cache format version 1 (Decision 01.11): lines without them, including all of `ci/baseline.jsonl`, must still parse, and binaries built before this item must still read this item's caches rather than refuse them (item 01, AC10).
- Topological sort and cycle rejection are untouched.

## Risks and catches

- Recording "served by" needs a public API change: `NodeExecutor::execute` returns only `Result<String, NodeError>` (`src/engine/mod.rs:18-28`) and `ResponseCache::put` takes only key, node ID and response (`src/replay/mod.rs:107`), so neither `CachedExecutor` (`src/replay/mod.rs:181-182`) nor the TUI's `RecordingExecutor` (`src/ui/runner.rs:147-148`) can learn which provider answered. Decision 03.6 accepts the breaking change because nothing is published; it must land before item 06 freezes the API.
- With `model_overrides`, a later replay returns a different model's answer for the requested one. That is correct for determinism but must stay visible (AC3, AC10, AC12).
- A failover response is cached, so later runs with the same cache also return it instead of retrying the primary; a live run refuses an existing cache file (`src/main.rs:309-320`), which limits this to `--replay` and the TUI's replay mode.
- The TUI's `RecordingExecutor` writes cache lines itself (`src/ui/runner.rs:139-148`); it must record the served provider and model too.
- A slow (not hanging) primary still shrinks the fallback's share: under the default budget with two providers, A's first two 503 answers taking 19 s each leave about 21 s; A's third attempt is capped at about 10 s (half of what remains) and is cut there, leaving B about 10 s. R1 keeps a share of the budget for later providers but does not reserve a fixed amount; `attempt_timeout_ms` on the primary is the lever for that.
- `Dag` rejects unknown fields (`src/config/mod.rs:13-15`), so a pipeline using `[providers.*]`, `default_provider`, a node `providers` list or `model_overrides` fails to load in older binaries.
- The toml crate does not preserve table order by default and the config module uses `HashMap` (`src/config/mod.rs:5`); this is why the default provider is named explicitly (Decision 03.9) rather than taken as the first table.
- The `model` string today mixes provider and model (`openai:auto`, `src/config/mod.rs:39`), and the planner always emits `openai:auto` (`src/planner.rs:19`). Whether a `model_overrides` value carries the same `openai:` prefix is a format detail for the How; AC10 only fixes which model name reaches the provider.
- `--strict`'s exact non-zero exit code is left to the How; AC2 checks only that it is not 0.

## Decisions

Recorded from the person's answers on 2026-12-18.

- **03.1 Provider list:** named providers defined at pipeline level, for example `[providers.primary]`. Each node may list an ordered fallback, for example `providers = ["primary", "backup"]`. (Revised by R2 and 03.9: "nodes without a list use the first provider" became the default-provider rule.)
- **03.2 Failover trigger:** fail over on connection errors, timeouts, and 429 or 5xx after item 02's retries are used up. Never on 401, 403 or other 4xx errors. (Revised by R1: a timeout is not retried and goes straight to the next provider; by 03.11: an over-budget `Retry-After` also fails over at once; and by 03.13: so does a backoff that would end past the deadline.)
- **03.3 Model:** by default a fallback must serve the same model name. A different model is allowed only when the node opts in explicitly (03.10).
- **03.4 Scope:** OpenAI-compatible endpoints only.
- **03.5 Exit status:** exit 0 and print a warning naming the node and the provider that served it. A `--strict` flag makes a failover exit non-zero.
- **03.6 API change:** a breaking change to `NodeExecutor` is acceptable, because nothing is published yet. Item 03 must land before item 06.
- **R1 Per-attempt cap and timeouts (revision of 02.7 and 03.2; cap revised 2026-12-18 after review):** each attempt is capped at the node's remaining budget divided by the number of providers not yet tried, counting the current one. With one provider an attempt gets the whole remaining budget, as today. A provider entry may set `attempt_timeout_ms` to override the computed cap, never beyond the node's deadline. A timeout is never retried on the same provider: it goes straight to the next provider. Retries on the same provider are only for connection errors, 429 and 5xx. With the default 60 s budget and two providers, a hanging primary is cut at 30 s and leaves the fallback 30 s. The earlier fixed 20 s cap was dropped because responses are not streamed and a healthy long generation can exceed 20 s.
- **R2 One schema (revision of 02.1 and 03.1):** `[provider]` is shorthand for a single provider named `default`. `[providers.<name>]` is the full form. Using both in one file is a validation error. Item 02 implements only the shorthand; item 03 adds the full form without breaking it.
- **03.8 Retry settings:** they belong to each provider entry; anything omitted takes the defaults from 02.3. `attempt_timeout_ms` (R1) is one of them.
- **03.9 Default provider:** with a single provider, it is the default. With several, a top-level `default_provider = "<name>"` is required, and its absence is a validation error. Table order is not relied on.
- **03.10 Fallback model name:** a per-node table, `model_overrides = { <provider> = "<model>" }`. An entry there is the opt-in from 03.3. The cache key keeps the requested model, and the served model is recorded separately.
- **03.11 Over-budget `Retry-After` (answered 2026-12-18, revises 02.10; same decision as 02.12):** an over-budget `Retry-After` ends that provider's turn, not the node. If another provider is left, fail over to it straight away. Only when no provider is left does the node fail, with `NodeError::ProviderError`, not `Timeout`. The message names the provider, the status and the `Retry-After` value, e.g. "primary: 429, Retry-After 3600 s exceeds remaining budget 55 s".
- **03.12 `DAG_AGENT_BASE_URL` with named providers (answered 2026-12-18):** it overrides the `base_url` of the default provider only: the `[provider]` shorthand's `default`, or the one named by `default_provider`. Fallback providers are never overridden. Per-provider environment variables are a non-goal. The same rule covers `plan --refine`.
- **03.13 Backoff past the deadline (answered 2026-12-18):** fail over at once. A computed backoff that would end past the node's deadline ends that provider's turn, exactly like an over-budget `Retry-After` (03.11). Only when no provider is left does the node fail, with `NodeError::ProviderError` naming each provider and why its turn ended.
- **03.14 Cache format version (answered 2026-12-18, Decision 01.11):** this item adds only optional fields to cache lines and stays at format version 1.

## Open questions

None.

## How

_Left empty until Status is `Approved`._
