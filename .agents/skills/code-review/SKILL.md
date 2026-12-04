---
name: code-review
description: Run AST-aware local AI code review with CodeRabbit-style walkthroughs, Mermaid diagrams, patch-backed findings, and learnings suppression via anvil.
---
# Code Review

1. Run as an independent reviewer subagent (never self-review by the author agent). Check `review_status` (both with `task_id` and unfiltered when commits may carry `task_id: null`) for any `pending` post-commit `job_id` matching the active `task_id`/`commit_sha`, then call `review_pack` to gather unified diffs, enclosing Rust AST definitions, cross-file blast radius (callers/callees), neighbor tests, verification status, `REVIEW.md` guidelines, and active `learnings`.
2. Never duplicate compiler, clippy, formatting, or AST anti-tautology diagnostics already handled by `verify_run`.
3. Produce strict JSON conforming to the `review_pack` schema:
   - `verdict` (`pass`, `pass_with_nitpicks`, `fail`), `effort_score` (1..5), `risk_level`
   - `walkthrough_layers` grouped by architectural layer (`Data/Model`, `Core`, `API/MCP`, `CLI/TUI`, `Tests`)
   - `mermaid_diagram` (`sequenceDiagram` or `flowchart LR`) when control flow spans modules
   - Line-anchored `findings` with `category`, `confidence`, `mechanism`, `repro_cmd`, and concrete `suggested_patch`
4. Persist via `review_ingest` (passing `job_id` when completing a `pending` post-commit job; `anvil-reviewer` also exposes `review_ingest`, so never use `finding_open` alone to close a commit/job review). If a finding is a false positive, record a rebuttal with `finding_comment` or suppress repeats via `learning_add`.
