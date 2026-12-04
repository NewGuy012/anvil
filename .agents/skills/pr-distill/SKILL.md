---
name: pr-distill
description: Audit repo hygiene with anvil doctor, ensure zero open findings, and build a transcript-free Outcome/Verification/Risk PR summary via pr_bundle.
---
# PR Distill

1. Run `doctor_check` and confirm `ok: true` with zero errors and zero warnings.
2. Call `verify_status` to confirm the `HEAD` stamp is `clean` with no unverified post-verification edits.
3. Call `review_status` (with `task_id` and without `task_id` for commits that may carry `task_id: null`) and confirm no `pending` post-commit jobs or unreviewed `HEAD` commits remain (if any exist, run an independent `code-review` subagent pass first).
4. Call `finding_list` (`open_only: true`) and confirm zero open adversarial findings.
5. Call `pr_bundle` to generate the transcript-free summary strictly from the Intent card, `git diff <base>...HEAD`, and latest verification report, emitting `Outcome`, `Verification`, and `Risk`.
