# Anvil Architecture Overview

`anvil` compiles to a single binary (`./target/release/anvil`) from a 7-crate workspace with zero C Git/YAML dependencies, providing a local CLI, TUI cockpit (`anvil ui`), and stdio `rmcp` server for Google Antigravity.

## Workspace Crate Boundaries

| Crate | Responsibility | Error Strategy |
| --- | --- | --- |
| `anvil-intent` | `.anvil/state.db` (SQLite WAL, schema migrations), `.anvil/events.jsonl` log, Task-Scale Router, TTL claims, handoffs, gated close, atomic file writes | `thiserror` |
| `anvil-git` | `git` CLI wrapper, `.anvil/worktrees/<task_id>` lifecycle (`exec`, `prune`, `audit`), symlink-safe `owned_paths` leases, `git-guard` proxy, non-destructive `hooks` | `thiserror` |
| `anvil-ctx` | Tree-sitter Rust AST symbol map + bounded XML bundle (`ctx_pack`), `<quoted_data>` XML escaping (`ctx_fence`) | `thiserror` |
| `anvil-verify` | `HEAD`-stamped + `blake3`-fingerprinted Cargo check/clippy/test runner, AST anti-tautology test linter | `thiserror` |
| `anvil-review` | SARIF-lite findings ledger, live-verified `task_close`, transcript-free `pr_bundle`, `doctor`, and `init` workspace bootstrap | `thiserror` |
| `anvil-mcp` | Official `rmcp` stdio server physically omitting mutating tools and avoiding disk writes under `--read-only` | `thiserror` -> `ErrorData` |
| `anvil-cli` | Unified `anvil` binary, subcommands, `ratatui` command center (`ui`), `statusline` stdin HUD, and `stats` | `anyhow` |

## Local Storage Layout (`.anvil/`)

- `.anvil/state.db` — SQLite (WAL mode) storing `tasks` (including `revision`, `claimed_by`, `claim_expires_at`, `attention`, `handoff_note`, `closed_sha`, `close_evidence`), `verify_runs`, `findings`, and `counters`.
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
