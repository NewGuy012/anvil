# Anvil Architecture Overview

`anvil` compiles to a single binary (`./target/release/anvil`) from a 7-crate workspace with zero C Git/YAML dependencies, providing a local CLI, TUI cockpit (`anvil ui`), and stdio `rmcp` server for Google Antigravity.

## Workspace Crate Boundaries

| Crate | Responsibility | Error Strategy |
| --- | --- | --- |
| `anvil-intent` | `.anvil/state.db` (SQLite WAL, schema migrations), `.anvil/events.jsonl` log, Task-Scale Router, TTL claims, handoffs, gated close, `review_jobs`, `finding_comments`, `learnings`, atomic file writes | `thiserror` |
| `anvil-git` | `git` CLI wrapper, shared unified diff & hunk parsing, hunk `blake3` hashing, lease-checked line patching, `.anvil/worktrees/<task_id>` lifecycle (`exec`, `prune`, `audit`), `git-guard` proxy, `hooks` (`review enqueue`) | `thiserror` |
| `anvil-ctx` | Tree-sitter Rust AST symbol map + bounded XML bundle (`ctx_pack`), enclosing AST & blast-radius extraction (`build_review_context`) with extensible `SourceLanguage` boundary, `<quoted_data>` XML escaping (`ctx_fence`) | `thiserror` |
| `anvil-verify` | `HEAD`-stamped + `blake3`-fingerprinted multi-language verification: Rust (`cargo fmt`/`rustfmt`, `cargo check`/`clippy`/`test` + AST anti-tautology test linter), Python (`uv run ruff format`, `ty check`, `ruff check`, `pytest`/`unittest`), and TypeScript (`bun fmt`, `bun check`, `bun lint`, `bun test`) | `thiserror` |
| `anvil-review` | Active CodeRabbit + RoboRev local review engine: declarative `REVIEW.md` guidelines, untracked `worker.json` execution config, `review_pack`, multi-model panel `review_ingest` synthesis, `finding_compact`, `finding_apply`, `review_insights`, `refine_task`, live-verified `task_close`, `pr_bundle`, `doctor`, and `init` | `thiserror` |
| `anvil-mcp` | Official `rmcp` stdio server supporting `--read-only`, `--reviewer` (review ledger writes only), and full read-write modes | `thiserror` -> `ErrorData` |
| `anvil-cli` | Unified `anvil` binary, subcommands (`review`, `finding`, `learning`, etc.), `ratatui` command center (`ui` with Tab 4 diff hunk & patch preview), `statusline` stdin HUD, and `stats` | `anyhow` |

## Local Storage Layout (`.anvil/`)

- `.anvil/state.db` — SQLite (WAL mode) storing `tasks`, `verify_runs`, `findings` (with `line_end`, `category`, `confidence`, `hunk_hash`, `suggested_patch`, `commit_sha`, `review_job_id`), `finding_comments`, `review_jobs` (verdicts, walkthrough layers, Mermaid diagrams), `learnings`, and `counters`.
- `REVIEW.md` (repo root, tracked in Git) — Optional declarative review guidelines and frontmatter settings (`auto_enqueue_on_commit`, `min_severity`, `min_confidence`, `max_diff_bytes`, `default_lenses`, `custom_types`, `ignore_paths`).
- `.anvil/worker.json` (or `~/.config/anvil/worker.json`, untracked) — Optional executable worker config (`auto_run_worker`, `panel_agents`).
- `.anvil/events.jsonl` — Append-only JSONL log written after SQLite transaction commits.
- `.anvil/worktrees/<task_id>/` — Isolated Git worktrees managed by `anvil-git`.
- `.anvil/leases/<task_id>.json` — `owned_paths` glob allowlists written atomically and enforced before/after edits.
- `.anvil/verify/latest.json` & `.anvil/verify/<task_id>.json` — Atomically written `HEAD`-stamped verification reports.
- `.anvil/override_token.json` — Short-lived CSPRNG override token (`0o600` on Unix) for `anvil git-guard`.

## Antigravity Global Permissions Baseline

Add these baseline deny rules in `~/.gemini/antigravity-cli/settings.json` in addition to `anvil git-guard`:

```json
{
  "permissions": {
    "deny": [
      "command(git reset)",
      "command(git stash)",
      "command(git commit --amend)",
      "command(git push --force)"
    ]
  }
}
```
