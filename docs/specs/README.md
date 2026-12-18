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
| 00 | Evidence for "why Rust" (benchmarks) | — | Not started |
| 01 | Per-node input hashing | — | Not started |
| 02 | Configurable provider, retries and backoff | — | Not started |
| 03 | Multi-provider failover | — | Not started |
| 04 | Iterative plan refinement | — | Not started |
| 05 | Toolchain and build hygiene | — | Not started |
| 06 | `cargo publish` readiness | — | Not started |
| 07 | WASM sandbox for tools | — | Not started |
