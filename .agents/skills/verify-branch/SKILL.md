---
name: verify-branch
description: Run HEAD-stamped Rust build, clippy, behavioral tests, and AST anti-tautology checks via anvil MCP before opening a PR or claiming a task is done.
---
# Verify Branch

1. Call `anvil.verify_run` against the current worktree (or active `task_id`).
2. If any anti-tautology lint or test fails, fix the implementation or replace source-reading, assertionless, or self-mocking tests with behavioral integration tests.
3. Call `anvil.review_status` and ensure an independent `code-review` subagent pass has completed for any `pending` post-commit job or unreviewed `HEAD` commit on the task/branch.
4. Call `anvil.finding_list` with `open_only: true` and resolve or refine all open findings (`review-refine` / `anvil.finding_resolve`) until zero remain open.
5. Close verified tasks with `anvil.intent_close` (or transfer via `anvil.intent_handoff`) and report `verified_facts` tied to the current `HEAD` SHA separately from `inferences` and `unverified_assumptions`.
