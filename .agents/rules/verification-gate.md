---
trigger: model_decision
description: "Verification gate requiring HEAD-stamped verify_run checks and epistemic separation before claiming completion."
---
# Verification Gate

- Before claiming any implementation or bug fix is complete, run `anvil verify` (or MCP `verify_run`) on the active workspace or worktree.
- Verify that `clean_stamp` is `true` and matches the current `git rev-parse HEAD` with no subsequent uncommitted edits.
- Report `verified_facts`, `inferences`, and `unverified_assumptions` separately.
- If blocked, emit a typed blocker (`condition`, `evidence`, `action_needed`) instead of guessing or skipping checks.
