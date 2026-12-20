# dag-agent — Deterministic Multi-Agent DAG Runtime

## Stack
- Rust 1.97.1+, edition 2021
- tokio (multi-thread) for async
- rig for LLM calls
- serde + toml for DAG config
- anyhow at binary boundaries, thiserror in library modules

## Commands
- Build: cargo build
- Check (fast): cargo check
- Test: cargo test
- Single test: cargo test <name>
- Lint: cargo clippy --all-targets -- -D warnings
- Format: cargo fmt
- Run: cargo run -- --config pipeline.toml

## Architecture
- src/config/ — TOML parsing, NodeSpec, AgentSpec, NodeBudget
- src/engine/ — topological sort, ready-queue dispatch, concurrency
- src/nodes/ — agent node implementations (rig calls)
- src/state/ — typed state passed between nodes
- src/replay/ — response cache, per-node JSONL logging, re-run
- src/main.rs — CLI entry point
- src/diff.rs — --diff (binary only): pairs cache entries by node ID and names why a node changed

## Conventions
- All async tests use #[tokio::test] (NOT #[test])
- Never hold a std::sync::Mutex guard across .await — use tokio::sync::Mutex
- No .unwrap() or .expect() outside tests/
- No clone() to silence the borrow checker — restructure instead
- No unsafe without a // SAFETY: comment
- Pin deps to minor version (e.g. tokio = "1.43", not "1")
- All public items have /// doc comments

## Error Handling
- Library modules: thiserror enum in src/<module>/error.rs
- Binary (main.rs): anyhow::Result<()> with .context()
- Node errors: NodeError enum with variants:
  BudgetExhausted, Timeout, ProviderError, ValidationError, CycleDetected

## Critical Rules
- The DAG executor must be deterministic: same inputs + same cache → same outputs
- Every LLM call must go through ResponseCache — never call the provider directly
- Topological sort must reject cycles at load time with a clear error
- Do NOT add Rc<RefCell<...>> or unsafe to satisfy the borrow checker
- Keep tokio::spawn closures Send-safe (owned data, no references)

## Development Workflow
- Every feature has a spec in docs/specs/ and moves through the status gates in docs/specs/README.md
- What/why first, then how, then code. Never write code for a spec whose Status is not `Plan approved`
- Only a person sets `Approved`, `Plan approved` and `Done`. Never set them yourself
- In approved spec text you may, without asking, update stale path:line references and add dated '(resolved by item NN)' notes; never change wording, decisions or acceptance criteria
- Commands: /write-specs (specs only), /next-feature (one stage of one item), /verify (full gate)
- Subagents: spec-reviewer (before a spec goes to a person), rust-reviewer (before Ready to merge)
- Questions that only affect how a later item is built go in that spec's Open questions marked "(plan stage)"; they don't block approval and don't start a new review round
- Work on feat/NN-slug branches. Commit locally; never push, merge or open a pull request
- Never edit ci/baseline.jsonl or ci/expected.txt (a hook blocks it); a person re-records them
- Every feature is judged on three goals: faster, reliable, lightweight. A cost to one needs a containment plan (e.g. a Cargo feature off by default)
- Claims that Rust helps must be specific and measurable; LLM latency is network-bound and Rust does not change it
- Plans do not estimate binary-size growth; the build measures the stripped release binary before and after and records both numbers in the spec

## Testing
- Unit tests at bottom of each module (#[cfg(test)] mod tests)
- Integration tests in tests/ (one file per feature)
- Property-based tests (proptest) for topological sort invariants
