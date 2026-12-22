# Feature specs

Every feature goes through the same gates: **what and why first, then how, then code.**
Claude Code drafts each stage. A person approves each stage by editing the `Status` line.
Claude Code never approves its own work.

## Status flow

```text
Draft ──▶ In review ──▶ Approved ──▶ Plan in review ──▶ Plan approved ──▶ In progress ──▶ Ready to merge ──▶ Done
 (Claude)   (Claude)     (HUMAN)        (Claude)           (HUMAN)          (Claude)          (Claude)       (HUMAN)
```

| Status | Who sets it | Meaning |
|---|---|---|
| `Draft` | Claude | The spec is being written |
| `In review` | Claude | What/why is done and the spec-reviewer has checked it. Waiting for a person. |
| `Approved` | **Person** | What/why is accepted. Claude may now write the plan (the "How" section). |
| `Plan in review` | Claude | The plan is written. Waiting for a person. |
| `Plan approved` | **Person** | Claude may now write code on a feature branch. |
| `In progress` | Claude | Code is being written on `feat/NN-slug` |
| `Ready to merge` | Claude | `/verify` passes and the rust-reviewer has checked it. Committed locally, never pushed. |
| `Done` | **Person** | Merged |

## Commands
| Command | What it does |
|---|---|
| `/write-specs` | Writes a spec for every backlog item that has none. No code changes. |
| `/next-feature` | Moves the first unfinished item forward by **one** stage, then stops. |
| `/verify` | Runs the full quality gate: fmt, clippy, tests, CI replay. |

## Index

Items are worked on in this order. The backlog, with evidence from the code, is in [BACKLOG.md](BACKLOG.md).

| # | Item | Spec | Status |
|---|---|---|---|
| 00 | Evidence for "why Rust" (benchmarks) | [00-why-rust-benchmarks.md](00-why-rust-benchmarks.md) | Done |
| 01 | Per-node input hashing | [01-per-node-input-hashing.md](01-per-node-input-hashing.md) | Done |
| 02 | Configurable provider, retries and backoff | [02-provider-config-retries.md](02-provider-config-retries.md) | Done |
| 03 | Multi-provider failover | [03-multi-provider-failover.md](03-multi-provider-failover.md) | Done |
| 04 | Iterative plan refinement | [04-iterative-plan-refinement.md](04-iterative-plan-refinement.md) | Done |
| 05 | Toolchain and build hygiene | [05-toolchain-build-hygiene.md](05-toolchain-build-hygiene.md) | Done |
| 08 | Load the cache once (in-memory index) | [08-cache-in-memory-index.md](08-cache-in-memory-index.md) | Done |
| 00b | README numbers (after 05) | [00-why-rust-benchmarks.md](00-why-rust-benchmarks.md) (AC5, second half; Decision 00.10) | Done |
| 06 | `cargo publish` readiness | [06-cargo-publish-readiness.md](06-cargo-publish-readiness.md) | Done |
| 07 | WASM sandbox for tools | [07-wasm-tool-sandbox.md](07-wasm-tool-sandbox.md) | Done |
| 09 | Stable replay timings in the benchmark | [09-stable-replay-timings.md](09-stable-replay-timings.md) | In review |
| 09b | Stable replay timings: the fix | — | Not started |
| 10 | Visible input truncation | — | Not started |
