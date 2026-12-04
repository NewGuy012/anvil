# Anvil Architecture Overview

`anvil` compiles to a single binary (`./target/release/anvil`) from a 7-crate Rust workspace, providing both CLI subcommands and a local stdio Model Context Protocol (`rmcp`) server tailored for Google Antigravity.

## Workspace Crate Boundaries

| Crate | Responsibility | Error Strategy |
| --- | --- | --- |
| `anvil-intent` | `.anvil/state.db` SQLite store, `.anvil/events.jsonl` append-only log, Task-Scale Router (`quick`/`standard`/`arch`), metrics | `thiserror` |
| `anvil-git` | `.anvil/worktrees/<task_id>` lifecycle, `owned_paths` glob leases, `git-guard` destructive command blocker | `thiserror` |
| `anvil-ctx` | Tree-sitter Rust AST symbol map + targeted XML bundle (`ctx_pack`), `<quoted_data>` XML escaping (`ctx_fence`) | `thiserror` |
| `anvil-verify` | `HEAD`-stamped + `blake3`-fingerprinted Cargo check/clippy/test runner, AST anti-tautology test linter | `thiserror` |
| `anvil-review` | SARIF-lite findings ledger, transcript-free `pr_bundle` (`Outcome`/`Verification`/`Risk`), `anvil doctor` | `thiserror` |
| `anvil-mcp` | Official `rmcp` stdio server with physical `--read-only` mutating tool omission | `thiserror` -> `ErrorData` |
| `anvil-cli` | Unified `anvil` binary, subcommands, interactive `ui`/`tui` command center, `statusline` stdin HUD, and `stats` reporter | `anyhow` |

## Local Storage Layout (`.anvil/`)

- `.anvil/state.db` — SQLite (WAL mode) storing `tasks`, `verify_runs`, `findings`, and sequence counters.
- `.anvil/events.jsonl` — Append-only JSONL log of task, verification, and finding events.
- `.anvil/worktrees/<task_id>/` — Isolated Git worktrees managed by `anvil-git`.
- `.anvil/leases/<task_id>.json` — `owned_paths` glob allowlists enforced before and after edits.
- `.anvil/verify/latest.json` & `.anvil/verify/<task_id>.json` — `HEAD`-stamped verification reports.
- `.anvil/override_token.json` — Short-lived human override token for `anvil git-guard`.

## Antigravity Global Permissions Baseline

Add these baseline deny rules in your machine-local `~/.gemini/antigravity-cli/settings.json` to block destructive Git invocations at the Antigravity CLI boundary in addition to `anvil git-guard`:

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
