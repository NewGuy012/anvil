# Local AI Code Review Engine

`anvil` supports manual-trigger code reviews (`anvil review run`, `anvil review pack` + `ingest`, or Antigravity's `/code-review` skill) and optional opt-in commit queueing (`auto_enqueue_on_commit: true` in `REVIEW.md`), multi-agent panel synthesis, stale-finding compaction, rebuttals, closed-loop refinement, and insights mining alongside AST-enriched walkthroughs, Mermaid interaction diagrams, patch suggestions, and persistent learnings — 100% locally with zero external dependencies beyond the existing workspace crates.

## Architecture Flow

```mermaid
flowchart LR
    Trigger["Manual trigger (/code-review, anvil review run) or optional post-commit enqueue"] --> Pack["anvil review pack (diff + enclosing Rust AST + blast radius + verify + REVIEW.md + learnings)"]
    Pack --> Reviewer["Antigravity Subagent (--reviewer MCP) or Local CLI Panel"]
    Reviewer --> Ingest["anvil review ingest (panel dedup + learning suppression + min severity/confidence)"]
    Ingest --> Ledger["findings + walkthrough + Mermaid stored in .anvil/state.db"]
    Ledger --> TUI["anvil ui Tab 4 (Hunk + Patch Preview, [a]pply, [c]omment, [l]earn, [C]ompact, [L] Walkthrough)"]
    Ledger --> Refine["anvil review refine (compact -> verify -> review -> fixer loop in worktree)"]
    Ledger --> Insights["anvil review insights -> candidate learnings & REVIEW.md rules"]
```

## Key Contracts

- **Manual by Default**: `ReviewConfig::default().auto_enqueue_on_commit` is `false` so `post-commit` records commit events in `.anvil/events.jsonl` without queueing or spawning code reviews unless opted in via `REVIEW.md` and `.anvil/worker.json`.
- **MCP `--reviewer` Profile**: Physically omits repo/worktree/task mutating tools (`worktree_open`, `intent_create`, `intent_close`, `verify_run`, `finding_resolve`, `finding_apply`, `finding_compact`) while permitting review ledger recording (`finding_open`, `finding_comment`, `review_ingest`, `learning_add`).
- **Strictly Local & Minimal Dependencies**: Declarative review guidelines and filters live in root `REVIEW.md` (with optional YAML/JSON frontmatter), while executable worker commands (`auto_run_worker`, `panel_agents`) live strictly in untracked `.anvil/worker.json` (or `~/.config/anvil/worker.json`); AST context uses `tree-sitter-rust` directly via `anvil-ctx`.
- **Anti-Noise Guardrails**: Findings below `min_severity`/`min_confidence` or matching active `learnings` rules are routed to non-blocking `nitpicks`; `review_pack` explicitly informs reviewers when `anvil verify` is already clean on `HEAD` to avoid compiler/clippy duplicates.
