# 02 — Configurable provider, retries and backoff

**Status:** In review
**Backlog item:** 02 · **Depends on:** none

## What

A user points dag-agent at any OpenAI-compatible endpoint without rebuilding, and a live run survives transient provider failures: a rate-limit (HTTP 429), a server error (5xx) or a dropped connection is retried with backoff, inside the node's single time budget, before the node fails.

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
| Reliable | + | Transient failures no longer fail the run; one clear time budget per node. |
| Lightweight | 0 | Backoff needs only `tokio::time` (already a dependency, `Cargo.toml:9`). Whether a mock HTTP server is added as a dev-dependency is an open question; it would not ship in the binary. |

## Why Rust helps here

Nothing specific to retries: Python's `tenacity` or the `openai` client's own retries do the same. The one concrete point: cancelling a retry loop when the node's time budget runs out is a dropped future in tokio, with no thread left running in the background; this is about correctness, not speed.

## Non-goals

- Failing over to a different provider or model (item 03).
- Retrying errors that will not succeed on retry: 4xx other than 429 (bad request, auth, not found), validation errors, token-budget errors.
- Circuit breakers or rate limiting across nodes.

## Acceptance criteria

- [ ] AC1 — The endpoint can be set without rebuilding (by the mechanism answered by Open question 1), and a run uses it. With no setting, the default stays `http://localhost:3001/v1`. (checked by: `tests/provider_retries.rs::endpoint_is_configurable` against a local mock server; `tests/provider_retries.rs::default_endpoint_is_unchanged`)
- [ ] AC2 — The API key variable name is defined in exactly one place in `src/`. (checked by: `grep -rn '"FREELLMAPI_API_KEY"' src/ | wc -l` prints `1`)
- [ ] AC3 — A provider that answers 429, 429, then 200 produces a successful node and exactly 3 requests. The same for 503, 503, 200 and for a refused connection followed by 200. (checked by: `tests/provider_retries.rs::transient_errors_are_retried`, counting requests at the mock server)
- [ ] AC4 — A provider that answers 400 or 401 gets exactly 1 request and the node fails with `NodeError::ProviderError`. (checked by: `tests/provider_retries.rs::permanent_errors_are_not_retried`)
- [ ] AC5 — With a `timeout_ms` large enough that the budget never cuts it short, a provider that always answers 500 gets exactly the configured maximum number of attempts (N, the default answered by Open question 3), and the error names the number of attempts and the last status code. (checked by: `tests/provider_retries.rs::retries_stop_at_max_attempts`)
- [ ] AC6 — Single time budget: with `timeout_ms = 500` and a provider that always answers 503, the node fails within 500 ms + 100 ms, with an error that reports the provider failure and the attempts made, not a bare timeout. No backoff sleep is started whose end lies past the node's deadline, and after the deadline no further request reaches the mock server. (checked by: `tests/provider_retries.rs::retries_respect_the_node_time_budget`, using `tokio::time::pause` where possible)
- [ ] AC7 — When a 429 carries a `Retry-After` header, the next attempt waits at least that long, or the node fails at once if the wait exceeds the remaining budget. (checked by: `tests/provider_retries.rs::retry_after_is_honoured`)
- [ ] AC8 — Only the final successful response is written to the cache; failed attempts write nothing. A `--replay` of `ci/baseline.jsonl` still prints `ci/expected.txt`. (checked by: `tests/provider_retries.rs::only_success_is_cached`; existing `tests/replay.rs::errors_are_not_cached`; the CI replay, `cargo run --release -- --config pipeline.toml --replay --cache ci/baseline.jsonl > actual.txt && diff ci/expected.txt actual.txt`, exit code 0 (`.github/workflows/dag-agent.yml:15-16`))
- [ ] AC9 — Retry and endpoint settings do not change cache keys: the existing key test passes unchanged. (checked by: `src/replay/mod.rs::tests::key_is_sha256_of_all_fields`)

## Constraints from CLAUDE.md

- Every LLM call goes through `ResponseCache`: retries happen inside the executor that `CachedExecutor` wraps (`src/replay/mod.rs:181-182`), so a cache hit never reaches the retry loop, and `put` runs only after the inner executor returns `Ok`.
- Same inputs + same cache → same outputs: endpoint, retry and backoff settings are not part of the key, so recorded caches keep replaying. Backoff jitter (if any) changes timing, never output.
- Keep `tokio::spawn` closures `Send`; no `std::sync::Mutex` guard across `.await` while sleeping between attempts.
- Node errors keep using the `NodeError` variants listed in CLAUDE.md (`src/engine/error.rs:36-56`); no new variant without a person's decision.

## Risks and catches

- The status code is lost today: the catch-all arm turns every rig error into a string (`src/nodes/llm.rs:207`). Telling 429 from 400 needs the structured error from rig before it is stringified; whether rig 0.47 exposes the HTTP status for every case is not yet checked.
- rig's client may already retry some errors internally; if so, retries would multiply. Not yet checked in rig 0.47.2.
- The engine's and the executor's timers (`src/engine/mod.rs:185`, `src/nodes/llm.rs:89`) fire at the same deadline, so which error a user sees today depends on which timer is polled first.
- The planner uses the same executor (`src/main.rs:171`), so `plan` gets retries too; its budget is `NodeBudget::default()` (`src/planner.rs:84`), 60 s (`src/config/mod.rs:75`).
- The TUI holds the live executor in an `Arc` (`src/ui/runner.rs:73-77`); configuration must reach it the same way as for the CLI.
- An endpoint set in TOML would be committed with the pipeline; an API key must never be accepted there.

## Open questions

1. Where is the endpoint set: in the pipeline TOML (per pipeline or per node), a CLI flag, an environment variable, or several with a defined precedence?
2. Should the API key variable keep the name `FREELLMAPI_API_KEY`, become configurable, or gain a generic alias?
3. Default maximum attempts and backoff curve (base delay, cap, jitter or none)? Configurable per node in `budget`, globally, or not at all?
4. Which of the two timers survives as "the" time budget: the engine's (covers every executor, including mocks) or the executor's?
5. Is adding a mock HTTP server as a dev-dependency acceptable for the tests, or should tests use a fake at the executor boundary only?
6. A CLI `--replay` that misses the cache falls through to a live call, since the CLI uses the same `CachedExecutor(RigNodeExecutor)` for live and replay runs (`src/main.rs:141-144`, `src/main.rs:307-308`); only the TUI replay uses an offline executor (`src/ui/runner.rs:81-82`, `src/ui/runner.rs:155-168`). Should such a miss retry like a live call, or fail at once?
7. Should each attempt have its own timeout? Without one, a single hung attempt uses the whole node budget and no retry runs.
8. Should retried attempts be visible to the user (stderr in `--verbose`, TUI status)?

## How

_Left empty until Status is `Approved`._
