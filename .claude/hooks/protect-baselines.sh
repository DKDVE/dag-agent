#!/usr/bin/env bash
# PreToolUse hook: blocks edits to the CI determinism baselines.
# Exit code 2 stops the edit and shows the message to Claude.
source "$(dirname "$0")/lib.sh"

path=$(json_field file_path "$(cat)")
case "$path" in
  */ci/baseline.jsonl | ci/baseline.jsonl | */ci/expected.txt | ci/expected.txt)
    cat >&2 <<'EOF'
Blocked: ci/baseline.jsonl and ci/expected.txt are the CI determinism baselines.
They must only be re-recorded by a person from a live run, with the commands in
the README's "CI Integration" section. If the change needs new baselines, stop and
tell the person which commands to run and why.
EOF
    exit 2
    ;;
esac
exit 0
