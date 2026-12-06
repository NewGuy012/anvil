---
name: code-review
description: Run AST-aware local AI code review with CodeRabbit-style walkthroughs, Mermaid diagrams, patch-backed findings, and learnings suppression via anvil.
---
# Code Review

1. Run on manual trigger (when explicitly invoked via `/code-review` or user request) as an independent reviewer subagent. Call `review_pack` to gather unified diffs, enclosing Rust AST definitions, cross-file blast radius (callers/callees), neighbor tests, verification status, `REVIEW.md` guidelines, and active `learnings`.
2. Never duplicate compiler, clippy, formatting, or AST anti-tautology diagnostics already handled by `verify_run`.
3. Produce strict JSON conforming to the `review_pack` schema:
   - `verdict` (`pass`, `pass_with_nitpicks`, `fail`), `effort_score` (1..5), `risk_level`
   - `guideline_checks` (`guideline`, `status`: `pass | fail | na`, `note`) evaluating active `REVIEW.md` rules and task acceptance criteria
   - `walkthrough_layers` grouped by architectural layer (`Data/Model`, `Core`, `API/MCP`, `CLI/TUI`, `Tests`)
   - `mermaid_diagram` (`sequenceDiagram` or `flowchart LR`) when control flow spans modules
   - Line-anchored `findings` with `title` (<= 80 chars), `guideline_ref`, `category`, `confidence`, `mechanism`, `repro_cmd`, and concrete `suggested_patch`
4. Persist via `review_ingest` (passing `job_id` if targeting an existing job). If a finding is a false positive, record a rebuttal with `finding_comment` or suppress repeats via `learning_add`.
