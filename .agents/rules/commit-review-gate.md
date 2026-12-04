---
trigger: always_on
description: "Require an independent code-review subagent pass for every commit and PR before completion, intent_close, or pr_bundle."
---
# Commit & PR Review Gate

- Every commit and PR in this repository requires a `code-review` pass by an **independent reviewer subagent** (never self-review by the author agent), across all task tiers (`quick`, `standard`, `arch`).
- Before calling `intent_close`, `pr_bundle`, or reporting committed work complete, call `review_status` both with `task_id` (for task-scoped work) and without `task_id` (for branch commits whose `task_id` may be `null`) to check for `pending` post-commit jobs or unreviewed `HEAD` commits.
- If any `pending` job or unreviewed `HEAD` commit exists, launch a fresh reviewer subagent with the `code-review` skill (`review_pack` -> `review_ingest`, passing `job_id` when completing a `pending` job), skipping compiler/clippy/format/AST checks already covered by `verify_run`.
- If open findings remain, resolve them via `review-refine` (`finding_apply` or scoped worktree edits -> `finding_compact` -> `verify_run` -> re-review) or record rebuttals/suppressions and close them (`finding_comment` / `learning_add` + `finding_resolve` with `status: "wont_fix"`) until `open_findings == 0`.
