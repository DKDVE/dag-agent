#!/usr/bin/env bash
# Shared helpers for the Claude Code hooks. Hooks receive one JSON object on stdin.

# Prints the value of a top-level or nested string field such as "file_path".
# Uses python3 when available and falls back to sed, so hooks keep working on
# machines without python3. Backslashes in Windows paths become forward slashes.
json_field() {
  local field=$1 input=$2
  if command -v python3 >/dev/null 2>&1; then
    printf '%s' "$input" | python3 -c '
import json, sys
field = sys.argv[1]
def find(value):
    if isinstance(value, dict):
        if isinstance(value.get(field), (str, bool)):
            return value[field]
        for child in value.values():
            found = find(child)
            if found is not None:
                return found
    return None
try:
    found = find(json.load(sys.stdin))
except ValueError:
    found = None
if isinstance(found, bool):
    print("true" if found else "false")
elif found is not None:
    print(found.replace("\\", "/"))
' "$field"
  else
    printf '%s' "$input" | tr -d '\n' |
      sed -n "s/.*\"$field\"[[:space:]]*:[[:space:]]*\"\\([^\"]*\\)\".*/\\1/p; s/.*\"$field\"[[:space:]]*:[[:space:]]*\\(true\\|false\\).*/\\1/p" |
      head -n 1 | sed 's#\\\\#/#g; s#\\#/#g'
  fi
}
