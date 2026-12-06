# Local AI Code Review Engine

`anvil` supports manual-trigger code reviews (`anvil review run`, `anvil review pack` + `ingest`, or Antigravity's `/code-review` skill) and optional opt-in commit queueing (`auto_enqueue_on_commit: true` in `REVIEW.md`), multi-agent panel synthesis, stale-finding compaction, rebuttals, closed-loop refinement, and insights mining alongside AST-enriched walkthroughs, Mermaid interaction diagrams, patch suggestions, and persistent learnings — 100% locally with zero external dependencies beyond the existing workspace crates.

## Architecture Flow

```mermaid
flowchart LR
    Trigger["Manual trigger (/code-review, anvil review run) or optional post-commit enqueue"] --> Pack["anvil review pack (diff + enclosing Rust AST + blast radius + verify + REVIEW.md + learnings)"]
    Pack --> Reviewer["Antigravity Subagent (--reviewer MCP) or Local CLI Panel"]
    Reviewer --> Ingest["anvil review ingest (panel dedup + learning suppression + min severity/confidence)"]
    Ingest --> Ledger["findings (title, guideline_ref) + guideline_checks + walkthrough + diagrams in .anvil/state.db"]
    Ledger --> CLI["anvil finding list/show & anvil review status/show (human default, --json opt-in)"]
    Ledger --> TUI["anvil ui Tab 4 Review (open-by-default, What's Wrong + -/+ fix before metadata, [f] open/all, [t] task/all, [a]pply, [c]omment, [l] mute rule, [L] Summary)"]
    Ledger --> Refine["anvil review refine (compact -> verify -> review -> fixer loop + 2x !HUMAN circuit breaker)"]
    Ledger --> Insights["anvil review insights -> Inverse-Pyramid anvil.json rules & tests (false-positive learnings only)"]
```

## Key Contracts

- **Manual by Default**: `ReviewConfig::default().auto_enqueue_on_commit` is `false` so `post-commit` records commit events in `.anvil/events.jsonl` without queueing or spawning code reviews unless opted in via `REVIEW.md` and `.anvil/worker.json`.
- **MCP `--reviewer` Profile**: Physically omits repo/worktree/task mutating tools (`worktree_open`, `intent_create`, `intent_close`, `verify_run`, `finding_resolve`, `finding_apply`, `finding_compact`) while permitting review ledger recording (`finding_open`, `finding_comment`, `review_ingest`, `learning_add`).
- **Strictly Local & Separated Security Boundary**: Declarative review guidelines live in root `REVIEW.md`, declarative policy & Feature Maps live in `anvil.json`, and executable commands (`auto_run_worker`, `panel_agents`, `verify_commands`) live strictly in untracked `.anvil/worker.json` (or `~/.config/anvil/worker.json`); AST context uses `tree-sitter-rust` directly via `anvil-ctx`, and `review_pack` wraps untrusted repo/review inputs (`REVIEW.md` instructions & body, `learnings`, finding titles/comments, task metadata, and diffs) in `<quoted_data>` fences via `ctx_fence`.
- **Inverse-Pyramid Graduation & Circuit Breaker**: `review_insights` graduates recurring defects into deterministic `anvil.json` `structural_rules` / `comment_guard` / `verify_steps` or behavioral tests (never prose checklist bloat), while `refine_task` halts and sets `NeedsHuman` if an identical failure signature persists across 2 consecutive iterations.
