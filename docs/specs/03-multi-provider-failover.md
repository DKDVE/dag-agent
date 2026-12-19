# 03 — Multi-provider failover

**Status:** Ready to merge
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

- [x] AC1 — With the default `timeout_ms = 60000`, providers A then B listed for a node, and A answering every request with 503, the node is served by B and the run exits 0; A receives exactly 3 requests (item 02's default attempt count), B receives 1. The same counts hold when A answers 429 or refuses the connection. When every request to A hangs, A receives exactly 1 request, abandoned at 30 s (60 s budget / 2 providers not yet tried) and not retried, and B is called with the remaining 30 s and serves the node; B's own attempt is capped at those 30 s (1 provider left). With `attempt_timeout_ms = 10000` on A's entry, A's hang is abandoned at 10 s and B gets 50 s. With three providers A, B and C all hanging, each attempt is cut after 20 s (at t = 20, 40 and 60 s), and the node fails at t = 60 s with `NodeError::Timeout` naming A, B and C. (checked by: `tests/failover.rs::falls_over_to_next_provider`, one case each for 503, 429 and refused connection; `tests/failover.rs::hang_goes_straight_to_next_provider`, `tests/failover.rs::attempt_timeout_ms_on_primary`, `tests/failover.rs::cap_splits_budget_across_three_providers`; two mock servers with request counters, under `tokio::time::pause`)
- [x] AC2 — After a failover, stderr contains exactly one warning line for that node naming the node and the provider that served it (B), and the exit code is 0. With `--strict`, the same run exits non-zero. A run with no failover prints no such warning and exits 0 with or without `--strict`. (checked by: `tests/failover.rs::failover_warns_and_exits_zero`, `tests/failover.rs::strict_fails_on_failover`, `tests/failover.rs::strict_is_silent_without_failover`)
- [x] AC3 — The cache line for that node is stored under the key of the node's *requested* model and records the provider and the model that served it. (checked by: `tests/failover.rs::cache_records_requested_key_and_served_by`)
- [x] AC4 — A `--replay` of that cache with both mock servers running prints the same output as the live run, byte for byte, and both servers' request counters stay at 0. (checked by: `tests/failover.rs::failover_response_replays_offline`)
- [x] AC5 — When every provider in the list fails with errors (not by running out of budget), the node fails with `NodeError::ProviderError` whose message lists each provider tried and its last error. When the last provider's attempt instead hits its cap (Decision R1), the node fails with `NodeError::Timeout` naming the attempts and providers, as a single provider does in item 02's AC9. (checked by: `tests/failover.rs::all_providers_failing_is_reported`, `tests/failover.rs::all_providers_hanging_is_timeout`, the latter with A and B both hanging under the default 60 s budget and `tokio::time::pause`: A is cut at t = 30 s, B at t = 60 s, and the node fails at t = 60 s)
- [x] AC5a — Over-budget `Retry-After`: with A answering `429` with `Retry-After: 3600` and the default budget, A receives exactly 1 request, B is called at once (no sleep) and serves the node, and the run exits 0 with the failover warning of AC2. When B also answers that way, the node fails with `NodeError::ProviderError` whose message names each provider, its status, the `Retry-After` value and the remaining budget, e.g. `primary: 429, Retry-After 3600 s exceeds remaining budget 55 s`. (checked by: `tests/failover.rs::over_budget_retry_after_fails_over`, `tests/failover.rs::over_budget_retry_after_on_all_providers`, under `tokio::time::pause`)
- [x] AC5b — Exhausted quota (Decision P2): with A answering `429` with body `{"error":{"code":"insufficient_quota"}}`, A receives exactly 1 request (no retry on A), B is called at once and serves the node, and the run exits 0 with the failover warning of AC2. When every provider answers that way, the node fails with `NodeError::ProviderError` whose message names each provider and the code, e.g. `all providers failed: primary: 429 insufficient_quota (quota exhausted); backup: 429 insufficient_quota (quota exhausted)`; with a single provider the message is item 02's, `default: 429 insufficient_quota (quota exhausted)`. (checked by: `tests/failover.rs::quota_exhausted_fails_over`, `tests/failover.rs::quota_exhausted_on_all_providers`)
- [x] AC6 — When A answers 400, 401, 403 or 404, the node fails with `NodeError::ProviderError` naming A, and B receives 0 requests. (checked by: `tests/failover.rs::client_errors_do_not_fail_over`, one case per status)
- [x] AC7 — Default provider: a node with no `providers` list uses the default provider. With exactly one provider defined (as `[provider]` or as one `[providers.<name>]`), that provider is the default. With two or more, the top-level `default_provider = "<name>"` selects it, and a file without it fails `--validate` with an error naming `default_provider`. A `default_provider` or a node `providers` entry that names an undefined provider fails `--validate` naming it. (checked by: `tests/failover.rs::single_provider_is_default`, `tests/failover.rs::default_provider_selects`, `tests/failover.rs::missing_default_provider_is_rejected`, `tests/failover.rs::unknown_provider_name_is_rejected`)
- [x] AC8 — One schema: a file that has both `[provider]` and `[providers.<name>]` fails `--validate` with an error naming both. A file with only `[provider]` loads and behaves as in item 02, with the provider named `default`. (checked by: `tests/failover.rs::shorthand_and_full_form_together_are_rejected`, `tests/failover.rs::shorthand_still_works`)
- [x] AC9 — Retry settings per provider: with A's entry setting 5 attempts and B's entry setting none, A receives exactly 5 requests and B uses item 02's defaults (3 attempts, 500 ms base, 8 s cap). (checked by: `tests/failover.rs::retry_settings_are_per_provider`)
- [x] AC10 — Model overrides: without a `model_overrides` entry, every provider in the node's list receives the node's own model name. With `model_overrides = { B = "<model>" }` on the node, B receives `<model>`, A still receives the node's model, the cache key is that of the node's requested model, and the cache line records B and `<model>` as provider and served model. A `model_overrides` key that names a provider not in the node's list fails `--validate`. (checked by: `tests/failover.rs::same_model_without_override`, `tests/failover.rs::override_serves_other_model`, `tests/failover.rs::override_for_unlisted_provider_is_rejected`)
- [x] AC11 — A pipeline that defines no providers (every existing pipeline) behaves exactly as before: same keys, same cache lines apart from the optional new fields, and `ci/baseline.jsonl` replays to `ci/expected.txt`. (checked by: `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged; the CI replay, `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0 (`.github/workflows/dag-agent.yml:15-16`))
- [x] AC12 — `--diff` between a run served by A and one served by B for the same node shows the response diff and names the serving provider on each side. (checked by: `tests/failover.rs::diff_names_serving_provider`)
- [x] AC12a — `DAG_AGENT_BASE_URL` overrides the `base_url` of the default provider only: the `[provider]` shorthand's `default`, or the provider named by `default_provider`. With providers `primary` (default) and `backup`, the variable set to a third mock, and `primary` failing with 503: `primary`'s requests go to the third mock, and `backup`'s go to `backup`'s own `base_url`. (checked by: `tests/failover.rs::env_overrides_default_provider_only`)
- [x] AC13 — The node's single time budget (item 02, Decision 02.4) covers all providers: with `timeout_ms = 500` and both A and B always answering 503, the node fails within 500 ms + 100 ms of paused time. Each attempt on A is capped at half of what remains (250 ms for the first), and B's at all that remains. When the next computed backoff on A would end past the deadline, A's turn ends without sleeping and B is called at once, so B receives at least 1 request; when B's turn ends the same way, the node fails with `NodeError::ProviderError` naming each provider and why its turn ended (e.g. `primary: 503, backoff 412 ms exceeds remaining budget 230 ms`) (Decision 03.13). When the budget runs out during an attempt, the error is `NodeError::Timeout` naming the attempts made and the providers they went to (Decision 02.11). (checked by: `tests/failover.rs::budget_covers_all_providers`, with item 02's injected random source set so A's next backoff ends past the deadline, under `tokio::time::pause`)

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

Line numbers below are from `master` at `baf38cb`. The approved What, Why, Constraints and Risks cite `bcdc7d1`, where they were written; that text is left as approved. At `baf38cb` those places are: `openai:`-only validation `src/config/mod.rs:193-204`; `openai:auto` `:151`; `unsupported provider` `src/nodes/llm.rs:220-223`; the single endpoint `src/nodes/llm.rs:39`, `:93`, `:188`; the model in the key `src/replay/mod.rs:185`, called with `spec.agent.model` at `:218`; `put` `:318`; `CachedExecutor` `:390-403` (hit `:397-398`, put `:401`); `NodeExecutor` `src/engine/mod.rs:48-60`; `RecordingExecutor` `src/ui/runner.rs:138-156` (put `:153`); refusal of an existing cache `src/main.rs:286-290`.

**Correction to Risks (Decision P3).** The Risks bullet that says a pipeline using a node `providers` list or `model_overrides` "fails to load in older binaries" is right only for `[providers.*]` and `default_provider`, which `Dag`'s `deny_unknown_fields` refuses (`src/config/mod.rs:14`). The node fields sit in the flattened `AgentSpec`, which older binaries silently ignore; P3 accepts that.

### What item 02 already provides

- `call_with_retries` (`src/nodes/retry.rs:232`) already takes `providers_left` and caps each attempt at `remaining / providers_left`, or at `attempt_timeout_ms` (never past the deadline). The executor passes `providers_left: 1` (`src/nodes/llm.rs:190`). R1's arithmetic needs no new code: only the count changes.
- An over-budget `Retry-After` and a backoff past the deadline already end the turn with `NodeError::ProviderError` (`src/nodes/retry.rs:302-318`). The `Retry-After` wording is exactly AC5a's. The backoff wording is `primary: 1 attempt made, last: HTTP 503; backoff 0.5 s exceeds remaining budget 0.5 s`, in seconds. That carries everything AC13's example names, so it is kept, and the AC13 test asserts this real string. An attempt that hits its cap ends with `NodeError::Timeout` and is not retried.
- The engine passes the node's deadline down as a task-local (`engine::deadline_for`), so one `Instant` bounds every provider of a node, and an executor that stops at it is polled before the engine's guard. Item 03 keeps that.
- `CacheEntry` has no `deny_unknown_fields`, and `src/replay/mod.rs::tests::get_ignores_unknown_fields` (`:738`) proves that unknown fields are ignored. So a line with a new optional field still reads in binaries built before this item (item 01 AC10, Decision 03.14).

### Design

**1. Schema (`src/config/mod.rs`).**

| Where | New field | Type | Notes |
|---|---|---|---|
| `Dag` | `providers` | `Option<BTreeMap<String, ProviderSpec>>` | `[providers.<name>]`. A `BTreeMap` keeps error messages and `--validate` output in a fixed order. Table order is never used (Decision 03.9). |
| `Dag` | `default_provider` | `Option<String>` | top level |
| `AgentSpec` | `providers` | `Vec<String>` | `#[serde(default, skip_serializing_if = "Vec::is_empty")]`. Empty means "the default provider". |
| `AgentSpec` | `model_overrides` | `BTreeMap<String, String>` | `#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]` |

The two node fields go on `AgentSpec`, next to `model`, because they say where the agent's calls go. `AgentSpec` is flattened into the node, so in TOML they sit on the node as AC1 and AC10 write them. An override value has the same form as `model`, `openai:<model-name>`, and is checked by the same rule: `NodeSpec::validate_model` (`src/config/mod.rs:194-195`) is split into a `&str` check shared by `model` and every `model_overrides` value. That settles the format question in Risks: a value is a whole model string, and `parse_model` strips the prefix as it does for `model`.

New `Dag` helpers, used by validation and by the provider set (2):
- `Dag::provider_names(&self) -> Vec<&str>`: the names of the defined providers. That is `["default"]` for `[provider]` or for a file with no provider section, and otherwise the keys of `providers`.
- `Dag::default_provider_name(&self) -> Option<&str>`: the single name, or `default_provider`.
- `AgentSpec::route<'a>(&'a self, default: &'a str) -> Vec<(&'a str, &'a str)>`: `(provider, model)` in order. It is `providers`, or `[default]` when the list is empty, and each model is the override, or else `model`.

Validation in `Dag::validate`, in this order. Each rule is a load-time error, so `--validate` reports it:

| Rule | Error | AC |
|---|---|---|
| `provider` and `providers` both set | new `ConfigError::ConflictingProviderSections`: ``use either [provider] or [providers.<name>], not both`` | AC8 |
| `providers` set but empty | `ConfigError::InvalidProvider { provider: "providers", reason: "defines no provider" }` | — |
| a provider name not matching `[A-Za-z0-9_-]+` | `InvalidProvider { provider: <name>, reason: "name may only contain letters, digits, `_` and `-`" }`. This keeps names readable in error and warning lines. | — |
| each entry's settings | the existing `ProviderSpec::validate`, now given the entry's name, so the message says ``provider `backup`: max_attempts must be at least 1`` | AC9 |
| two or more providers and no `default_provider` | new `ConfigError::MissingDefaultProvider { defined: Vec<String> }`: ``default_provider is required when several providers are defined (backup, primary)`` | AC7 |
| `default_provider` names no defined provider | new `ConfigError::UnknownProvider { setting: "default_provider", name }`: ``default_provider names undefined provider `ghost` `` | AC7 |
| a node `providers` entry names no defined provider | `UnknownProvider { setting: format!("node `{id}`: providers"), name }` (`setting: String`) | AC7 |
| a name listed twice in one node's `providers` | new `ConfigError::InvalidRoute { node, reason }`: ``node `a`: provider `primary` is listed twice`` | — |
| a `model_overrides` key naming the node's first provider (`route[0]`) | `InvalidRoute`: ``node `a`: model_overrides names `primary`, the node's first provider; set `model` instead`` (plan question P4) | AC10 |
| a `model_overrides` key not in the node's route | `InvalidRoute`: ``node `a`: model_overrides names `backup`, which is not in the node's providers`` | AC10 |
| a `model_overrides` value not of the form `openai:<name>` | `InvalidRoute`: ``node `a`: model_overrides value for `backup` must have the form openai:<model-name>, got `x` `` | — |

`default_provider` and a node `providers = ["default"]` are accepted with `[provider]` or with no provider section, since the name `default` exists there. `ProviderSpec::check_base_url(url, setting)` becomes `check_base_url(provider: &str, url: &str, setting: &str)`, so a bad `base_url` on `backup` names `backup`. It no longer always says `default`.

`Planner::validate` (`src/planner.rs:106`) refuses `[providers.<name>]` as well as `[provider]`. Item 02's Decision P2 applies unchanged: a generated file must not be able to set `base_url` and `api_key_env`. `ConfigError::GeneratedProvider` gains a `section: &'static str` field. It displays as ``generated pipelines may not set {section}; add the {section} section to the saved file by hand``, which is byte-identical to today's text for `[provider]`. A generated `default_provider`, node `providers` list or `model_overrides` is left alone. Without a provider section, each can only name `default` or fail validation.

**2. The provider set (`src/nodes/provider.rs`).** New public `ProviderSet`:

```rust
#[derive(Clone, Debug)]
pub struct ProviderSet { providers: BTreeMap<String, Provider>, default: String }

impl ProviderSet {
    pub fn from_config(dag: &Dag, env: EnvLookup<'_>) -> Result<Self, ConfigError>;
    pub fn from_env(dag: &Dag) -> Result<Self, ConfigError>;
    pub fn get(&self, name: &str) -> Option<&Provider>;
    pub fn default_provider(&self) -> &Provider;
    pub fn iter(&self) -> impl Iterator<Item = &Provider>;   // name order
    pub fn len(&self) -> usize;
    pub fn is_empty(&self) -> bool;                           // always false; for clippy's len_without_is_empty
    pub fn with_api_key(self, key: impl Into<String>) -> Self; // every provider; for tests and library users
    pub fn check(&self) -> Result<(), ConfigError>;           // every provider's base URL
}
impl From<Provider> for ProviderSet { /* a set of one, which is also the default */ }
```

- `from_config` resolves each `ProviderSpec` with its own name and defaults (Decision 03.8). `DAG_AGENT_BASE_URL` applies to the default provider only (Decision 03.12, AC12a). Internally, `resolve_base_url(spec, env)` gains a `use_env: bool`, and only the default provider passes `true`. Every provider follows item 02's key rules on its own: `api_key_env`, otherwise `DAG_AGENT_API_KEY`, with the legacy fallback only when `api_key_env` is unset. `from_config` returns a `Result` because a `Dag` built in code skips `Dag::validate`. A missing default is then a `ConfigError::UnknownProvider`, not a panic.
- `Provider` gains a private `name` setter, used by `from_config`. `Provider::from_config(spec, env)` keeps its meaning: one provider named `default`, with the environment override. So item 02's callers and tests are unchanged.

**3. The executor answers with who served (`src/engine/mod.rs`): the API change in Decision 03.6.**

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct NodeResponse { pub output: String, pub served_by: Option<ServedBy> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ServedBy {
    pub provider: String,
    pub model: String,       // the whole model string sent, e.g. "openai:auto"
    #[serde(default)]
    pub fallback: bool,      // not the first provider of the node's route
}
```

`NodeExecutor::execute` returns `Result<NodeResponse, NodeError>`. `ServedBy::new(provider, model, fallback)` builds one. Constructors are `NodeResponse::new(output)` (no `served_by`) and `NodeResponse::served(output, ServedBy)`, plus `From<String>`. They exist because `#[non_exhaustive]` stops other crates from writing the struct literal, which lets item 06 add fields later. `run_node` keeps `NodeOutput { node_id, output }` unchanged and takes `.output`. The engine does not need `served_by`, and leaving `NodeOutput` alone avoids churn in every caller of `engine::execute`. `served_by` is `None` from `MockNodeExecutor`, from the TUI's `OfflineExecutor`, and from `CachedExecutor` on a hit, where nothing was served live. Every implementation is updated: 6 in `src/`, 2 in engine unit tests, and 5 in `tests/` (e2e, per_node_hashing, planner, replay, ui). `tests/nodes.rs` and `tests/provider_retries.rs` only change `AgentSpec` literals and read `.output`. `Planner::generate_dag` reads `.output`.

**4. Failover (`src/nodes/retry.rs`, `src/nodes/failover.rs` new, crate-private).**

- `classify` gets a third outcome, `Failure::EndTurn(NodeError)`. It is used for item 02's quota-exhausted 429. Item 02's P3 note says item 03 ends that provider's turn and fails over at once, and 03.2 allows 429. `src/nodes/retry.rs::tests::quota_code_classification` changes from `Fatal` to `EndTurn` (Decision P2, AC5b). Every other classification stays as it is. 400, 401, 403, 404 and other 4xx stay `Fatal` (AC6), and so do errors that are not HTTP errors (`MaxTurns`, a reply that is not valid JSON).
- `call_with_retries` returns `Result<T, TurnEnd>`. It has two variants. `TurnEnd::Fatal(NodeError)` ends the node. `TurnEnd::Over { error: NodeError, attempts: u32 }` ends this provider's turn, for any of these reasons: retries used up, an over-budget `Retry-After`, a backoff past the deadline, an exhausted quota, or the attempt cap hit (R1, `NodeError::Timeout`). "Ended by its cap" is `matches!(error, NodeError::Timeout(_))` in `Over`. The message strings do not change. "Budget ran out before the attempt" becomes `TurnEnd::Exhausted { error: NodeError, attempts: u32 }`, keeping item 02's message for the single-provider case. It normally happens only on a later provider (a late wake-up from a backoff sleep can also cause it on the first), when an earlier provider's `attempt_timeout_ms` reached the deadline (R1 allows that). `call_with_failover` treats it as the end of the route and reports the aggregate `Timeout` below, so the earlier providers are named (Decision 02.11). With a single provider, it returns that `error` unchanged. Nothing is awaited between one provider's turn and the next, so when an earlier provider's `attempt_timeout_ms` reaches the deadline, `call_with_failover` returns its aggregate `Timeout` in the same poll and the engine's guard, firing at the same instant, cannot win.
- `call_with_failover` works at two levels. For each provider it runs a per-turn `setup(&Provider, model) -> Result<(secret, attempt closure), NodeError>`: check the base URL, read the key, build the client and agent. A setup error is Fatal. The attempt closure returns `Result<T, PromptError>` and goes to `call_with_retries` with that turn's `secret`. `call_with_failover` walks the route in order. For provider `i` of `n`, it calls `call_with_retries` with `providers_left = n − i` and the same deadline. `Ok` returns the value with `ServedBy { provider, model, fallback: i > 0 }` and the list of earlier turns `(provider, message)`. On `Fatal` it returns at once. When there were earlier turns, their messages come first, as in ``primary: 3 attempts failed, last: HTTP 503; backup: 401 …``, so no failure is hidden. On `Over` it records the message and moves to the next provider. When the route is used up:
  - One provider: return its error unchanged. That is item 02's behaviour and messages (AC11).
  - Several providers, and the last turn ended by its cap or by `Exhausted`: `NodeError::Timeout`, e.g. ``no reply within 30000 ms on attempt 1 on provider `backup`; 2 attempts made: `primary` 1, `backup` 1`` (AC1's three hanging providers, AC5, AC13). The `Exhausted` form is ``time budget ran out before attempt 1 on provider `backup`; 1 attempt made: `primary` 1, `backup` 0``. The attempt count per turn is carried in `TurnEnd`.
  - Several providers, otherwise: `NodeError::ProviderError`, e.g. ``all providers failed: primary: 429, Retry-After 3600 s exceeds remaining budget 55 s; backup: 429, Retry-After 3600 s exceeds remaining budget 55 s`` (AC5, AC5a, AC13).
- `RigNodeExecutor` holds a `ProviderSet` instead of a `Provider`. `with_provider(Provider)` stays, as a set of one. There is a new `with_providers(ProviderSet)`. `provider()` returns the default, and a new `providers()` returns the set. Per node, `execute` builds `spec.agent.route(default)`. A route name missing from the set becomes `NodeError::ValidationError("provider `x` is not configured")`. That is possible only when the TUI reloads a file that defines a new provider (7) or when a library user passes a set that does not match. Next, `parse_model` runs on every model of the route before any call, and the attempt closure is run per provider. That closure checks the provider's base URL, reads its key (a missing key is `Fatal`: it is configuration, not an outage), builds that provider's client and agent with that provider's model, and runs the prompt. A key is read only when its provider's turn starts, so an unused fallback needs no key in the library path. `main` still checks every key before a live run (6). Each key read is kept, and every error, retry reason and failover reason passes through `redact` with each of them (item 02's Decision B4, now per provider).
- The response's `FinishReason::Length` check stays after the call. A cut-off reply is a `BudgetExhausted` error and does not fail over.

**5. Telling people (`src/nodes/retry.rs`, `src/main.rs`).** `RetryObserver` gains a provided method, `fn on_failover(&self, _event: &FailoverEvent) {}`. Adding it is not a breaking change. `FailoverEvent { node_id, served_by: String, failed: Vec<(String, String)> }`, where each pair is the provider name and its turn's message with a leading `<name>: ` stripped when present. A turn ended by its cap is shown as `no reply within 30000 ms`, without item 02's `… made on provider `<name>`` tail, so the line names each provider once. `FailoverEvent` is public and `#[non_exhaustive]`, and it is sent once, when a node succeeds on a fallback. Its `Display` is one line:

```text
warning: node `writer` was served by fallback provider `backup` after `primary` failed (3 attempts failed, last: HTTP 503)
```

With several failed providers they are listed in order, separated by `, `. `main` always installs an observer now. `StderrEvents { verbose, failovers: AtomicUsize }` prints retry lines only under `--verbose`, as today. It always prints the failover line and counts it. That is AC2's "exactly one warning line" and "no such warning without failover".

`--strict` (new flag; `conflicts_with_all` `--validate`, `--diff` and `--ui`; the `plan` subcommand already refuses top-level flags through `args_conflicts_with_subcommands`, `src/main.rs:29`). The run goes on to the end, so the cache records every answer and stdout gets the outputs as usual. If the count is above 0, `main` then prints ``error: --strict: 1 node was served by a fallback provider`` and exits with code **3**. That keeps it apart from 1 (an error, or `--diff` finding differences) and 2 (clap's usage errors). Decision P1. Without failover, `--strict` changes nothing (AC2).

**6. Run checks (`src/main.rs:263`, `:275`).** `main` builds `ProviderSet::from_env(&dag)` in place of `Provider::from_env(dag.provider.as_ref())` (`:127`). `check_run_mode` checks every provider in the set: base URL, then key. That is all defined providers, not only those some node lists, because any of them could be reached once a node fails over. When the set has more than one provider, the message names the provider: ``MY_BACKUP_KEY not set (provider `backup`). Export it to run live LLM calls.`` With one provider the message is unchanged. `warn_legacy_key` prints at most one line per run, whatever the number of providers on the legacy variable. The `--ui` branch (`src/main.rs:128-132`) also uses the set: `set.check()` and at most one legacy warning. `plan` keeps `Provider::from_env(None)`; Decision 03.12's note on `plan --refine` belongs to item 04.

**7. TUI (`src/ui/`).** `ui::run` builds the set with `ProviderSet::from_env(&dag)` (`src/ui/mod.rs:64`). The reload check (`:378`) compares `provider`, `providers` and `default_provider`, and keeps the message ``Provider settings apply after restarting the TUI.``. A node's `providers` and `model_overrides` are read when the node runs, so they apply at once. `Progress::Finished` carries `Result<NodeResponse, NodeError>`. `NodeRun` gains `pub served_by: Option<String>`, which is set when `served_by.fallback`. The output panel shows ``Served by: backup (fallback)`` above the output. `RecordingExecutor` passes the `NodeResponse` to `put` (Risks: it writes cache lines itself).

**8. Cache (`src/replay/mod.rs`).** `CacheEntry` gains `served_by: Option<ServedBy>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`). `ResponseCache::put(key, response: &str)` becomes `put(key, response: &NodeResponse)` and writes `served_by` when there is one. The key is still built only by `key_for`, from `spec.agent.model`, the *requested* model (AC3, AC10). `get` still returns the response text. A live line from `RigNodeExecutor` now always carries `served_by`, including `{"provider":"default","model":"openai:auto","fallback":false}` for a pipeline with no provider section. AC11 allows "the optional new fields". A line looks like:

```json
{"version":1,"key":"…","node_id":"writer","response":"…","ts":"…","components":{…},"upstream":{…},"served_by":{"provider":"backup","model":"openai:auto","fallback":true}}
```

**9. `--diff` (`src/diff.rs:197`).** When either entry has `served_by`, the unified-diff headers become ``writer (run 1, served by `primary`)`` and ``writer (run 2, served by `backup`)``. A side without it shows ``served by unknown``. Without `served_by` on either side the headers are unchanged, so item 01's diff tests stand (AC12).

### Files touched

| File | Change |
|---|---|
| `src/config/mod.rs`, `src/config/error.rs` | `Dag::{providers, default_provider}`, `AgentSpec::{providers, model_overrides}`, helpers, validation, `check_base_url` takes a name; 4 new `ConfigError` variants, `GeneratedProvider { section }`; unit tests |
| `src/planner.rs` | refuses `[providers.*]`; reads `.output` |
| `src/engine/mod.rs` | `NodeResponse`, `ServedBy`, trait return type, `run_node`; test executors |
| `src/nodes/provider.rs` | `ProviderSet`, per-provider name, env override for the default only |
| `src/nodes/retry.rs` | `Failure::EndTurn`, `TurnEnd`, `FailoverEvent`, `RetryObserver::on_failover` |
| `src/nodes/failover.rs` | new: `call_with_failover`, aggregate errors; unit tests and proptest |
| `src/nodes/llm.rs` | holds `ProviderSet`, routes per node, per-provider client, model and key |
| `src/nodes/mock.rs`, `src/nodes/mod.rs` | return type; exports |
| `src/replay/mod.rs` | `CacheEntry::served_by`, `put` signature, `CachedExecutor` |
| `src/ui/mod.rs`, `src/ui/runner.rs`, `src/ui/state.rs`, `src/ui/widgets.rs` | provider set, reload check, `served_by` on `NodeRun` and in the output panel, `RecordingExecutor` |
| `src/main.rs` | `ProviderSet`, `--strict`, `StderrEvents`, checks for every provider |
| `src/diff.rs` | headers name the serving provider |
| `tests/common/mod.rs` | new: item 02's `MockServer` and `FakeTransport` moved out of `tests/provider_retries.rs`, unchanged apart from two additions: the fake routes by base URL, with one script and one request log per endpoint (it already has `Hang`); and both record each request's JSON body, so tests can read its `model` field |
| `tests/failover.rs` | new: every test named in the ACs |
| `tests/provider_retries.rs` | uses `tests/common`; `NodeSpec` literals |
| `tests/e2e.rs`, `tests/planner.rs`, `tests/replay.rs`, `tests/ui.rs`, `tests/per_node_hashing.rs`, `tests/nodes.rs` | executor return type, `AgentSpec` literals |
| `README.md` | "Provider and retries" gains a failover example, `default_provider`, `model_overrides`, `--strict`; exit code 3 for `--strict` documented next to `--diff`'s exit code 1 (the flags table, `README.md:22`, and the `--diff` paragraph, `README.md:122`) (Decision P1); `README.md:85` rewritten so an exhausted quota and a backoff past the budget end that provider's turn; the `--diff` example (`:111-112`) shows the serving provider; `README.md:80` says the default cap is the remaining budget divided by the providers not yet tried (R1); Project Structure gains `src/nodes/failover.rs` and `tests/failover.rs`; roadmap row |

Not touched: `ci/`, `bench/`, `benches/`, `Cargo.toml`, the topological sort.

**Public API changes** (all accepted by Decision 03.6; must land before item 06):
- Breaking:
  - `NodeExecutor::execute` returns `NodeResponse`.
  - `ResponseCache::put` takes `&NodeResponse`.
  - `ProviderSpec::check_base_url` takes the provider name.
  - `ConfigError::GeneratedProvider` gets a field, and `ConfigError` gets new variants.
  - New public fields on `Dag`, `AgentSpec` and `ui::NodeRun`.
- Additive:
  - `CacheEntry::served_by` (`CacheEntry` is already `#[non_exhaustive]`)
  - `engine::{NodeResponse, ServedBy}`, `ServedBy::new`
  - `nodes::{ProviderSet, FailoverEvent}`
  - `RetryObserver::on_failover`
  - `RigNodeExecutor::{with_providers, providers}`
  - `Dag::{provider_names, default_provider_name}`
  - `AgentSpec::route`

Every new item gets a `///` comment.

### Test plan

Doubles: real-time tests use the `MockServer` from `tests/common`, with `backoff_base_ms = 1`, and they count requests. Every test that measures time uses the `FakeTransport` under `#[tokio::test(start_paused = true)]`, routed by base URL so that "server A" and "server B" each have a request counter. AC1 says "two mock servers … under `tokio::time::pause`". Item 02's Test plan explains why real sockets are not used under a paused clock, so the paused cases use the fake. `fake_and_mock_agree` (item 02) keeps the two in step. Binary tests clear `DAG_AGENT_BASE_URL`, `DAG_AGENT_API_KEY` and `FREELLMAPI_API_KEY`, as item 02's helpers do. Times are compared with 1 ms tolerance.

| AC | Tests (all in `tests/failover.rs` unless a path is given) |
|---|---|
| AC1 | `falls_over_to_next_provider`: three cases. Real mocks: A always 503 → A 3, B 1, `Ok` served by B. A 429 (no `Retry-After`) → the same. A a closed port: this case runs entirely on the fake transport, routed by URL, because one executor has one transport (A answers `Error::transient`, as in item 02's AC3, since no test rebinds a released port) → A 3, B 1. `hang_goes_straight_to_next_provider`: fake, paused, default budget; A's single request is cut at t = 30 s, and B gets its request at t = 30 s and answers. `attempt_timeout_ms_on_primary`: A cut at 10 s; B's cap observed as 50 s (B hangs and is cut at t = 60 s in a second case). `cap_splits_budget_across_three_providers`: cuts at t = 20, 40, 60 s; `NodeError::Timeout` naming `` `a` ``, `` `b` ``, `` `c` ``. |
| AC2 | binary, real mocks: `failover_warns_and_exits_zero` (exactly 1 stderr line starting `warning: node`, containing the node ID and `` `backup` ``; exit 0); `strict_fails_on_failover` (exit 3, stdout still has the outputs); `strict_is_silent_without_failover` (A healthy: exit 0, no `warning:` with and without `--strict`) |
| AC3 | `cache_records_requested_key_and_served_by` (binary; the line's `key` equals `ResponseCache::key_for(spec, …)` of the requested model; `served_by` is `{"provider":"backup","model":"openai:auto","fallback":true}`) |
| AC4 | `failover_response_replays_offline` (binary, the AC3 cache, `--replay`, fresh mocks started for the replay: stdout byte-identical to the live run; both fresh counters stay at 0) |
| AC5 | `all_providers_failing_is_reported` (A 503, B 500: `ProviderError` starting `all providers failed: ` and naming both with their last errors); `all_providers_hanging_is_timeout` (fake, paused: cuts at 30 and 60 s, `Timeout` at t = 60 s) |
| AC5a | `over_budget_retry_after_fails_over` (fake, paused: A 1 request, B's request at t = 0, `Ok`; the observer gets one `FailoverEvent`); `over_budget_retry_after_on_all_providers` (the exact message, as in 4) |
| AC5b | `quota_exhausted_fails_over` (real mocks: A answers 429 `insufficient_quota`, A 1 request, B 1 request, `Ok` with `served_by.fallback`; the binary `quota_exhausted_warns` checks the one warning line and exit 0, and lands in step 6); `quota_exhausted_on_all_providers` (A and B both: `ProviderError` with the exact message of AC5b, each 1 request); `src/nodes/retry.rs::tests::quota_code_classification` (now `EndTurn`); single provider: `tests/provider_retries.rs::quota_429_is_not_retried` with its assertion tightened to the exact message `default: 429 insufficient_quota (quota exhausted)`; `quota_exhausted_fails_over` also asserts that A produced no `RetryEvent` |
| AC6 | `client_errors_do_not_fail_over` (real mocks, one case each for 400, 401, 403, 404: `ProviderError` naming `primary`, B 0 requests) |
| AC7 | `single_provider_is_default` (binary, live run against a mock: one `[providers.only]`, a node with no list → its requests reach `only`'s mock; also `[provider]`), `default_provider_selects` (binary, live run: `[providers.primary]` and `[providers.backup]` with `default_provider = "backup"`, a node with no list → `backup`'s mock gets 1 request and `primary`'s gets 0), and binary `--validate` for the rest: `missing_default_provider_is_rejected` (stderr names `default_provider`), `unknown_provider_name_is_rejected` (both places, naming `ghost`); unit `src/config/mod.rs::tests::provider_table_validation` covers every row of the validation table |
| AC8 | `shorthand_and_full_form_together_are_rejected`; `shorthand_still_works` (binary, `pipeline.toml`'s 3 nodes, `[provider] base_url` = mock answering 200 each time: 3 requests, `served_by.provider == "default"`) |
| AC9 | `retry_settings_are_per_provider`. Real mocks: A sets `max_attempts = 5` and `backoff_base_ms = 1`, and B's entry is empty. Both always answer 503, and the `timeout_ms` is large enough for B's real 1.5 s of waits. A gets 5 requests and B gets 3. A fake-paused case with item 02's injected jitter set to return the bound shows B's waits of 500 ms and 1 s. A unit assertion in `src/nodes/provider.rs::tests::provider_set_defaults_per_entry` checks that the set's B has `max_attempts() == 3`, `backoff_base() == 500 ms` and `backoff_max() == 8 s`: the 8 s cap is never reached with 3 attempts. |
| AC10 | `same_model_without_override` (both mocks record `"model":"auto"` in the request body); `override_serves_other_model` (B records `"model":"small"`, cache key equals the one for `openai:auto`, `served_by.model == "openai:small"`); `override_for_unlisted_provider_is_rejected` (also the first-provider case, P4) |
| AC11 | `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged; `src/replay/mod.rs::tests::line_without_served_by_parses`; the CI replay command; all of item 02's tests pass, changed only by the mechanical return-type and literal edits and by `quota_code_classification` (Decision P2) |
| AC12 | `diff_names_serving_provider` (binary `--diff` on two hand-written cache files: headers name `primary` and `backup`; exit 1); `src/diff.rs` unit tests unchanged |
| AC12a | `env_overrides_default_provider_only` (binary, three real mocks; the default `primary` → mock C gets 3 requests, `primary`'s own URL 0, `backup`'s URL 1); unit `src/nodes/provider.rs::tests::env_applies_to_default_only` |
| AC13 | `budget_covers_all_providers` (fake, paused, `timeout_ms = 500`, jitter fixed so A's first backoff (500 ms) ends past the deadline: A 1 request, B 1 request at t = 0, `ProviderError` naming both and `backoff`; done within 600 ms; a second case where A hangs: A is cut at t = 250 ms (half of what remains), B's request arrives at t = 250 ms, B hangs and is cut at t = 500 ms, and the result is `Timeout` naming the attempts and both providers. The ProviderError case asserts the real backoff string (the AC's `e.g.` differs only in units), `primary: 1 attempt made, last: HTTP 503; backoff 0.5 s exceeds remaining budget 0.5 s`) |

Extra tests, not tied to an AC:
- `budget_used_by_earlier_provider_is_timeout`: fake, paused. A has `attempt_timeout_ms = 60000` and hangs. The result is `Timeout` at t = 60 s naming `primary` 1 and `backup` 0, and B gets 0 requests.
- `fatal_after_failover_keeps_earlier_turns`: A 503 ×3, then B 401. The message names both.
- `missing_fallback_key_is_reported_before_run` (binary; 6).
- `src/ui/mod.rs::tests::served_by_is_shown`.
- `src/planner.rs::tests::generated_provider_is_refused`, extended to `[providers.x]`.

**Proptest** (`src/nodes/failover.rs::tests::failover_invariants`): each case runs in a paused current-thread runtime, over 1–4 providers, a budget of 1 ms–120 s, an optional `attempt_timeout_ms` per provider, and a script of per-attempt outcomes (`Hang`, `Fail503`, `Fail401`, `Quota429`, `RetryAfter(s)`, `Ok after d`) for each provider. It checks:
- the call returns at or before the deadline;
- providers are contacted in route order, and none is contacted again after its turn ended;
- no attempt runs longer than `min(attempt_timeout_ms, remaining)` at its start when `attempt_timeout_ms` is set, and otherwise no longer than `remaining / providers_left`;
- after a `Fail401` no later provider is contacted;
- a `Quota429` gets exactly 1 request on that provider, and the next provider is contacted with no sleep;
- the result is `Ok` exactly when the last provider contacted returned `Ok` within its cap; `served_by` names that provider, and `fallback` is true exactly when its index is above 0.

### Cache format and determinism

- `ResponseCache::key` and `key_for` do not change. The key uses `spec.agent.model`, never the served model, so a replay finds the entry whatever happened live.
- `served_by` is optional on read and skipped when absent on write. Lines stay at `FORMAT_VERSION = 1` (Decision 03.14). `ci/baseline.jsonl` has no `served_by` and parses as before, so it replays to `ci/expected.txt` (AC11). Binaries built before this item ignore the field (`get_ignores_unknown_fields`) and read this item's caches.
- `served_by` is written for people and `--diff` only. `get` never reads it, so it cannot change what a replay returns.
- Same inputs + same cache → same outputs holds. A hit returns before `RigNodeExecutor` runs, so no provider is contacted on a full replay (AC4). Which provider serves a live call depends on the providers' answers. That is the network, as it was for retries in item 02, and the outcome is recorded.

### Size and build time

No dependency is added: `BTreeMap` and `AtomicUsize` are std, and nothing else is new. `cargo tree -e normal --prefix none | sort -u | wc -l` must still print 294. The growth is this item's own code. Item 02's comparable change added 79 KiB stripped, and this one is smaller, so the estimate is under 60 KiB. The stripped release size before and after goes in the Ready-to-merge commit message, as for items 01 and 02. Build time: one new module. No measurable change is expected, and none will be claimed.

### Steps (one commit each, test first)

1. **Schema and validation.** Config fields, helpers, validation, new errors, `check_base_url` with a name (and its caller, `Provider::check` in `src/nodes/provider.rs`, in the same commit), the planner's refusal. `AgentSpec` literals across the code base gain `providers: vec![], model_overrides: BTreeMap::new()`. Tests: AC7 and AC8 validation tests, `provider_table_validation`, `generated_provider_is_refused`. (AC7, AC8, the validation half of AC10)
2. **Move the test doubles.** `tests/common/mod.rs`, plus routing by URL and recording each request's body. No production change, and item 02's tests pass as before.
3. **Provider set.** `ProviderSet`, the env override for the default only, `RigNodeExecutor` holding a set but still calling only the default, and `main` and the TUI building the set and checking every provider. Tests: `env_applies_to_default_only`, `default_provider_selects`, `provider_set_defaults_per_entry`, `missing_fallback_key_is_reported_before_run`, `single_provider_is_default`. (AC7's live case, half of AC12a, AC9's unit half)
4. **`NodeResponse` and `served_by` in the cache.** Trait return type, every implementation, `ServedBy`, `CacheEntry::served_by`, `put`, `CachedExecutor`, `RecordingExecutor`, `NodeRun::served_by`. `RigNodeExecutor` returns `NodeResponse::served(output, ServedBy { provider: <default name>, model: spec.agent.model, fallback: false })`, since routing only arrives in step 5. Tests: `line_without_served_by_parses`, `shorthand_still_works`, the CI replay. (AC8, AC11)
5. **Failover.** `Failure::EndTurn`, `TurnEnd`, `failover.rs`, routing and per-provider models and keys in the executor. Also `FailoverEvent`, `RetryObserver::on_failover`, and the place that emits it, which AC5a's test observes. Tests: AC1, AC5, AC5a, AC6, AC9, AC10, AC12a, AC13, AC5b, `budget_used_by_earlier_provider_is_timeout`, `fatal_after_failover_keeps_earlier_turns`, `failover_invariants`. (AC1, AC5, AC5a, AC5b, AC6, AC9, AC10, AC12a, AC13)
6. **Warning and `--strict`.** `StderrEvents`, `--strict`, the TUI line. Tests: AC2, `quota_exhausted_warns`, `served_by_is_shown`. (AC2)
7. **Cache, replay and diff.** `--diff` headers. Tests: AC3, AC4, AC12. README. (AC3, AC4, AC12)
8. `/verify`; the CI replay command; dependency count and binary size before and after; rust-reviewer on `git diff master...HEAD`; tick the ACs; `Ready to merge`.

### Decisions on the plan (2026-12-19)

Recorded from the person's answers.

- **P1 `--strict`:** approved as planned. The run continues to the end, outputs go to stdout and the cache records every answer; then `main` prints an `error: --strict:` line and exits with code **3**. The README documents exit code 3 next to `--diff`'s exit code 1.
- **P2 Exhausted quota fails over:** yes. A 429 whose body has `error.code == "insufficient_quota"` ends that provider's turn at once, with no retry on it, and the next provider is called straight away, as item 02's Decision P3 promised. With no provider left, the node fails with `NodeError::ProviderError` naming the code. Added as AC5b.
- **P3 Older binaries and node-level fields:** accepted, since nothing is published. A node's `providers` and `model_overrides` sit inside the flattened `AgentSpec`, which does not reject unknown fields, so a binary built before this item ignores them (it still refuses `[providers.*]` and `default_provider`). It matters only for a file with `[provider]` or no provider section and `model_overrides = { default = "…" }`, where an older binary sends the node's own model. `NodeSpec` is not given `deny_unknown_fields`, which serde does not support together with `flatten`.

### Open questions (plan stage)

- **P4 `model_overrides` on a node's first provider.** Decisions 03.3 and 03.10 allow a different model only on a fallback. An override for `route[0]` would make every live call send another model while the cache key, `components.model` and `--diff` keep showing `model`, and editing that override would never invalidate the cache. Planned: reject it at load time (``set `model` instead``). Alternative: allow it and accept the stale-cache risk.

### Build notes (2026-12-19)

Built on `feat/03-multi-provider-failover`. Every AC above is checked by the tests it names; `/verify` passes, including the CI replay. Departures from the plan, for a person to accept:

- **Binary size over the estimate.** Stripped release binary: 13,819,304 bytes on `master` → 13,921,776 bytes on this branch, **+100.1 KiB**, against the plan's estimate of under 60 KiB. No dependency was added (`cargo tree -e normal --prefix none | sort -u | wc -l` still prints 294; `Cargo.toml` and `Cargo.lock` unchanged). The growth is this crate's own code, mostly `call_with_failover` and `call_with_retries` monomorphised for rig's response type, plus the new errors and formatting. No build-time change was measured or is claimed.
- **`ProviderSet` representation.** It stores `Vec<Provider>` in name order and the index of the default provider, not `BTreeMap<String, Provider>` with a default name. This way `default_provider()` needs no fallible lookup. `get` is a linear scan over a handful of providers.
- **`TurnEnd::Over` has a `cap: Option<Duration>` field.** It records "ended by its cap" explicitly instead of `matches!(error, NodeError::Timeout(_))`.
- **`impl From<&str> for NodeResponse`.** Additive, next to `From<String>`; add it to the item 06 API list.
- **Failover event timing (from the rust-reviewer).** `call_with_failover` returns the `FailoverEvent` in its result, and `RigNodeExecutor` reports it through `RetryObserver::on_failover` only after the reply passes the `max_tokens` check. What dag-agent does today with a fallback reply cut off at `max_tokens` (HTTP 200, `choices[0].finish_reason = "length"`): the reply is **not accepted**. The node fails with `NodeError::BudgetExhausted("reply was cut off at 4096 tokens")`, no further provider is tried, the run exits non-zero, and no failover warning is printed (`tests/failover.rs::cut_off_fallback_reply_fails_without_warning`).
- **Setup errors on a fallback.** An error that already names the provider (a bad base URL) is not prefixed with the provider's name again.
- **The TUI** shows only `Served by: <provider> (fallback)` in the output panel. Its retry observer does not handle `on_failover`.
- **README roadmap.** The "Multi-provider failover" row is marked ✅, as the plan's file list says. Set it back if the row should wait for `Done`.

### Decisions on the build (2026-12-19)

Recorded from the person's answers.

- **B1 Binary size:** the growth of 100.1 KiB in the stripped release binary (13,819,304 → 13,921,776 bytes) is accepted, since no dependency was added. From now on a plan does not estimate binary size; it measures the size before and after during the build and records both figures.
- **B2 Departures from the plan:** accepted: `ProviderSet` as a list with a default index, `TurnEnd::Over { cap }`, and `impl From<&str> for NodeResponse`, which is added to item 06's public API list.
- **B3 Cut-off fallback reply:** covered by `tests/failover.rs::cut_off_fallback_reply_fails_without_warning`; the behaviour is in the Build notes.
- **B4 README roadmap:** the "Multi-provider failover" row stays ✅.
