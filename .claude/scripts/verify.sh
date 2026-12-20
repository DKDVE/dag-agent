#!/usr/bin/env bash
# Full quality gate for dag-agent. Used by /verify and safe to run in CI.
# Extra cargo flags can be passed with VERIFY_CARGO_FLAGS, e.g.
#   VERIFY_CARGO_FLAGS=--ignore-rust-version bash .claude/scripts/verify.sh
set -uo pipefail

cd "$(git rev-parse --show-toplevel 2>/dev/null || pwd)" || exit 1
flags=${VERIFY_CARGO_FLAGS:-}
actual=$(mktemp)
trap 'rm -f "$actual"' EXIT

step() {
  local name=$1
  shift
  printf '==> %s\n' "$name"
  if ! "$@"; then
    printf '\nverify: FAILED at "%s"\n' "$name"
    exit 1
  fi
}

replay() {
  # Same check as .github/workflows/dag-agent.yml, on the debug build the
  # tests already compiled. Needs no API key.
  # shellcheck disable=SC2086
  cargo run --quiet $flags -- --config pipeline.toml --replay \
    --cache ci/baseline.jsonl >"$actual" &&
    diff -u ci/expected.txt "$actual"
}

# shellcheck disable=SC2086
step "cargo fmt --check" cargo fmt --all -- --check
# shellcheck disable=SC2086
step "cargo clippy" cargo clippy $flags --all-targets --quiet -- -D warnings
# The build without the terminal UI (spec 05, Decision 05.10). Lints and tests
# of that build run in CI only.
# shellcheck disable=SC2086
step "cargo check --no-default-features" cargo check $flags --no-default-features --all-targets --quiet
# shellcheck disable=SC2086
step "cargo test" cargo test $flags --quiet
step "CI replay is byte-identical" replay

printf '\nverify: all checks passed (fmt, clippy, check without default features, tests, CI replay)\n'
