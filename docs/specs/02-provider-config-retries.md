# 02 — Configurable provider, retries and backoff

**Status:** Ready to merge
**Backlog item:** 02 · **Depends on:** none

## What

A user points dag-agent at any OpenAI-compatible endpoint without rebuilding, either in a `[provider]` section of the pipeline TOML or with the `DAG_AGENT_BASE_URL` environment variable, and sets the API key in `DAG_AGENT_API_KEY`. `[provider]` is shorthand for a single provider named `default`, in the same schema that item 03 extends with named providers. A live run survives transient provider failures: a rate-limit (HTTP 429), a server error (5xx) or a dropped connection is retried with backoff, inside the node's single time budget, before the node fails. Each attempt is capped at the node's remaining budget divided by the number of providers not yet tried, counting the current one; with one provider an attempt gets the whole remaining budget, as today, so a healthy long generation is never cut early. `[provider] attempt_timeout_ms` overrides the computed cap. An attempt that hits its cap is not retried on the same provider; with one provider the node then fails with a timeout, and item 03 sends it to the next provider instead. With `--verbose`, each retry is shown.

## Why

- **Problem:**
  - The endpoint is a compile-time constant, `BASE_URL = "http://localhost:3001/v1"` (`src/nodes/llm.rs:19`), and the README tells users to edit the source and rebuild to change it (`README.md:33`).
  - The API key variable name is defined twice, in `src/nodes/llm.rs:18` and `src/main.rs:24`, so the two can drift apart.
  - There is no retry anywhere: a search of `src/` for `retry`, `retries` and `backoff` on 2026-12-18 found only an unrelated comment (`src/replay/mod.rs:44`). Every rig error other than token or turn limits becomes `NodeError::ProviderError` (`src/nodes/llm.rs:197-209`), the engine wraps it as `NodeFailed` (`src/engine/mod.rs:190`), and the run stops after the failing layer (`src/engine/mod.rs:155`).
  - The same `budget.timeout_ms` is applied twice: by the engine around the whole executor (`src/engine/mod.rs:183-185`) and by the LLM executor around the call (`src/nodes/llm.rs:89`). A retry loop inside the executor would be cut off by the engine's timer with `EngineError::Timeout`, hiding the provider error that caused the retries.
- **Who hits it:** CLI and TUI users on shared or free-tier endpoints that rate-limit; anyone whose endpoint is not `localhost:3001`; library users who want to set the endpoint in code.
- **Cost of not doing it:** one 429 aborts the run. The other nodes of the failing layer still finish (`src/engine/mod.rs:149-155`) and their responses are cached (`src/replay/mod.rs:181-182`), but no later layer runs. To resume, the user must know the timestamped cache path (`src/main.rs:299-302`) and re-run with `--replay --cache <that file>`, which serves the hits and calls live for the misses (`src/main.rs:141-144`, `src/main.rs:313-314`). Using a different endpoint requires a fork.

## Effect on the three goals

| Goal | Effect (+ / 0 / −) | Reason |
|---|---|---|
| Faster | 0 | Successful calls are unchanged; a retried call is slower than a success but faster than a manual full re-run. Replay is unaffected. |
| Reliable | + | Transient failures no longer fail the run; one time budget per node instead of two competing timers; a hung attempt is never retried on the same provider, and a slow but healthy response is not cut before the budget (responses are not streamed and `max_tokens` defaults to 4096, `src/config/mod.rs:73`, so a healthy non-streamed generation of up to 4096 tokens can take tens of seconds). `attempt_timeout_ms` lets a user cut hangs sooner where they know their endpoint's speed. |
| Lightweight | 0 | Backoff waits with `tokio::time` (already a dependency, `Cargo.toml:9`). Full jitter needs random numbers, which no direct dependency provides today (`Cargo.toml:7-23`); `rig-core` already depends on `fastrand` (`Cargo.lock:6242`), so using `fastrand` 2.5.0 as a direct dependency adds no new crate to the release build (to be confirmed with `cargo tree -e normal -i fastrand`). The mock HTTP server for tests is a dev-dependency (Decision 02.5) and does not ship in the binary. |

## Why Rust helps here

Nothing specific to retries: Python's `tenacity` or the `openai` client's own retries do the same. The one concrete point: cancelling a retry loop when the node's time budget runs out is a dropped future in tokio, with no thread left running in the background; this is about correctness, not speed.

## Non-goals

- Failing over to a different provider or model (item 03).
- Retrying errors that will not succeed on retry: 4xx other than 429 (bad request, auth, not found), validation errors, token-budget errors.
- Circuit breakers or rate limiting across nodes.
- A CLI flag for the endpoint (Decision 02.1).
- Accepting an API key value in the TOML; the TOML names only the variable that holds it.

## Acceptance criteria

