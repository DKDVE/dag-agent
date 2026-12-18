#!/usr/bin/env bash
# PostToolUse hook: formats a Rust file right after Claude edits it.
# Never blocks: a formatting problem is reported by /verify instead.
source "$(dirname "$0")/lib.sh"

path=$(json_field file_path "$(cat)")
case "$path" in
  *.rs)
    if [ -f "$path" ] && command -v rustfmt >/dev/null 2>&1; then
      rustfmt --edition 2021 "$path" >/dev/null 2>&1
    fi
    ;;
esac
exit 0
