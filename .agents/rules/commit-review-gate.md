---
trigger: always_on
description: "Require an independent code-review subagent pass for every commit and PR before completion, intent_close, or pr_bundle."
---
# Commit & PR Review Gate

- Every commit and PR in this repository requires a `code-review` pass by an **independent reviewer subagent** (never self-review by the author agent), across all task tiers (`quick`, `standard`, `arch`).
- Before calling `intent_close`, `pr_bundle`, or reporting committed work complete, call `review_status` for the active `task_id` or branch to check for `pending` post-commit jobs or unreviewed `HEAD` commits.
- If any `pending` job or unreviewed commit exists, launch a fresh reviewer subagent with the `code-review` skill (`review_pack` -> `review_ingest` with `job_id` when closing a `pending` job, or `finding_open` under `anvil-reviewer`), skipping compiler/clippy/format/AST checks already covered by `verify_run`.
- If open findings remain, resolve them via `review-refine` (`finding_apply` or scoped worktree edits -> `finding_compact` -> `verify_run` -> re-review) or record rebuttals/suppressions (`finding_comment` / `learning_add`) until `open_findings == 0`.
