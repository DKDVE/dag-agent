#!/usr/bin/env bash
# Stop hook: before Claude finishes, make sure changed Rust code still compiles.
# Skips sessions that changed no Rust or Cargo files (such as spec-only work).
# Exit code 2 sends the errors back to Claude so it fixes them before stopping.
source "$(dirname "$0")/lib.sh"

input=$(cat)
# Claude is already continuing because of this hook: do not loop.
[ "$(json_field stop_hook_active "$input")" = "true" ] && exit 0

cd "$(git rev-parse --show-toplevel 2>/dev/null)" || exit 0
changed=$( (git diff --name-only HEAD 2>/dev/null; git ls-files --others --exclude-standard) |
  grep -E '\.rs$|(^|/)Cargo\.(toml|lock)$')
[ -z "$changed" ] && exit 0
command -v cargo >/dev/null 2>&1 || exit 0

# shellcheck disable=SC2086
if ! output=$(cargo check --all-targets --quiet ${VERIFY_CARGO_FLAGS:-} 2>&1); then
  {
    echo "cargo check fails on the changed code. Fix it before finishing:"
    printf '%s\n' "$output" | tail -n 40
  } >&2
  exit 2
fi
exit 0
