# Anvil Architecture Overview

`anvil` compiles to a single binary (`./target/release/anvil`) from a 7-crate workspace with zero C Git/YAML, async runtime, or external time/glob dependencies, providing a local CLI, optional TUI cockpit (`tui` feature, on by default), and synchronous stdio JSON-RPC 2.0 MCP server for Google Antigravity.

## Workspace Crate Boundaries

| Crate | Responsibility | Error Strategy |
| --- | --- | --- |
| `anvil-intent` | `.anvil/state.db` (SQLite WAL, `PRAGMA user_version = 3`), `.anvil/events.jsonl` log, `Timestamp` (UTC RFC3339) and `GlobMatcher`, `safe_rel_path`, declarative `RepoPolicy` (`anvil.json`) + `WorkerConfig` (`worker.json`), Trust Zone Scale Router (`route_task_with_policy`), Feature Map resolution, TTL claims, handoffs, gated close, `findings` (incl. `title`, `guideline_ref`), `review_jobs` (incl. `guideline_checks`, `statechart_mermaid`), `finding_comments`, `learnings`, atomic file writes | `thiserror` |
| `anvil-git` | `git` CLI wrapper, shared unified diff & hunk parsing, hunk `blake3` hashing, lease-checked line patching, `git_health_metrics` (revert rate, 48h fix-forward, net LOC), `.anvil/worktrees/<task_id>` lifecycle (`exec`, `prune`, `audit` incl. `markdown_guard`), `git-guard` proxy, `hooks` | `thiserror` |
| `anvil-ctx` | Tree-sitter Rust AST symbol map + bounded XML bundle (`ctx_pack` with `--feature` Feature Map context), enclosing AST & blast-radius extraction (`build_review_context`), shared parser/walker helpers (`new_rust_parser`, `visit_ast`), `<quoted_data>` XML escaping (`ctx_fence`) | `thiserror` |
| `anvil-verify` | `HEAD`-stamped + `blake3`-fingerprinted verification: Rust (`cargo fmt`/`rustfmt`, `cargo check`/`clippy`/`test` + AST anti-tautology), Python (`uv`, `ruff`, `ty`, `pytest`), TypeScript (`bun`), declarative `anvil.json` policy linter, and `VerifyProfile` (`quick`/`standard`/`release`) custom runtime/benchmark/artifact/formal step orchestration | `thiserror` |
| `anvil-review` | Local AI review engine: declarative `REVIEW.md` + untracked `worker.json`, `review_pack`, multi-model panel `review_ingest` (with `guideline_checks`, `statechart_mermaid`), shared human/Markdown formatters (`format.rs`), `finding_compact`, `finding_apply`, Inverse-Pyramid `review_insights`, `refine_task` (with 2x repeat-failure circuit breaker), `Arch`-enforced `task_close`, `pr_bundle`, `doctor` (with `--garden`), and `init` | `thiserror` |
| `anvil-mcp` | Synchronous stdio JSON-RPC 2.0 MCP server supporting `--read-only` (13 tools), `--reviewer` (17 tools), and full read-write (29 tools) modes | `thiserror` -> JSON-RPC `-32602`/`-32603` |
| `anvil-cli` | Unified `anvil` binary, human-first subcommands (`finding list/show`, `review status/show` with `--json` opt-in), optional `ratatui` command center (default `tui` feature; `--no-default-features` builds headless CLI + MCP), `statusline` stdin HUD, and `stats` (with Git health telemetry) | `anyhow` |

## Local Storage Layout (`.anvil/`)

- `.anvil/state.db` — SQLite (WAL mode, schema v3) storing `tasks`, `verify_runs`, `findings` (with `title`, `guideline_ref`), `finding_comments`, `review_jobs` (verdicts, `guideline_checks`, walkthrough layers, Mermaid & `statechart_mermaid` diagrams), `learnings`, and `counters`.
- `anvil.json` (repo root, tracked in Git) — Strict **declarative** policy (executable keys forbidden): `markdown_guard`, `comment_guard`, `structural_rules`, declarative `verify_steps` + benchmark bounds, `features` (Feature Map), and `trust_zones`.
- `REVIEW.md` (repo root, tracked in Git) — Optional declarative review guidelines and frontmatter settings (`auto_enqueue_on_commit`, `min_severity`, `min_confidence`, `max_diff_bytes`, `default_lenses`, `custom_types`, `ignore_paths`).
- `.anvil/worker.json` (or `~/.config/anvil/worker.json`, untracked) — Optional executable local config (`auto_run_worker`, `panel_agents`, `verify_commands`).
- `.anvil/events.jsonl` — Append-only JSONL log written after SQLite transaction commits.
- `.anvil/worktrees/<task_id>/` — Isolated Git worktrees managed by `anvil-git`.
- `.anvil/leases/<task_id>.json` — `owned_paths` glob allowlists written atomically and enforced before/after edits.
- `.anvil/verify/latest.json`, `.anvil/verify/<task_id>.json`, `.anvil/verify/benchmarks.json`, `.anvil/verify/artifacts/` — `HEAD`-stamped verification reports, benchmark baselines, and blake3-stamped runtime proof artifacts.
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
