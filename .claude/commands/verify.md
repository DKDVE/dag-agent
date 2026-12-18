---
description: Run the full quality gate (fmt, clippy, tests, CI replay) and fix what fails.
---

Run `bash .claude/scripts/verify.sh` from the repository root.

- If it passes, reply with its summary line and stop.
- If it fails, read the first failing step's output, fix the cause in the code (never by weakening a test, adding `#[allow(...)]`, or editing `ci/expected.txt` or `ci/baseline.jsonl`), and run it again. Stop after three rounds and report what still fails.
