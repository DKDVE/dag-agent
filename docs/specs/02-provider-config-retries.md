# 02 — Configurable provider, retries and backoff

**Status:** In review
**Backlog item:** 02 · **Depends on:** none

## What

A user points dag-agent at any OpenAI-compatible endpoint without rebuilding, either in a `[provider]` section of the pipeline TOML or with the `DAG_AGENT_BASE_URL` environment variable, and sets the API key in `DAG_AGENT_API_KEY`. `[provider]` is shorthand for a single provider named `default`, in the same schema that item 03 extends with named providers. A live run survives transient provider failures: a rate-limit (HTTP 429), a server error (5xx) or a dropped connection is retried with backoff, inside the node's single time budget, before the node fails. A request that hangs is cut after 20 s and is not retried on the same provider; with one provider the node then fails with a timeout, and item 03 sends it to the next provider instead. With `--verbose`, each retry is shown.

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
| Reliable | + | Transient failures no longer fail the run; one time budget per node instead of two competing timers; a hung attempt is cut at 20 s instead of using the whole budget. |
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

- [ ] AC1 — Endpoint: with `[provider] base_url = <mock URL>` in the pipeline TOML, a run sends its requests to the mock. With `DAG_AGENT_BASE_URL` also set to a second mock, requests go to the second mock only. With neither, the base URL is `http://localhost:3001/v1`. (checked by: `tests/provider_retries.rs::endpoint_from_toml`, `tests/provider_retries.rs::env_overrides_toml_endpoint`, `tests/provider_retries.rs::default_endpoint_is_unchanged`)
- [ ] AC2 — API key: the key is read from the variable named by `[provider] api_key_env`, default `DAG_AGENT_API_KEY`. When that variable is unset and `FREELLMAPI_API_KEY` is set, the key is taken from `FREELLMAPI_API_KEY` and stderr shows exactly one deprecation warning for the whole run, whatever the number of nodes. The pre-run key check (`src/main.rs:327-330`) accepts a run with only `DAG_AGENT_API_KEY` set, and with no key set its error names `DAG_AGENT_API_KEY`. Each variable name is defined once in `src/`. The existing tests that assert the old name are updated on purpose: `tests/planner.rs:183`, `tests/nodes.rs:160`, and the `env_remove` calls at `tests/cli.rs:14` and `tests/planner.rs:173`. (checked by: `tests/provider_retries.rs::api_key_from_env`, `tests/provider_retries.rs::legacy_key_warns_once` on a 3-node pipeline counting the warning lines; `tests/cli.rs::new_key_passes_run_check`, `tests/cli.rs::missing_key_error_names_new_variable`; `grep -rEc 'const [A-Z_]+: &str = "(FREELLMAPI|DAG_AGENT)_API_KEY"' src/ | awk -F: '{s+=$2} END {print s}'` prints `2`)
- [ ] AC3 — A provider that answers 429, 429, then 200 produces a successful node and exactly 3 requests. The same for 503, 503, 200 and for a refused connection followed by 200. (checked by: `tests/provider_retries.rs::transient_errors_are_retried`, counting requests at the mock server)
- [ ] AC4 — A provider that answers 400 or 401 gets exactly 1 request and the node fails with `NodeError::ProviderError`. (checked by: `tests/provider_retries.rs::permanent_errors_are_not_retried`)
- [ ] AC5 — With default settings and a `timeout_ms` large enough that the budget never cuts it short, a provider that always answers 500 gets exactly 3 requests, and the error names the attempt count (3) and the last status code (500). Setting the attempt count in `[provider]` to 5 gives exactly 5 requests. (checked by: `tests/provider_retries.rs::retries_stop_at_max_attempts`, `tests/provider_retries.rs::max_attempts_is_configurable`)
- [ ] AC6 — Backoff: with default settings and no `Retry-After`, the wait before retry *n* (n = 1, 2) is between 0 and min(8 s, 500 ms × 2^(n−1)) (full jitter), and no wait is ever longer than 8 s, also when the attempt count is raised to 10. The base delay and cap are configurable in `[provider]`. (checked by: `tests/provider_retries.rs::backoff_is_bounded`, under `tokio::time::pause`, recording each wait, with the random source injected so the test also runs the two edge values 0 and the full bound)
- [ ] AC7 — `Retry-After` is honoured on 429 and 503 only: there the next attempt waits that long instead of the computed backoff, even when it is longer than the 8 s backoff cap. On any other status (e.g. a 500 carrying `Retry-After: 1`) the header is ignored and the computed backoff is used. If the requested wait exceeds the remaining budget, the provider's turn ends at once, without sleeping; with one provider, the node fails with `NodeError::ProviderError` (no time ran out) whose message names the provider, the status, the `Retry-After` value and the remaining budget, e.g. `default: 429, Retry-After 3600 s exceeds remaining budget 55 s`. (checked by: `tests/provider_retries.rs::retry_after_on_429_and_503`, `tests/provider_retries.rs::retry_after_ignored_on_other_status`, `tests/provider_retries.rs::retry_after_past_budget_fails_at_once`, all under `tokio::time::pause`)
- [ ] AC8 — Single time budget: the executor no longer applies its own `timeout_ms`. With `timeout_ms = 500` and a provider that always answers 503, the node fails within 500 ms + 100 ms with `NodeError::ProviderError` reporting the attempts made and the last status, not `EngineError::Timeout`. No backoff sleep is started whose end lies past the node's deadline: that ends the provider's turn at once, and with one provider the node fails then with `ProviderError` saying the backoff exceeds the remaining budget (Decision 02.13). After the deadline no further request reaches the mock server. (checked by: `tests/provider_retries.rs::retries_respect_the_node_time_budget`, under `tokio::time::pause`, with the injected random source of AC6 set so a backoff would end past the deadline; `grep -n 'timeout' src/nodes/llm.rs` shows no use of `budget.timeout_ms`)
- [ ] AC9 — Per-attempt timeout: with the default `timeout_ms = 60000` and a provider that hangs on every request, the first attempt is abandoned after 20 s, no second request is sent, and the node fails at 20 s with `NodeError::Timeout` whose message names the attempt count (1) and the provider (`default`). With `timeout_ms = 10000`, the attempt is abandoned at the node's deadline (10 s), not at 20 s, with the same error. In neither case does the node fail with `EngineError::Timeout`. (checked by: `tests/provider_retries.rs::hung_attempt_is_not_retried`, `tests/provider_retries.rs::attempt_timeout_never_exceeds_budget`, both under `tokio::time::pause`, counting requests at the mock)
- [ ] AC10 — Visibility: with `--verbose`, each retry prints exactly one line to stderr naming the node, the attempt number and the reason; without `--verbose`, a run with retries prints nothing more to stderr than the same run without retries. The TUI shows the retry count on the node. (checked by: `tests/provider_retries.rs::verbose_prints_one_line_per_retry`, `tests/provider_retries.rs::quiet_without_verbose`; `src/ui` unit test `retry_count_is_shown`)
- [ ] AC11 — A CLI `--replay` whose cache misses a node makes a live call for it that retries like any live call, and the existing warning `warning: no cache file at …` (`src/main.rs:321-325`) is still printed when the cache file is missing. (checked by: `tests/provider_retries.rs::replay_miss_retries_like_live`; new test `tests/provider_retries.rs::replay_without_cache_file_warns`, since no test covers that warning today)
- [ ] AC12 — Only the final successful response is written to the cache; failed attempts write nothing. A `--replay` of `ci/baseline.jsonl` still prints `ci/expected.txt`. (checked by: `tests/provider_retries.rs::only_success_is_cached`; existing `tests/replay.rs::errors_are_not_cached`; the CI replay, `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0 (`.github/workflows/dag-agent.yml:15-16`))
- [ ] AC13 — `plan "<goal>"` sends its request to `DAG_AGENT_BASE_URL` when set, otherwise to `http://localhost:3001/v1`. (`plan --refine` uses the refined file's provider; item 04 checks that.) (checked by: `tests/provider_retries.rs::plan_uses_env_endpoint`, `tests/provider_retries.rs::plan_uses_default_endpoint`)
- [ ] AC14 — Endpoint, key and retry settings do not change cache keys: the existing key test passes unchanged, and `pipeline.toml` without a `[provider]` section still loads. (checked by: `src/replay/mod.rs::tests::key_is_sha256_of_all_fields`; `cargo run -- --config pipeline.toml --validate`, exit code 0)

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: retries happen inside the executor that `CachedExecutor` wraps (`src/replay/mod.rs:181-182`), so a cache hit never reaches the retry loop, and `put` runs only after the inner executor returns `Ok`.
- Same inputs + same cache → same outputs: endpoint, key, retry and backoff settings are not part of the key, so recorded caches keep replaying. Backoff jitter changes timing, never output.
- Keep `tokio::spawn` closures `Send`; no `std::sync::Mutex` guard across `.await` while sleeping between attempts.
- Node errors keep using the `NodeError` variants listed in CLAUDE.md (`src/engine/error.rs:36-56`): `ProviderError` when retries run out (AC5, AC8), `ProviderError` also when a `Retry-After` exceeds the remaining budget (AC7); `Timeout` when an attempt hits the 20 s cap or the budget runs out during an attempt (AC9). No new variant.

## Risks and catches

- The status code is lost today: the catch-all arm turns every rig error into a string (`src/nodes/llm.rs:207`). Telling 429 from 400 needs the structured error from rig before it is stringified; whether rig 0.47 exposes the HTTP status and the `Retry-After` header for every case is not yet checked.
- rig's client may already retry some errors internally; if so, retries would multiply. Not yet checked in rig 0.47.2.
- The engine's and the executor's timers (`src/engine/mod.rs:185`, `src/nodes/llm.rs:89`) fire at the same deadline today. Decision 02.4 removes the executor's copy; the executor needs the node's deadline passed to it, which may change the `NodeExecutor` interface (`src/engine/mod.rs:18-28`). The engine's timer stays as the outer guard for executors that ignore the deadline, such as mocks. Because it is set to the same deadline, the executor must return its own `ProviderError` or `Timeout` before the guard fires, or AC8 and AC9 fail at random depending on poll order; how is for the plan.
- The pre-run check refuses live runs and `plan` unless `FREELLMAPI_API_KEY` is set (`src/main.rs:327-330`). Left as is, a user who sets only `DAG_AGENT_API_KEY` or the variable named by `api_key_env` is stopped before any node runs; AC2 covers it.
- `Dag` rejects unknown fields (`src/config/mod.rs:14`), so a TOML with a `[provider]` section fails to load in binaries older than this item. Pipelines without the section are unaffected (AC14).
- `plan "<goal>"` has no pipeline TOML, so it uses `DAG_AGENT_BASE_URL` or the default (Decision 02.9, AC13). Its budget is `NodeBudget::default()` (`src/planner.rs:84`), 60 s (`src/config/mod.rs:75`); a hung planner request fails after 20 s.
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
- **02.7 Per-attempt timeout:** superseded by R1 (20 s, and a timeout is not retried on the same provider).
- **02.8 Visibility:** each retry prints one line to stderr with `--verbose`, and the TUI shows a retry count on the node. Nothing extra without `--verbose`.
- **02.9 Provider for `plan` (answered 2026-12-18):** `DAG_AGENT_BASE_URL`, otherwise the default. With `--refine`, the `[provider]` or default provider of the file being refined (item 04).
- **02.10 `Retry-After` (answered 2026-12-18; revised by 02.12):** honoured on 429 and 503 only. If it asks for a longer wait than the remaining budget, do not sleep.
- **02.11 Budget runs out mid-attempt (answered 2026-12-18):** `NodeError::Timeout`, with a message saying how many attempts were made and on which providers.
- **02.12 Over-budget `Retry-After` (revision of 02.10, 2026-12-18; same decision as 03.11):** an over-budget `Retry-After` ends that provider's turn, not the node. If another provider is left (item 03), fail over to it straight away. Only when no provider is left does the node fail, with `NodeError::ProviderError`, not `Timeout`, because no time ran out. The message names the provider, the status and the `Retry-After` value, e.g. "primary: 429, Retry-After 3600 s exceeds remaining budget 55 s". With a single provider this is the same behaviour as before, with the more accurate error.
- **R1 Per-attempt cap and timeouts (revision of 02.7 and 03.2, 2026-12-18):** each attempt is capped at the smaller of the remaining budget and 20 s. A timeout is never retried on the same provider: it goes straight to the next provider. Retries on the same provider are only for connection errors, 429 and 5xx.
- **R2 One schema (revision of 02.1 and 03.1, 2026-12-18):** `[provider]` is shorthand for a single provider named `default`; `[providers.<name>]` is the full form; using both in one file is a validation error. Item 02 implements only the shorthand; item 03 adds the full form without breaking it.
- **02.13 Backoff past the deadline (answered 2026-12-18; same decision as 03.13):** a computed backoff that would end past the node's deadline ends that provider's turn, like an over-budget `Retry-After` (02.12). With another provider left (item 03) the node fails over at once; otherwise it fails with `NodeError::ProviderError` naming the provider and why its turn ended.

## Open questions

None.

## How

_Left empty until Status is `Approved`._
