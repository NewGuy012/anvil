<div align="center">

<img src="docs/assets/anvil-logo.jpg" alt="anvil logo" width="180" />

# anvil

**Guardrails, isolated workspaces, and a live supervision UI for AI coding agents.**

[![Rust 2024](https://img.shields.io/badge/Rust-2024-E44D26?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![MCP](https://img.shields.io/badge/MCP-rmcp-0EA5E9?style=flat-square)](https://modelcontextprotocol.io/)
[![SQLite WAL](https://img.shields.io/badge/SQLite-WAL%20%2B%20JSONL-003B57?style=flat-square&logo=sqlite&logoColor=white)](https://sqlite.org/)
[![License](https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-64748B?style=flat-square)](#license)

</div>

---

`anvil` is a single-binary CLI, terminal dashboard (`anvil ui`), and local stdio MCP server built for **Google Antigravity**. It acts as a shared control plane in `.anvil/` between you and AI coding agents so agent work stays isolated, safe, and provably verified.

<p align="center">
  <img src="docs/assets/anvil-ui.png" alt="anvil ui supervision dashboard" width="840" />
</p>

## Why `anvil`?

Relying on prompt instructions alone when letting AI agents edit a repository leads to four common failures:

- **Blast-radius creep & collisions:** Agents touch unrelated files or collide with your working tree.
- **Destructive Git accidents:** Commands like `git reset`, `stash`, `clean`, `--amend`, or force-push can wipe out work.
- **Unverified or hollow claims:** Agents report "tests pass" from stale runs or write tautological tests with no real assertions.
- **Noisy supervision:** Tracking handoffs, code-review feedback, and release readiness across long chat transcripts doesn't scale.

`anvil` moves these rules out of prompts and enforces them mechanically in `.anvil/` (SQLite WAL + JSONL + Git worktrees).

## What it does

| Capability | How it helps |
| :--- | :--- |
| **Isolated Worktrees & Path Leases** | Runs each task in `.anvil/worktrees/<task_id>` with `owned_paths` glob allowlists (`.anvil/leases/<task_id>.json`) audited before/after edits and on commit. |
| **Mechanical Git Guardrails** | `anvil git-guard` blocks destructive Git commands (`reset`, `stash`, `clean`, `--amend`, force/delete `push`) unless you mint a short-lived `0600` override token (`anvil git-override` or `o` in `anvil ui`). |
| **`HEAD`-Stamped Verification** *(Rust, Python, TypeScript)* | `anvil verify` auto-detects your stack (or takes `--lang`), auto-formats first (scoped to `owned_paths` when leased), and stamps results to `HEAD` + `blake3` tree digest:<br>• **Rust:** auto-format (`cargo fmt` / `rustfmt`), `cargo check`, `cargo clippy -- -D warnings`, `cargo test`, and AST anti-tautology test lints.<br>• **Python:** auto-format (`uv run ruff format`), typecheck (`uv run ty check`), lint (`uv run ruff check`), and tests (`uv run pytest` / `unittest`).<br>• **TypeScript:** auto-format (`bun fmt --no-script`), typecheck (`bun check --no-script`), lint (`bun lint --no-script --max-warnings=0`), and tests (`bun test`). |
| **Local AI Code Review** | Configured via [`REVIEW.md`](REVIEW.md), `anvil review` queues commit diffs with AST blast-radius context, runs Antigravity subagents (`--reviewer`) or CLI panels (`anvil review run`), deduplicates findings, and tracks patches/rebuttals/learnings. |
| **Live Supervision TUI (`anvil ui`)** | 5-tab cockpit (`Overview`, `Worktrees`, `Verify`, `Findings`, `Summary & PR`) polling `.anvil/` every 2s so you can monitor agents, verify `HEAD`, resolve or patch findings, approve tasks, and build clean `Outcome` / `Verification` / `Risk` PR summaries (`anvil pr-bundle`). |

## Quickstart

1. **Install `anvil` onto `$PATH`:**

   ```bash
   cargo install --path crates/anvil-cli
   ```

2. **Initialize a repository** (non-destructive; skips existing files):

   ```bash
   cd /path/to/your-repo
   anvil init
   ```

   One command scaffolds `AGENTS.md`, `CLAUDE.md`, `.agents/`, updates `.gitignore`, installs `pre-commit` + `post-commit` hooks inside Git repos (pass `--no-hooks` to skip or `--pre-push` to block `git push` until `HEAD` verification is clean), and runs `doctor`. *(Or launch bare `anvil` and press **`I`** in the TUI Overview.)*

3. **Attach `anvil` in Antigravity:**

   `anvil init` scaffolds [`.agents/mcp_config.json`](.agents/mcp_config.json) with read-write (`anvil`), review-ledger-only (`anvil-reviewer` via `--reviewer`), and strict read-only (`anvil-readonly` via `--read-only`) server definitions. Register `anvil` in your Antigravity MCP settings so sessions attach its tools.

4. **Supervise live in `anvil`** (recommended):

   ```bash
   anvil
   ```

   *(Bare `anvil` opens the interactive TUI; `anvil ui` / `anvil tui` remain aliases.)*

   - If a repo isn't initialized yet, press **`I`** on **Overview** to scaffold `.agents/`, `AGENTS.md`, hooks, and run `doctor`.
   - Press **`n`** to create a task with `owned_paths` globs, then **`w`** to open `.anvil/worktrees/<task_id>`.
   - Let your Antigravity agent claim the task and edit inside that worktree.
   - Use Tabs **`1`–`5`**: press **`v`** to run `HEAD` verification, **`a`** / **`x`** / **`W`** / **`l`** on Tab 4 to apply patches, resolve, skip, or suppress false positives, and **`A`** to approve and close once checks pass and open findings hit `0`.

<details>
<summary>Example CLI task workflow</summary>

```bash
anvil intent create --title "Harden parser" --own "src/**"
anvil worktree open ANV-1 --own "src/**"
anvil worktree exec ANV-1 --audit -- cargo test   # or `uv run pytest` / `bun test`
anvil verify --task ANV-1
anvil intent close ANV-1 --evidence "verification clean on HEAD"
anvil pr-bundle --task ANV-1
```

</details>

Run `anvil --help` to see all CLI commands (`mcp`, `intent`, `worktree`, `git-guard`, `git-override`, `ctx`, `verify`, `finding`, `review`, `learning`, `pr-bundle`, `doctor`, `statusline`, `stats`, `ui`, `init`, `hooks`).

## Compatibility

- **Full verification & workflow:** Rust (`cargo`), Python (`uv`, `ruff`, `ty`), and TypeScript (`bun` toolchain). Auto-formatting (`cargo fmt`/`rustfmt`, `uv run ruff format`, `bun fmt`) is automatically scoped to `owned_paths` when an active task lease exists.
- **Any other Git repository:** Task tracking (`intent`), worktree isolation, `owned_paths` leases, `git-guard` / `git-override`, `pre-commit` / `post-commit` hooks, code-review queues & findings, `anvil ui`, `statusline`, `stats`, and `pr-bundle` all work out of the box (skip `--pre-push` and pass `--force` to `anvil intent close`).
- **Currently Rust-only:** `anvil ctx pack` and AST anti-tautology test scanning operate on `*.rs` files via `tree-sitter-rust`.

## Documentation

- [Supervision & Integration Guide](docs/architecture/antigravity-supervision.md) — Architecture, `anvil ui` controls, and existing-repo setup.
- [Architecture Overview](docs/architecture/overview.md) — Crate layout, `.anvil/` storage, and permissions baseline.
- [Local AI Code Review Engine](docs/architecture/review-engine.md) — Review queues, panel synthesis, learnings, and refine loop.

## License

Dual-licensed under [MIT](https://opensource.org/licenses/MIT) or [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0).
