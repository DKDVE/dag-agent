# Test tools

Three WebAssembly tools used by `tests/wasm_tools.rs` and `benches/wasm_tool_call.rs`. The compiled files are committed, so the tests need no WebAssembly toolchain. All are ordinary Rust `std` programs built against `wit/tool.wit`.

| File | Source | What it does | SHA-256 |
|---|---|---|---|
| `add.wasm` | `add/` | Adds two integers given as text | `fd8bc10a5cf2eede8c6fe8d3c4c009d7beab12d71864207afc33b1478a8b9999` |
| `probe.wasm` | `probe/` | Tries what a tool may and may not do | `e7bf372ebc656569ff749e9dd380bea8812c511a03d179f92f7844a69ea0d686` |
| `http.wasm` | `http/` | Sends an HTTP request, which is denied | `f77c9f73a89c7a8883259d2ad5868411aad5f5f76b783206a5ee744eb9af462b` |

Built with rustc 1.100.1 (20ddd0171 2026-11-25). To rebuild them, from this folder:

```bash
rustup target add wasm32-wasip2
```

```bash
for tool in add probe http; do
  (cd "$tool" && RUSTFLAGS="--remap-path-prefix=$HOME=/home" \
    cargo build --locked --release --target wasm32-wasip2 --target-dir "/tmp/dag-agent-$tool")
  cp "/tmp/dag-agent-$tool/wasm32-wasip2/release/$tool.wasm" .
done
```

The target directories are outside the repository, so a build leaves no untracked files here. Another Rust version gives other bytes: update the table, and compare AC7's numbers in `docs/specs/07-wasm-tool-sandbox.md`, which were measured with this `add.wasm`.
