---
name: review-refine
description: Run a closed-loop fix, HEAD verification, finding compaction, and re-review cycle inside an isolated anvil worktree until zero findings remain.
---
# Review Refine

1. Inspect open findings via `anvil.finding_list(open_only: true)` and apply valid `suggested_patch` fixes with `anvil.finding_apply` or minimal scoped edits inside `.anvil/worktrees/<task_id>`.
2. Run `anvil.finding_compact` to prune stale/resolved findings and re-anchor shifted line numbers after commits.
3. Run `anvil.verify_run` against the task worktree to confirm clean `HEAD` compilation, clippy, behavioral tests, and AST anti-tautology lints.
4. Re-run `code-review` (`anvil.review_pack` -> `anvil.review_ingest`) until verdict is `pass` or `pass_with_nitpicks` with zero open blocking findings.