- [x] AC1 — Endpoint: with `[provider] base_url = <mock URL>` in the pipeline TOML, a run sends its requests to the mock. With `DAG_AGENT_BASE_URL` also set to a second mock, requests go to the second mock only. With neither, the base URL is `http://localhost:3001/v1`. (checked by: `tests/provider_retries.rs::endpoint_from_toml`, `tests/provider_retries.rs::env_overrides_toml_endpoint`, `tests/provider_retries.rs::default_endpoint_is_unchanged`)
- [x] AC2 — API key: the key is read from the variable named by `[provider] api_key_env`, default `DAG_AGENT_API_KEY`. When that variable is unset and `FREELLMAPI_API_KEY` is set, the key is taken from `FREELLMAPI_API_KEY` and stderr shows exactly one deprecation warning for the whole run, whatever the number of nodes. The pre-run key check (`src/main.rs:327-330`) accepts a run with only `DAG_AGENT_API_KEY` set, and with no key set its error names `DAG_AGENT_API_KEY`. Each variable name is defined once in `src/`. The existing tests that assert the old name are updated on purpose: `tests/planner.rs:183`, `tests/nodes.rs:160`, and the `env_remove` calls at `tests/cli.rs:14` and `tests/planner.rs:173`. (checked by: `tests/provider_retries.rs::api_key_from_env`, `tests/provider_retries.rs::legacy_key_warns_once` on a 3-node pipeline counting the warning lines; `tests/cli.rs::new_key_passes_run_check`, `tests/cli.rs::missing_key_error_names_new_variable`; `grep -rEc 'const [A-Z_]+: &str = "(FREELLMAPI|DAG_AGENT)_API_KEY"' src/ | awk -F: '{s+=$2} END {print s}'` prints `2`)
- [x] AC3 — A provider that answers 429, 429, then 200 produces a successful node and exactly 3 requests. The same for 503, 503, 200 and for a refused connection followed by 200. (checked by: `tests/provider_retries.rs::transient_errors_are_retried`, counting requests at the mock server)
- [x] AC4 — A provider that answers 400 or 401 gets exactly 1 request and the node fails with `NodeError::ProviderError`. (checked by: `tests/provider_retries.rs::permanent_errors_are_not_retried`)
- [x] AC5 — With default settings and a `timeout_ms` large enough that the budget never cuts it short, a provider that always answers 500 gets exactly 3 requests, and the error names the attempt count (3) and the last status code (500). Setting the attempt count in `[provider]` to 5 gives exactly 5 requests. (checked by: `tests/provider_retries.rs::retries_stop_at_max_attempts`, `tests/provider_retries.rs::max_attempts_is_configurable`)
- [x] AC6 — Backoff: with default settings and no `Retry-After`, the wait before retry *n* (n = 1, 2) is between 0 and min(8 s, 500 ms × 2^(n−1)) (full jitter), and no wait is ever longer than 8 s, also when the attempt count is raised to 10. The base delay and cap are configurable in `[provider]`. (checked by: `tests/provider_retries.rs::backoff_is_bounded`, under `tokio::time::pause`, recording each wait, with the random source injected so the test also runs the two edge values 0 and the full bound)
- [x] AC7 — `Retry-After` is honoured on 429 and 503 only: there the next attempt waits that long instead of the computed backoff, even when it is longer than the 8 s backoff cap. On any other status (e.g. a 500 carrying `Retry-After: 1`) the header is ignored and the computed backoff is used. If the requested wait exceeds the remaining budget, the provider's turn ends at once, without sleeping; with one provider, the node fails with `NodeError::ProviderError` (no time ran out) whose message names the provider, the status, the `Retry-After` value and the remaining budget, e.g. `default: 429, Retry-After 3600 s exceeds remaining budget 55 s`. (checked by: `tests/provider_retries.rs::retry_after_on_429_and_503`, `tests/provider_retries.rs::retry_after_ignored_on_other_status`, `tests/provider_retries.rs::retry_after_past_budget_fails_at_once`, all under `tokio::time::pause`)
- [x] AC8 — Single time budget: the executor no longer applies its own `timeout_ms`. With `timeout_ms = 500` and a provider that always answers 503, the node fails within 500 ms + 100 ms with `NodeError::ProviderError` reporting the attempts made and the last status, not `EngineError::Timeout`. No backoff sleep is started whose end lies past the node's deadline: that ends the provider's turn at once, and with one provider the node fails then with `ProviderError` saying the backoff exceeds the remaining budget (Decision 02.13). After the deadline no further request reaches the mock server. (checked by: `tests/provider_retries.rs::retries_respect_the_node_time_budget`, under `tokio::time::pause`, with the injected random source of AC6 set so a backoff would end past the deadline; `grep -n 'timeout' src/nodes/llm.rs` shows no use of `budget.timeout_ms`)
- [x] AC9 — Per-attempt cap (Decision R1): with one provider, an attempt is capped at the whole remaining budget. With the default `timeout_ms = 60000` and a provider that hangs on every request, the first attempt is abandoned at 60 s, no second request is sent, and the node fails with `NodeError::Timeout` whose message names the attempt count (1) and the provider (`default`). A healthy response that arrives after 45 s is accepted and serves the node. With `[provider] attempt_timeout_ms = 20000`, the hanging attempt is abandoned at 20 s, no second request is sent, and the node fails at 20 s with the same error. An `attempt_timeout_ms` larger than the remaining budget is cut at the node's deadline: with `timeout_ms = 30000`, `attempt_timeout_ms = 45000` and a hanging provider, the node fails at t = 30 s with `NodeError::Timeout`. After a 503 at t = 10 s, the retry's cap is what remains of the budget: 50 s minus the injected backoff. In no case does the node fail with `EngineError::Timeout`. (checked by: `tests/provider_retries.rs::hung_attempt_is_not_retried`, `tests/provider_retries.rs::slow_healthy_response_is_not_cut`, `tests/provider_retries.rs::attempt_timeout_ms_overrides_cap`, `tests/provider_retries.rs::attempt_timeout_never_exceeds_budget`, `tests/provider_retries.rs::retry_cap_is_remaining_budget`, all under `tokio::time::pause`, counting requests at the mock)
- [x] AC10 — Visibility: with `--verbose`, each retry prints exactly one line to stderr naming the node, the attempt number and the reason; without `--verbose`, a run with retries prints nothing more to stderr than the same run without retries. The TUI shows the retry count on the node. (checked by: `tests/provider_retries.rs::verbose_prints_one_line_per_retry`, `tests/provider_retries.rs::quiet_without_verbose`; `src/ui` unit test `retry_count_is_shown`)
- [x] AC11 — A CLI `--replay` whose cache misses a node makes a live call for it that retries like any live call, and the existing warning `warning: no cache file at …` (`src/main.rs:321-325`) is still printed when the cache file is missing. (checked by: `tests/provider_retries.rs::replay_miss_retries_like_live`; new test `tests/provider_retries.rs::replay_without_cache_file_warns`, since no test covers that warning today)
- [x] AC12 — Only the final successful response is written to the cache; failed attempts write nothing. A `--replay` of `ci/baseline.jsonl` still prints `ci/expected.txt`. (checked by: `tests/provider_retries.rs::only_success_is_cached`; existing `tests/replay.rs::errors_are_not_cached`; the CI replay, `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0 (`.github/workflows/dag-agent.yml:15-16`))
- [x] AC13 — `plan "<goal>"` sends its request to `DAG_AGENT_BASE_URL` when set, otherwise to `http://localhost:3001/v1`. (`plan --refine` uses the refined file's provider; item 04 checks that.) (checked by: `tests/provider_retries.rs::plan_uses_env_endpoint`, `tests/provider_retries.rs::plan_uses_default_endpoint`)
- [x] AC14 — Endpoint, key and retry settings do not change cache keys: the existing key test passes unchanged, and `pipeline.toml` without a `[provider]` section still loads. (checked by: `src/replay/mod.rs::tests::key_is_sha256_of_all_fields`; `cargo run -- --config pipeline.toml --validate`, exit code 0)

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: retries happen inside the executor that `CachedExecutor` wraps (`src/replay/mod.rs:181-182`), so a cache hit never reaches the retry loop, and `put` runs only after the inner executor returns `Ok`.
- Same inputs + same cache → same outputs: endpoint, key, retry and backoff settings are not part of the key, so recorded caches keep replaying. Backoff jitter changes timing, never output.
- Keep `tokio::spawn` closures `Send`; no `std::sync::Mutex` guard across `.await` while sleeping between attempts.
- Node errors keep using the `NodeError` variants listed in CLAUDE.md (`src/engine/error.rs:36-56`): `ProviderError` when retries run out (AC5, AC8), `ProviderError` also when a `Retry-After` exceeds the remaining budget (AC7); `Timeout` when an attempt hits its cap (Decision R1) or the budget runs out during an attempt (AC9). No new variant.

## Risks and catches

- The status code is lost today: the catch-all arm turns every rig error into a string (`src/nodes/llm.rs:207`). Telling 429 from 400 needs the structured error from rig before it is stringified; whether rig 0.47 exposes the HTTP status and the `Retry-After` header for every case is not yet checked.
- rig's client may already retry some errors internally; if so, retries would multiply. Not yet checked in rig 0.47.2.
- The engine's and the executor's timers (`src/engine/mod.rs:185`, `src/nodes/llm.rs:89`) fire at the same deadline today. Decision 02.4 removes the executor's copy; the executor needs the node's deadline passed to it, which may change the `NodeExecutor` interface (`src/engine/mod.rs:18-28`). The engine's timer stays as the outer guard for executors that ignore the deadline, such as mocks. Because it is set to the same deadline, the executor must return its own `ProviderError` or `Timeout` before the guard fires, or AC8 and AC9 fail at random depending on poll order; how is for the plan.
- The pre-run check refuses live runs and `plan` unless `FREELLMAPI_API_KEY` is set (`src/main.rs:327-330`). Left as is, a user who sets only `DAG_AGENT_API_KEY` or the variable named by `api_key_env` is stopped before any node runs; AC2 covers it.
- `Dag` rejects unknown fields (`src/config/mod.rs:14`), so a TOML with a `[provider]` section fails to load in binaries older than this item. Pipelines without the section are unaffected (AC14).
- `plan "<goal>"` has no pipeline TOML, so it uses `DAG_AGENT_BASE_URL` or the default (Decision 02.9, AC13). Its budget is `NodeBudget::default()` (`src/planner.rs:84`), 60 s (`src/config/mod.rs:75`); with one provider and no pipeline file to set `attempt_timeout_ms`, a hung planner request uses that whole budget before failing.
- The TUI holds the live executor in an `Arc` (`src/ui/runner.rs:73-77`); configuration must reach it the same way as for the CLI.
- One schema (Decision R2): this item parses `[provider]` as a single provider named `default`, so error messages already name it (AC9). Item 03 adds `[providers.<name>]` on top; the internal representation chosen here must allow that without changing what `[provider]` means.
- `DAG_AGENT_BASE_URL` overriding the TOML means the same pipeline file can reach different endpoints on different machines. The endpoint is not part of the cache key, so caches stay portable, but a run's cache does not record which endpoint served it (item 03 adds "served by").

## Decisions

Recorded from the person's answers on 2026-12-18.

- **02.1 Endpoint:** a `[provider]` section in the pipeline TOML with `base_url` and `api_key_env` (see R2 for how it relates to item 03). The environment variable `DAG_AGENT_BASE_URL` overrides the TOML. The default stays `http://localhost:3001/v1`. No CLI flag.
- **02.2 API key variable:** add `DAG_AGENT_API_KEY`. Keep `FREELLMAPI_API_KEY` as an alias that prints a deprecation warning once per run.
- **02.3 Attempts and backoff:** 3 attempts in total. Backoff starts at 500 ms, doubles each time, full jitter, capped at 8 s. `Retry-After` from the server takes precedence when present (narrowed by 02.10). Configurable in the `[provider]` section.
- **02.4 Time budget:** the engine's timer (`budget.timeout_ms`) is the single budget per node, covering every attempt. The executor gets the remaining time from it and no longer applies its own copy of `timeout_ms`.
- **02.5 Mock server:** a mock HTTP server may be a dev-dependency; the crate is chosen in the plan.
- **02.6 Replay miss:** a `--replay` cache miss is a live call, so it retries like one. The existing warning stays.
- **02.7 Per-attempt timeout:** superseded by R1 (a timeout is not retried on the same provider; the cap itself was revised again on 2026-12-18, see R1).
- **02.8 Visibility:** each retry prints one line to stderr with `--verbose`, and the TUI shows a retry count on the node. Nothing extra without `--verbose`.
- **02.9 Provider for `plan` (answered 2026-12-18):** `DAG_AGENT_BASE_URL`, otherwise the default. With `--refine`, the `[provider]` or default provider of the file being refined (item 04).
- **02.10 `Retry-After` (answered 2026-12-18; revised by 02.12):** honoured on 429 and 503 only. If it asks for a longer wait than the remaining budget, do not sleep.
- **02.11 Budget runs out mid-attempt (answered 2026-12-18):** `NodeError::Timeout`, with a message saying how many attempts were made and on which providers.
- **02.12 Over-budget `Retry-After` (revision of 02.10, 2026-12-18; same decision as 03.11):** an over-budget `Retry-After` ends that provider's turn, not the node. If another provider is left (item 03), fail over to it straight away. Only when no provider is left does the node fail, with `NodeError::ProviderError`, not `Timeout`, because no time ran out. The message names the provider, the status and the `Retry-After` value, e.g. "primary: 429, Retry-After 3600 s exceeds remaining budget 55 s". With a single provider this is the same behaviour as before, with the more accurate error.
- **R1 Per-attempt cap and timeouts (revision of 02.7 and 03.2, 2026-12-18; cap revised the same day after review):** each attempt is capped at the node's remaining budget divided by the number of providers not yet tried, counting the current one. With one provider an attempt gets the whole remaining budget, as today. A provider entry may set `attempt_timeout_ms` to override the computed cap, never beyond the node's deadline. A timeout is never retried on the same provider: it goes straight to the next provider. Retries on the same provider are only for connection errors, 429 and 5xx. The earlier fixed 20 s cap was dropped because responses are not streamed (`src/nodes/llm.rs`) and `max_tokens` defaults to 4096 (`src/config/mod.rs:73`), so a healthy long generation can exceed 20 s and must not be cut.
- **R2 One schema (revision of 02.1 and 03.1, 2026-12-18):** `[provider]` is shorthand for a single provider named `default`; `[providers.<name>]` is the full form; using both in one file is a validation error. Item 02 implements only the shorthand; item 03 adds the full form without breaking it.
- **02.13 Backoff past the deadline (answered 2026-12-18; same decision as 03.13):** a computed backoff that would end past the node's deadline ends that provider's turn, like an over-budget `Retry-After` (02.12). With another provider left (item 03) the node fails over at once; otherwise it fails with `NodeError::ProviderError` naming the provider and why its turn ended.

## Open questions

None.

## How

Line numbers below are from `master` at `2e3e319`; several have moved since the What/Why was written (for example the key check is now `src/main.rs:243-266`).

### What was checked in rig 0.47.2 (Risks 1 and 2)

- **Status and headers survive.** `rig_reqwest` turns a non-2xx reply into `http_client::Error::InvalidStatusCodeWithDetails { status, body, headers }`, and `ProviderError::from_transport_error` keeps all three as `ProviderError::ProviderResponse` (`rig-core-0.47.2/src/error.rs`, `from_transport_error`). `ProviderError::report()` gives an `ErrorReport` with `http_status: Option<u16>` and `provider_response_headers() -> Option<&HeaderMap>`. A run can also fail with `PromptError::Report(ErrorReport)` (a relayed provider failure, `rig-agent-0.47.2/src/run/response.rs:194-202`), which carries the same fields. So the status and `Retry-After` are available for every HTTP reply, and the classification below works on an `ErrorReport` whichever way it arrives.
- **Connection failures.** A failure with no reply (refused, reset, DNS) is `ProviderError::Http` with `ErrorReport.kind == ErrorKind::Http` and no `http_status`; `rig_reqwest` marks it transient unless it is a request-builder or redirect error (`rig-reqwest-0.47.2/src/lib.rs:242-247`).
- **rig does not retry on its own.** No retry or backoff loop exists in `rig-core`, `rig-agent`, `rig-reqwest` or the OpenAI provider; the only "retry" in `rig-agent` is `retry_model_turn` (`run/mod.rs:684`), which a hook must call explicitly and which dag-agent does not use. Retries will not multiply.
- **rig's own `is_retryable` is not used**: it also retries 408 and 425 and reads provider error codes from the body (`rig-http-0.47.2/src/http_client/mod.rs:156-162`, `provider_response.rs:119-136`). The spec retries exactly connection errors, 429 and 5xx, so dag-agent classifies by status itself (step 4).
- **The body of a failed reply is kept** (checked 2026-12-19 for Decision P3): the unary transport turns a non-2xx reply into `ProviderError::from_http_response(status, body)` (`rig-core-0.47.2/src/driver/http_transport.rs:232-237`), and `rig_reqwest` keeps up to 64 KiB of it (`rig-reqwest-0.47.2/src/lib.rs:250`, `:298-309`). Both `ProviderError` (`rig-core-0.47.2/src/error.rs:483`) and `ErrorReport` (`:190`) expose `provider_response_body()` and `provider_response_json()`.
- **A custom transport can be plugged in**: `OpenAIConfig::connect(impl HttpClientExt)` (`rig-core-0.47.2/src/client/macros.rs:32`). The timing tests use this (Test plan).

### Design

**1. `[provider]` in the TOML (`src/config/mod.rs`).** New public struct `ProviderSpec`, `#[serde(deny_unknown_fields)]`, every field optional:

| Field | Type | Default when absent | Validation (`Dag::validate`) |
|---|---|---|---|
| `base_url` | `Option<String>` | `http://localhost:3001/v1` | starts with `http://` or `https://` |
| `api_key_env` | `Option<String>` | `DAG_AGENT_API_KEY` | not blank |
| `max_attempts` | `Option<u32>` | 3 (Decision 02.3) | ≥ 1 |
| `backoff_base_ms` | `Option<u64>` | 500 | ≤ `backoff_max_ms` |
| `backoff_max_ms` | `Option<u64>` | 8000 | ≤ 3 600 000 (one hour) |
| `attempt_timeout_ms` | `Option<u64>` | none (cap is the remaining budget) | 1 to 3 600 000 |

`Dag` gains `pub provider: Option<ProviderSpec>` with `#[serde(default, skip_serializing_if = "Option::is_none")]`, so `pipeline.toml` and every file without the section load as today (AC14). A bad value is a new `ConfigError::InvalidProvider { provider: String, reason: String }`, displayed as `` provider `default`: max_attempts must be at least 1 ``; `provider` is always `default` in this item and lets item 03 name `[providers.<name>]` entries. Item 03 adds `providers: Option<BTreeMap<String, ProviderSpec>>` beside it and the "both is an error" check (R2); nothing in this item has to change for that. `Planner::validate` goes through `Dag::parse`, and in addition refuses any `[provider]` section with a new `ConfigError::GeneratedProvider`, displayed as `generated pipelines may not set [provider]; add the [provider] section to the saved file by hand` (Decision P2): an LLM-written file, or one shaped by text in the goal, must not be able to point `base_url` elsewhere and name a secret in `api_key_env` that the next run would send as a Bearer token. The user adds `[provider]` by hand after `plan`. The README says that `api_key_env` sends that variable's value to `base_url`.

**2. The resolved provider (`src/nodes/provider.rs`, new).** The single home of the variable names (AC2's grep counts the two key constants):

```rust
pub const API_KEY_VAR: &str = "DAG_AGENT_API_KEY";
pub const LEGACY_API_KEY_VAR: &str = "FREELLMAPI_API_KEY";
pub const BASE_URL_VAR: &str = "DAG_AGENT_BASE_URL";
pub const DEFAULT_BASE_URL: &str = "http://localhost:3001/v1";
```

`Provider` (public, `#[non_exhaustive]`, read through getters) holds `name` (`"default"`), `base_url`, the key source, `max_attempts`, `backoff_base`, `backoff_max` (`Duration`) and `attempt_timeout: Option<Duration>`.

- `Provider::from_config(spec: Option<&ProviderSpec>, env: &dyn Fn(&str) -> Result<String, VarError>) -> Provider` (a `Result` so the injected lookup can report "not valid Unicode" like `std::env::var`): applies the defaults; the base URL is `env(BASE_URL_VAR)` if set and not blank, else `spec.base_url`, else `DEFAULT_BASE_URL` (Decision 02.1, AC1). `env` is injected so tests never touch the process environment, which other tests in the same binary read. `Provider::from_env(spec)` is the same with `std::env::var`.
- `Provider::with_api_key(self, key: impl Into<String>) -> Provider`: a key given in code, for library users and in-process tests. Its `Debug` prints `api_key: <set in code>`, never the value.
- `Provider::lookup_key(&self, env) -> KeyLookup`, where `KeyLookup` is a public enum: `InCode`, `Var { name }`, `Legacy` (the configured variable is unset or blank and `LEGACY_API_KEY_VAR` is set), `Missing { name, problem }` (`problem` is "is not set", "is empty" or "is not valid Unicode", as `build_client` says today, `src/nodes/llm.rs:125-138`). It never returns the key's value; the executor reads the value through a private function that follows the same rules, so the two cannot disagree.
- The legacy fallback applies only when `api_key_env` is not set in the TOML (Decision P1).

**3. One budget per node: the engine hands the deadline down (`src/engine/mod.rs`).** Risk 3 asks how the executor returns before the engine's guard fires at the same deadline. `run_node` (`src/engine/mod.rs:183-195`) computes `deadline = tokio::time::Instant::now() + timeout_ms` **once**, and runs `tokio::time::timeout_at(deadline, NODE_DEADLINE.scope(deadline, executor.execute(..)))`, where `NODE_DEADLINE` is a private `tokio::task_local!`. New public functions:

Both return `tokio::time::Instant` (a `std::time::Instant` would ignore a paused clock).

- `engine::node_deadline() -> Option<Instant>`: the deadline of the node being executed, `None` outside `engine::execute`.
- `engine::deadline_for(spec: &NodeSpec) -> Instant`: `node_deadline()`, or `now + spec.budget.timeout_ms` when called outside the engine (the planner, `src/planner.rs:87-90`, and direct library calls), so they keep today's 60 s budget.

Why this is deterministic and not a race: the executor's last timer is a `timeout_at` on the *same* `Instant`, so both timers sit in the same timer-wheel slot and are fired in the same driver pass. `tokio::time::Timeout::poll` polls the wrapped future before its own delay, so the engine's guard first polls the executor, whose inner `timeout_at` has already fired and returns `NodeError::Timeout`; the guard then returns `Ok(Err(..))`. A computed deadline (as opposed to the same `Instant` passed down) could round into a later millisecond slot and lose. A task-local is used instead of a new `execute` parameter so the public `NodeExecutor` trait and its six implementations (`MockNodeExecutor`, `CachedExecutor`, the three in `src/ui/runner.rs`, and library users' own) do not change; `join_all` runs a layer's nodes in one task, and `LocalKey::scope` sets the value for each node's future only while that future is polled, so concurrent nodes each see their own deadline. Executors that ignore the deadline (mocks) still meet the engine's guard and its `EngineError::Timeout`, as today. The executor's own `tokio::time::timeout(budget.timeout_ms)` (`src/nodes/llm.rs:89-91`) is removed, and `src/nodes/llm.rs` no longer mentions `timeout_ms` (AC8's grep).

**4. The retry loop (`src/nodes/retry.rs`, new, crate-private except where noted).**

Classification of one failed attempt (`classify(&PromptError) -> Failure`), from its `ErrorReport` (`ProviderError::report()` or the `Report` variant itself):

| Condition | Outcome |
|---|---|
| `http_status` 429 and the body's JSON has `error.code == "insufficient_quota"` (Decision P3) | no retry: `NodeError::ProviderError("default: 429 insufficient_quota (quota exhausted)")`, at once |
| `http_status` 429 (any other body) or 500–599 | retry; `Retry-After` read on 429 and 503 only (AC7) |
| any other `http_status` (400, 401, 404, …) | no retry: `NodeError::ProviderError`, message as today with the provider name in front (AC4) |
| no status, `kind == ErrorKind::Http` and `report.retryable` (rig's transport marked it transient) | retry (connection error, AC3); `Http` errors rig marks permanent (protocol, content type, request building) are not retried |
| everything else | today's mapping in `prompt_error` (`src/nodes/llm.rs:197-209`): `MaxTurns` and the token-limit message stay `BudgetExhausted`, the rest `ProviderError`, no retry |

The quota check reads `provider_response_json()` and looks at `/error/code` only, the OpenAI-compatible convention (`{"error": {"code": "insufficient_quota", …}}`); rig's own envelope heuristics are not used, so what counts as permanent is exactly this one code. A body that is not JSON, has no `error.code`, or was cut at 64 KiB and no longer parses is an ordinary 429 and is retried.

`Retry-After` is the `retry-after` header only: a number of seconds, or an HTTP date (parsed with `httpdate`, compared with `SystemTime::now()`). rig's `ErrorReport::retry_after` is not used because it prefers `retry-after-ms` and also reads hints from the body, which the spec does not ask for.

`call_with_retries(provider, deadline, providers_left, jitter, observer, node_id, attempt)` where `attempt: FnMut(Duration) -> impl Future<Output = Result<String, PromptError>>` makes one request. For attempt *n* = 1, 2, …:

1. Read `now` once; `remaining = deadline.saturating_duration_since(now)`. If zero: `NodeError::Timeout` (below).
2. Cap (R1): the attempt runs under `timeout_at(attempt_deadline, …)`. With `providers_left == 1` (always, in this item; the parameter is for item 03) `attempt_deadline` is `deadline` itself, the same `Instant` and not `now + (deadline − now)`, so design 3's argument holds without relying on arithmetic round-tripping. With `attempt_timeout` it is `min(now.checked_add(attempt_timeout), deadline)` (AC9: never beyond the deadline); with more providers, `now + remaining / providers_left`.
3. Cap reached → `NodeError::Timeout`, not retried on this provider (R1). Message: `` no reply within 60000 ms on attempt 1; 1 attempt made on provider `default` `` (AC9, Decision 02.11).
4. Success → return. Not retryable → return its error.
5. Retryable and *n* = `max_attempts` → `NodeError::ProviderError("default: 3 attempts failed, last: HTTP 500")` (or `last: connection error: <rig message>`) (AC5).
6. Otherwise the wait: `Retry-After` when present on 429/503; else `jitter.pick(min(backoff_max, backoff_base × 2^(n−1)))`, computed with saturating arithmetic so 10 attempts cannot overflow (AC6), and clamped to the bound whatever the `Jitter` returns. If `wait >= remaining` (computed from the same `now` as step 1, compared as durations so a huge `Retry-After` such as `18446744073709551615` cannot overflow an `Instant`), the provider's turn ends without sleeping. A wait that would end exactly at the deadline also ends the turn: sleeping to the deadline would only turn Decision 02.13's `ProviderError` into a `Timeout` with nothing left to try (Decisions 02.12, 02.13); with one provider that is `NodeError::ProviderError`:
   - `default: 429, Retry-After 3600 s exceeds remaining budget 55 s` (AC7's exact form; durations print as whole seconds when whole, otherwise to one decimal);
   - `default: 2 attempts made, last: HTTP 503; backoff 1.2 s exceeds remaining budget 0.3 s` (AC8: attempts and last status).
7. Report the retry to the observer, `sleep_until(now + wait)` with the same `now` as the check (it cannot overflow, since `wait < remaining`), so the sleep ends strictly before the deadline even in real time, where a fresh `sleep(wait)` could start a few microseconds later and end in the tick after the engine's guard. Go to 1.

Public pieces, for library users and for the tests:

- `pub trait Jitter: Send + Sync { fn pick(&self, bound: Duration) -> Duration; }`; the default `FullJitter` returns a uniform value in `[0, bound]` with `fastrand::u64(0..=bound_ns)`, where `bound_ns` is `bound.as_nanos()` saturated to `u64`. Backoff randomness affects timing only, never output or cache keys.
- `pub trait RetryObserver: Send + Sync { fn on_retry(&self, event: &RetryEvent); }` and `RetryEvent` (`#[non_exhaustive]`, `pub` fields): `node_id`, `provider`, `attempt` (the attempt about to start, 2…), `max_attempts`, `reason` (`HTTP 503`, `HTTP 429`, `connection error: …`), `wait: Duration`.

**5. `RigNodeExecutor` (`src/nodes/llm.rs`).** Holds a `Provider`, an `Arc<dyn Jitter>`, an `Option<Arc<dyn RetryObserver>>` and an `Option<DynHttpClient>`. It is no longer `Copy` (public API change); it stays `Clone` and `Default`, and gets a hand-written `Debug` (provider and whether an observer or transport is set), since `dyn Jitter` has none.

- `new()` = `with_provider(Provider::from_env(None))`: today's behaviour plus `DAG_AGENT_BASE_URL` and the new key variable.
- `with_provider(Provider)`, `with_jitter(Arc<dyn Jitter>)`, `with_retry_observer(Arc<dyn RetryObserver>)`.
- `with_http_client(rig::http_client::DynHttpClient)`: send requests through a given transport instead of rig's reqwest client (`OpenAIConfig::connect`). Useful for proxies; the timing tests use it. This puts a rig type in dag-agent's public API, which ties a future rig upgrade to a dag-agent release; item 06 already lists rig as a public dependency risk.
- `execute` builds the client once per node (key lookup, base URL, transport), takes `engine::deadline_for(spec)` (from step 3 on; in step 3 itself the single call runs under `timeout_at(deadline_for(spec), …)`, so the planner, which calls outside the engine, never loses its time limit between commits), and runs `call_with_retries` with an attempt that builds the agent and calls `agent.prompt(prompt).run()` as today. The `FinishReason::Length` check after success is unchanged.

**6. CLI (`src/main.rs`).**

- The local `API_KEY_VAR` (`src/main.rs:24`) is deleted; the names come from `dag_agent::nodes`.
- `check_run_mode(replay, cache_path, provider: &Provider)`: the key check uses `provider.lookup_key(..)`; `Missing { name, .. }` keeps today's message with the configured name: `DAG_AGENT_API_KEY not set. Export it to run live LLM calls.` (AC2). The replay shortcut (`src/main.rs:247-249`) and the `warning: no cache file at …` line (AC11) are unchanged.
- The deprecation warning is printed by `main` only, once, before the run starts: `warning: FREELLMAPI_API_KEY is deprecated; set DAG_AGENT_API_KEY instead`, when `lookup_key` returns `Legacy`. It is printed for a run, a replay, `plan` and `--ui` (before the alternate screen, so it stays on the terminal). To know `api_key_env` for `--ui`, `main` now loads the pipeline with `Dag::from_toml` before `ui::run` (`src/main.rs:123-131`), so a file that does not parse fails with the same `could not load the pipeline` error as a run, before the terminal is taken over; `ui::run` still loads it itself, unchanged. The executor never prints, so the number of nodes cannot change the count (AC2). Library users who rely on the legacy variable get no warning, since the library writes nothing to stderr.
- The run builds `RigNodeExecutor::with_provider(Provider::from_env(dag.provider.as_ref()))`, plus, with `--verbose`, a `StderrRetries` observer that prints one line per retry as it happens (AC10): `` retry: node `writer`, attempt 2 of 3 after HTTP 503 (waiting 0.4 s) ``. Without `--verbose` no observer is set, so nothing more is printed.
- `plan` uses `Provider::from_env(None)`: `DAG_AGENT_BASE_URL` or the default (AC13, Decision 02.9).

**7. TUI (`src/ui/`).**

- `ui::run` builds the live executor from the pipeline's `[provider]` (`src/ui/mod.rs:67`) with an observer that sends each `RetryEvent` on an unbounded channel; `App::with_retry_events(receiver)` (new, public, builder style so `App::new` and the existing tests do not change) stores the receiver, and `step` drains it with the run's progress.
- `NodeRun` gains `pub retries: u32`. A retry event sets the node's count to `max(retries, event.attempt − 1)` whatever its status, and `start_run` resets every count. Retry events and progress travel on separate channels, so the last retry of a node that then fails at once can arrive in the same tick as, or after, its `Finished`; an event is never dropped for that reason. `node_label` (`src/ui/widgets.rs:128`) appends `  ↻<n>` when `retries > 0`, and the output panel shows `Retries: <n>` above the output. Labels without retries are unchanged, so the existing widget tests stand.
- The executor is built when the TUI starts. If an edit (`e`) changes `[provider]`, the reload message says `Pipeline reloaded. Provider settings apply after restarting the TUI.`, so a user is not misled.

**8. Cache (`src/replay/`).** No change. Retries run inside the executor that `CachedExecutor` and `RecordingExecutor` wrap, so a hit never reaches them and `put` runs only after `Ok` (AC12). Nothing about the provider enters the key.

### Files touched

| File | Change |
|---|---|
| `src/config/mod.rs` | `ProviderSpec`, `Dag::provider`, validation, unit tests |
| `src/config/error.rs` | `ConfigError::InvalidProvider`, `ConfigError::GeneratedProvider` |
| `src/planner.rs` | `validate` refuses `[provider]` |
| `src/engine/mod.rs` | task-local deadline, `timeout_at`, `node_deadline`, `deadline_for`, docs of `execute` |
| `src/nodes/provider.rs` | new: constants, `Provider`, `KeyLookup` |
| `src/nodes/retry.rs` | new: classification, backoff, `Retry-After`, the loop, `Jitter`, `FullJitter`, `RetryObserver`, `RetryEvent`; unit tests and proptest |
| `src/nodes/llm.rs` | executor holds the provider; own timeout and `BASE_URL`/`API_KEY_VAR` removed; uses the loop |
| `src/nodes/mod.rs` | exports |
| `src/main.rs` | key check, warning, executor construction, `StderrRetries` |
| `src/ui/mod.rs`, `src/ui/state.rs`, `src/ui/widgets.rs` | retry events, `NodeRun::retries`, label, reload message |
| `Cargo.toml` | `fastrand = "2.5"`, `httpdate = "1.0"` (both already built for rig, see below); dev-dependency `tokio = { version = "1.54", features = ["test-util"] }` for paused-clock tests (`full` does not include `test-util`) |
| `tests/provider_retries.rs` | new, with the mock server and the fake transport |
| `tests/cli.rs`, `tests/planner.rs`, `tests/nodes.rs`, `tests/per_node_hashing.rs` | key variable changes (below) |
| `README.md` | Prerequisites (`README.md:33`), Run It (`README.md:72`), a `[provider]` example |

Not touched: `ci/`, `bench/`, `src/replay/`, `src/diff.rs`.

**Existing tests changed on purpose (AC2).** `tests/nodes.rs:149-160` removes both variables and expects `environment variable DAG_AGENT_API_KEY is not set`. `tests/planner.rs:173` and `tests/cli.rs:14` remove both variables; `tests/planner.rs:183` expects `DAG_AGENT_API_KEY not set`. Not listed in AC2 but needed: `tests/per_node_hashing.rs:54` also removes `DAG_AGENT_API_KEY` (otherwise a developer's own key would reach the binary), and `tests/per_node_hashing.rs:325` asserts that stderr contains no `API_KEY` at all instead of no `FREELLMAPI_API_KEY`, which keeps that test's intent (no key error before the refusal).

**Public API changes:** new `config::ProviderSpec`, `Dag::provider` (a new public field: a breaking change for code that builds `Dag` with a struct literal; nothing in this repository does), `ConfigError::InvalidProvider` and `ConfigError::GeneratedProvider` (breaking: `ConfigError` is not `#[non_exhaustive]`); `engine::node_deadline`, `engine::deadline_for`; `nodes::{Provider, KeyLookup, Jitter, FullJitter, RetryObserver, RetryEvent, API_KEY_VAR, LEGACY_API_KEY_VAR, BASE_URL_VAR, DEFAULT_BASE_URL}`; `RigNodeExecutor::{with_provider, with_jitter, with_retry_observer, with_http_client}`; `RigNodeExecutor` loses `Copy`; `ui::App::with_retry_events`; `ui::NodeRun::retries` (breaking for code that builds `NodeRun` with a struct literal). `NodeExecutor` and `NodeError` do not change. Every new item gets a `///` comment.

### Test plan

**Two test doubles in `tests/provider_retries.rs`, no new crate (Decision 02.5).**

- *Mock HTTP server* (about 100 lines on `tokio::net::TcpListener`): accepts HTTP/1.1, reads headers and a `Content-Length` body, answers from a script (`Status(code, headers)`, `Ok(text)` as an OpenAI chat-completion body, `Hang`), sends `Connection: close` on every response and closes the connection (so reqwest's pool never reuses a socket the mock has closed, which would show up as a spurious retry), and records every request (path, `Authorization` header). Used in real time, for tests that count requests or check where they went, and by the binary tests through `[provider] base_url` or `DAG_AGENT_BASE_URL`, with `backoff_base_ms = 1` in their TOML so they stay fast. A crate such as `wiremock` would add a dozen dev-only crates for what this needs.
- *Fake transport*: an `HttpClientExt` that returns what `rig_reqwest` returns for the same reply (`Error::non_success_with_details(status, headers, body)` for non-2xx, `Error::transient(..)` for a refused connection), after a scripted `tokio::time::sleep`, and records each request's `tokio::time::Instant`. Used through `with_http_client` under `#[tokio::test(start_paused = true)]` for every test that measures time (AC6–AC9). Real sockets are not used under a paused clock: tokio advances paused time whenever no task is ready, including while a reply is still in the kernel, so a test of "a reply at 45 s within a 60 s cap" over a socket could see the cap fire first. `fake_and_mock_agree` checks that a 503 with `Retry-After: 2`, a 401 and a refused connection are classified the same through both doubles, so the fake cannot drift from the real path.

In-process tests use `Provider::with_api_key("test-key")` and an injected `env`, never the process environment. Every binary test removes `DAG_AGENT_BASE_URL`, `DAG_AGENT_API_KEY` and `FREELLMAPI_API_KEY` and sets only what it tests, so a developer's own settings cannot redirect it; that includes the `run` helpers of `tests/cli.rs:11-17`, `tests/planner.rs:168-176` and `tests/per_node_hashing.rs:51-57`.

| AC | Tests |
|---|---|
| AC1 | `endpoint_from_toml` (binary; `[provider] base_url` = mock A; the mock records 3 requests for `pipeline.toml`'s 3 nodes, path `/v1/chat/completions`); `env_overrides_toml_endpoint` (binary; TOML = mock A, `DAG_AGENT_BASE_URL` = mock B; A records 0, B 3); `default_endpoint_is_unchanged` (`Provider::from_config(None, &no_env).base_url() == "http://localhost:3001/v1"`; a real request to port 3001 is not made, since a developer's endpoint may be running there; so this checks the resolution, not `main`'s wiring of it, which `endpoint_from_toml` and `env_overrides_toml_endpoint` cover for the other two cases) |
| AC2 | `api_key_from_env` (binary; `DAG_AGENT_API_KEY=k1` → every request has `Authorization: Bearer k1`; and with `api_key_env = "MY_KEY"`, `MY_KEY=k2` → `Bearer k2`); `legacy_key_warns_once` (binary, 3-node pipeline, only `FREELLMAPI_API_KEY` set; 3 requests with that key; stderr has exactly 1 line containing `deprecated`); `tests/cli.rs::new_key_passes_run_check` (only `DAG_AGENT_API_KEY` set, `base_url` a closed local port, `max_attempts = 1`: exit 1 with a provider error, stderr has no `not set`); `tests/cli.rs::missing_key_error_names_new_variable`; the grep in AC2 prints `2`; `src/nodes/provider.rs::tests::lookup_key_cases` (in code, var, legacy, missing, empty, custom `api_key_env` without fallback) |
| AC3 | `transient_errors_are_retried` (in-process, real mock, `Zero` jitter: 429, 429, 200 → `Ok`, 3 requests; 503, 503, 200 → same; refused then 200 through the fake transport (`Error::transient`, then 200): 2 requests. A real refusal is covered by `fake_and_mock_agree`, which sends one request to a closed port; no test relies on rebinding a released port, which the OS may hand out again) |
| AC4 | `permanent_errors_are_not_retried` (400 and 401 → 1 request each, `NodeError::ProviderError`) |
| P3 | `quota_429_is_not_retried` (in-process, real mock: 429 with body `{"error":{"code":"insufficient_quota","message":"…"}}` → 1 request, `NodeError::ProviderError` whose message contains `insufficient_quota`); `other_429_is_retried` (429 with body `{"error":{"code":"rate_limit_exceeded"}}`, then 429 with a non-JSON body, then 200 → 3 requests, `Ok`); `src/nodes/retry.rs::tests::quota_code_classification` (the two bodies above, a body without `error`, `insufficient_quota` on a 503 (retried: the rule is for 429 only)) |
| AC5 | `retries_stop_at_max_attempts` (in-process, real mock, `Zero` jitter; always 500, `timeout_ms = 600000`: 3 requests, message contains `3 attempts` and `500`); `max_attempts_is_configurable` (`max_attempts = 5` → 5) |
| AC6 | `backoff_is_bounded` (fake, paused; jitter `Zero` and `Full` (returns the bound); default settings: waits recorded between requests are 0 and 0, then 500 ms and 1 s; `max_attempts = 10`, `Full`: waits 0.5, 1, 2, 4, 8, 8, 8, 8, 8 s, none above 8 s; `backoff_base_ms = 100`, `backoff_max_ms = 300` changes them accordingly); `src/nodes/retry.rs::tests::backoff_bound` **proptest**: for any attempt 1–64, base and cap up to one hour, and any value a `Jitter` returns, the wait is in `[0, min(cap, base × 2^(n−1))]` and computing it never panics |
| AC7 | `retry_after_on_429_and_503` (fake, paused: `Retry-After: 12` on 429 and on 503 → next request 12 s later, longer than the 8 s cap); `retry_after_ignored_on_other_status` (500 with `Retry-After: 1`, `Full` jitter → wait is 500 ms); `retry_after_past_budget_fails_at_once` (`timeout_ms = 55000`, 429 with `Retry-After: 3600` at t = 0 → error at t = 0, exactly `provider error: default: 429, Retry-After 3600 s exceeds remaining budget 55 s`, 1 request); `src/nodes/retry.rs::tests::retry_after_http_date`; `src/nodes/retry.rs::tests::huge_retry_after_does_not_panic` (`Retry-After: 18446744073709551615` ends the turn with `ProviderError`) |
| AC8 | `retries_respect_the_node_time_budget` (through `engine::execute` with `timeout_ms = 500`: a fake that answers 503 after 100 ms with `Full` jitter, so the first backoff (500 ms) would end at 600 ms, past the deadline: `EngineError::NodeFailed` with `ProviderError` naming 1 attempt and `HTTP 503`, at t = 100 ms; a fake that answers 503 at once with `Zero` jitter: `ProviderError` after 3 attempts, at t = 0; never `EngineError::Timeout`; no request recorded after the deadline. A 503 that is still in flight when the budget ends is AC9's `Timeout` case, not this one); `grep -n 'timeout' src/nodes/llm.rs` shows no `budget.timeout_ms` |
| AC9 | all through `engine::execute`, fake, paused: `hung_attempt_is_not_retried` (default budget, `Hang`: `NodeError::Timeout` at t = 60 s exactly, message names `1 attempt` and `` `default` ``, 1 request); `slow_healthy_response_is_not_cut` (200 after 45 s → `Ok`); `attempt_timeout_ms_overrides_cap` (`attempt_timeout_ms = 20000`, `Hang`: fails at 20 s, 1 request); `attempt_timeout_never_exceeds_budget` (`timeout_ms = 30000`, `attempt_timeout_ms = 45000`: fails at 30 s with `NodeError::Timeout`); `retry_cap_is_remaining_budget` (503 after 10 s, injected jitter returning 2 s, then `Hang`: second attempt abandoned at t = 60 s, i.e. its cap was 48 s). Each asserts the result is `NodeFailed`, never `EngineError::Timeout`. Times are compared with 1 ms tolerance, since tokio's timer rounds deadlines up to whole milliseconds. `src/engine/mod.rs::tests::executor_sees_engine_deadline` (an executor records `node_deadline()`; it equals start + `timeout_ms`, and is `None` outside `execute`) |
| AC10 | `verbose_prints_one_line_per_retry` (binary, `--verbose`, mock 503, 503, 200 for one node: exactly 2 lines starting `retry:`, each with the node ID, `attempt 2`/`attempt 3`, `HTTP 503`); `quiet_without_verbose` (same pipeline with and without retries: identical stderr); `src/ui/mod.rs::tests::retry_count_is_shown` (apply `Started`, two retry events, draw on a `TestBackend`: the label shows `↻2` and the output panel `Retries: 2`); `retry_count_survives_late_events` (apply `Finished` with an error first, then the two retry events: the failed node still shows `↻2`; a new run resets it) |
| AC11 | `replay_miss_retries_like_live` (binary, `--replay` with a cache holding `researcher` only, mock 503 then 200 for each of the two misses: 4 requests, exit 0); `replay_without_cache_file_warns` (binary, `--replay`, no file, key set, mock: stderr contains `warning: no cache file at`) |
| AC12 | `only_success_is_cached` (binary, live, mock 503, 503, then 200 for each node: the cache has exactly one line per node, each the 200 response); `tests/replay.rs::errors_are_not_cached` unchanged; the CI replay command |
| AC13 | `plan_uses_env_endpoint` (binary `plan "<goal>" --dry-run`, `DAG_AGENT_BASE_URL` = mock answering a valid pipeline: 1 request, exit 0); `plan_uses_default_endpoint` (the provider `plan` builds, `Provider::from_config(None, &no_env)`, has the default URL; not a real request, as in AC1) |
| AC14 | `src/replay/mod.rs::tests::key_is_sha256_of_all_fields` unchanged; `cargo run -- --config pipeline.toml --validate` exit 0; `src/config/mod.rs::tests::provider_section` (absent, full, unknown field refused, each validation error, including the one-hour bounds); `src/planner.rs::tests::generated_provider_is_refused` |

### Cache format and determinism

- Endpoint, key, attempts, backoff and timeouts are not inputs to `ResponseCache::key` (`src/replay/mod.rs`), which this item does not edit, so every recorded cache, `ci/baseline.jsonl` included, replays unchanged and keeps printing `ci/expected.txt`. No `FORMAT_VERSION` change.
- Jitter only changes when a retry starts, never what is sent or returned. A retried call sends the same request; only the final successful response is stored.
- Same inputs + same cache → same outputs holds: a cache hit returns before the executor runs, so retries cannot happen on a full replay.

### Size and build time

`fastrand` 2.5.0 and `httpdate` 1.0.4 become direct dependencies; both are already compiled into today's release build through `rig-core` (`cargo tree -e normal -i fastrand` and `-i httpdate` on 2026-12-19 both show `rig-core v0.47.2` as the only parent). So no new crate is built: `cargo tree -e normal --prefix none | sort -u | wc -l` must print the same number before and after (checked at step 7). The only dev-dependency change is the `test-util` feature of `tokio`, which is already a dependency: no new crate, and it does not reach the release build. Binary growth is this item's own code (retry loop, provider types, error messages); expected under 30 KiB stripped. The stripped release size before and after goes in the Ready-to-merge commit message, as for item 01.

### Steps (one commit each, test first)

1. **`[provider]` section.** `ProviderSpec`, `Dag::provider`, validation, `ConfigError::InvalidProvider`, the planner's refusal. Tests: `provider_section`, `generated_provider_is_refused`; `--validate` on `pipeline.toml`. (AC14)
2. **Provider and key variables.** `src/nodes/provider.rs`; `RigNodeExecutor` holds a `Provider` (`new`, `with_provider`, `with_http_client`); `main` uses `lookup_key` and prints the warning; `plan` and the TUI build their provider; the existing tests are updated as listed. Introduces the mock server. Tests: `lookup_key_cases`, AC1, AC2 and AC13 tests. Retries do not exist yet, so the mocks only answer 200. (AC1, AC2, AC13)
3. **Deadline from the engine.** Adds the `test-util` dev feature. Task-local, `timeout_at`, `node_deadline`, `deadline_for`; the executor's `timeout` becomes `timeout_at(deadline_for(spec), …)`. Tests: `executor_sees_engine_deadline`; the existing engine timeout tests still pass. (half of AC8)
4. **Retry loop.** `src/nodes/retry.rs`, `Jitter`, `RetryObserver`, `RetryEvent`, `with_retry_observer`, wiring in `RigNodeExecutor`; introduces the fake transport. Tests: `fake_and_mock_agree`, `backoff_bound`, `retry_after_http_date`, `quota_code_classification`, then AC3–AC9 and P3 tests. Adds `fastrand` and `httpdate`. (AC3–AC9, P3)
5. **Visibility.** `StderrRetries` under `--verbose`, TUI retry count and reload message. Tests: AC10 tests. (AC10)
6. **Replay and cache checks.** Tests: AC11 and AC12 tests (no production code expected; a fix goes here if one fails). README. (AC11, AC12)
7. `/verify`; the CI replay command; dependency count and binary size before and after; rust-reviewer on `git diff master...HEAD`; tick the ACs; `Ready to merge`.

### Decisions on the plan (2026-12-19)

Recorded from the person's answers.

- **P1 Legacy key with a custom `api_key_env`:** no fallback. `FREELLMAPI_API_KEY` is used only when the TOML does not set `api_key_env`; otherwise an unset variable stops the run with "`<name>` not set". Approved as planned.
- **P2 `[provider]` in generated pipelines:** `plan` refuses it (`Planner::validate`, `ConfigError::GeneratedProvider`), and the error tells the user to add the `[provider]` section to the saved file by hand.
- **P3 Exhausted quota is permanent:** a 429 whose body has `error.code == "insufficient_quota"` is not retried; the node fails at once with `NodeError::ProviderError` naming the code. Every other 429 is retried as AC3 says. rig 0.47.2 keeps the body (see "What was checked"). Tests: `quota_429_is_not_retried`, `other_429_is_retried`. **Item 03** will treat this error as the end of that provider's turn and fail over to the next provider immediately, like an over-budget `Retry-After` (Decision 02.12).

### Decisions on the build (2026-12-19)

Recorded from the person's answers.

- **B1 Binary growth:** the +79.3 KiB stripped release binary is accepted; no crate was added.
- **B2 Deadline check after the failed attempt:** accepted, as described in "Notes from the build".
- **B3 Reviewer suggestions applied:** `DAG_AGENT_BASE_URL` gets the same `http://`/`https://` check as the TOML's `base_url` (`ProviderSpec::check_base_url`, `Provider::check`), and a bad value fails in `main` before a live run, a replay without a cache file, `--ui` or `plan` starts; a replay whose cache file exists is not checked there, like the key, and a cache miss in it is reported by the node's own check (`--validate` runs nothing and skips it too); `Provider::default()` and `RigNodeExecutor::default()` both resolve the endpoint through `resolve_base_url` and honour `DAG_AGENT_BASE_URL`; `fake_and_mock_agree` uses `Retry-After: 1`. Tests: `tests/provider_retries.rs::invalid_env_endpoint_fails_before_run`, `src/nodes/provider.rs::tests::env_base_url_is_checked`, `tests/provider_retries.rs::defaults_share_endpoint_resolution` (sets `DAG_AGENT_BASE_URL` only in a child process). Public API change: `Provider::default()` now reads the process environment.

- **B4 The API key is redacted from provider error messages:** rig copies provider error bodies verbatim, so the key could reach logs. The executor replaces every exact copy of the key with `<redacted>`, whatever its length, in the `NodeError` it returns (`redact_error`), so stderr, the TUI and library callers get the redacted text; `--verbose` retry lines are written before that error exists, so the retry loop passes each reason through the same `redact` first. A masked or partial copy (`sk-ab…`) is not recognised, nor a trimmed copy of a key whose variable has surrounding spaces. A very short key is replaced wherever its letters occur, which can mangle the rest of a message; that follows "whatever the key's length". Tests: `tests/provider_retries.rs::api_key_is_redacted_from_output` (stdout, stderr with `--verbose`, cache file), `src/nodes/retry.rs::tests::{key_is_redacted_from_retry_reasons, redaction_covers_every_variant}`. The TUI shows only those errors' own text, so it needs no test of its own.

### Notes from the build (2026-12-19)

- **Step 6's instant.** The check `wait >= remaining` and `sleep_until(now + wait)` use one `Instant` read *after* the failed attempt, not the one read at the top of the loop (step 1, which still sets the attempt's cap). With the loop-top instant, a wait could pass the check and still end past the deadline by up to the attempt's own duration. AC8's message for a 503 at t = 100 ms ("remaining budget 0.4 s") needs this reading.
- **The attempt closure takes no argument** (`FnMut()`, not `FnMut(Duration)`): the cap is applied around it with `timeout_at`. `call_with_retries` is crate-private, so no public API is affected.
- All criteria are proven by the tests named in each AC, all under `tests/provider_retries.rs`, `tests/cli.rs` and the unit tests named there. Extra tests beyond the plan: `in_process_executor_uses_configured_endpoint`, `provider_change_needs_a_restart`, `src/nodes/provider.rs::tests::{base_url_resolution, defaults_apply}`, `src/nodes/retry.rs::tests::{classification, retry_after_only_on_429_and_503, seconds_are_formatted, retry_events_are_reported, jitter_above_bound_is_clamped}`, `src/engine/mod.rs::tests::huge_timeout_does_not_overflow`.
- Stripped release binary: 13 740 728 bytes on `master`, 13 821 888 bytes on this branch: +81 160 bytes (79.3 KiB), above the plan's estimate of under 30 KiB. The growth was not broken down further.
- Release dependency count before and after: 294 (`cargo tree -e normal --prefix none | sort -u | wc -l`).

