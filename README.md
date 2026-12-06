<div align="center">

<img src="docs/assets/anvil-logo.jpg" alt="anvil logo" width="180" />

# anvil

**Guardrails, isolated workspaces, and a live supervision UI for AI coding agents.**

[![Rust 2024](https://img.shields.io/badge/Rust-2024-E44D26?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![MCP](https://img.shields.io/badge/MCP-JSON--RPC%202.0-0EA5E9?style=flat-square)](https://modelcontextprotocol.io/)
[![SQLite WAL](https://img.shields.io/badge/SQLite-WAL%20%2B%20JSONL-003B57?style=flat-square&logo=sqlite&logoColor=white)](https://sqlite.org/)
[![License](https://img.shields.io/badge/License-BSD--3--Clause-64748B?style=flat-square)](LICENSE)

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

## Features

- **Isolated Worktrees & Path Leases:** Runs each task in its own Git worktree (`.anvil/worktrees/<task_id>`) with `owned_paths` allowlists (`--feature` can derive ownership from `anvil.json`) so agents stay in scope.
- **Declarative Policy & Trust Zones (`anvil.json`):** Enforces import/pattern walls (`structural_rules`), anti-suppression & inline-comment discipline (`comment_guard`), unsolicited Markdown & governance-edit gates (`markdown_guard`), Feature Maps (`features`), and automatic risk elevation (`trust_zones`) without allowing repo-tracked command execution.
- **`HEAD`-Stamped Tiered Verification:** Auto-formats first (scoped to leased paths when active), runs typechecks, lints, tests, and AST anti-tautology checks across **Rust** (`cargo`), **Python** (`uv`, `ruff`, `ty`), and **TypeScript** (`bun`), plus profile-gated (`quick`/`standard`/`release`) custom runtime/property/benchmark/formal steps bound strictly in untracked `.anvil/worker.json`.
- **Local AI Code Review & Circuit Breaker:** Uses [`REVIEW.md`](REVIEW.md) to build AST-aware review packets, ingest multi-model walkthroughs + `statechart_mermaid` diagrams, graduate recurring defects to `anvil.json` checks (`insights`), and halt stuck `refine` loops cleanly (`!HUMAN` circuit breaker).
- **Live Supervision TUI (`anvil`) & Telemetry:** Monitors tasks, Git 30-day revert/48h fix-forward/net-LOC health (`anvil stats`), initializes repos (**`I`**), audits codebases (`anvil doctor --garden`), verifies `HEAD`, applies or resolves findings, and builds clean PR summaries (`anvil pr-bundle`) across 5 tabs.

## Quickstart

1. **Install `anvil` onto `$PATH`** (omit `--no-default-features` for the TUI, or pass it for a slim headless CLI/MCP binary):

   ```bash
   cargo install --path crates/anvil-cli
   ```

2. **Initialize a repository** (non-destructive; skips existing files):

   ```bash
   cd /path/to/your-repo
   anvil init
   ```

   One command scaffolds `AGENTS.md`, `CLAUDE.md`, `.agents/`, updates `.gitignore`, installs `pre-commit` + `post-commit` hooks inside Git repos (pass `--no-hooks` to skip or `--pre-push` to opt into the push gate), and runs `doctor`. *(Or launch bare `anvil` and press **`I`** on the **Tasks** tab.)*

3. **Attach `anvil` in Antigravity:**

   `anvil init` scaffolds [`.agents/mcp_config.json`](.agents/mcp_config.json) with read-write (`anvil`) active plus optional review-ledger-only (`anvil-reviewer` via `--reviewer`) and strict read-only (`anvil-readonly` via `--read-only`) profiles (`"disabled": true` by default). Register `anvil` in your Antigravity MCP settings so sessions attach its tools.

4. **Supervise live in `anvil`** (recommended):

   ```bash
   anvil
   ```

   *(Bare `anvil` opens the interactive TUI; `anvil ui` / `anvil tui` remain aliases.)*

   - If a repo isn't initialized yet, press **`I`** on **Tasks** (`1`) to scaffold `.agents/`, `AGENTS.md`, hooks, and run setup checks.
   - Press **`n`** to create a task with optional allowed file paths, then **`w`** to open an isolated workspace (`.anvil/worktrees/<task_id>`).
   - Let your Antigravity agent claim the task and edit inside that workspace.
   - Use Tabs **`1`–`5`**: press **`v`** on **Checks** (`3`) to run build/lint/test checks, **`a`** / **`x`** / **`W`** / **`l`** on **Review** (`4`) to apply fixes, mark fixed, ignore, or mute similar issues (`f` toggles open vs. history, `L` toggles the review summary), and **`A`** to approve and close once checks pass and open issues hit `0`.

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

## Defaults vs. Opt-In Behaviors

Safe local guardrails work out of the box—nothing calls an external LLM or blocks `git push` until you opt in:

**On by default**
- **Interactive TUI (`anvil`):** Bare `anvil` launches the dashboard (pass any subcommand for CLI mode).
- **Auto-format on verify:** `anvil verify` (and **`v`** in the TUI) formats before running checks, scoped to `owned_paths` when leased.
- **Commit hooks & activity log:** `anvil init` installs `pre-commit` (lease audit) and `post-commit` (records commits in `.anvil/events.jsonl`; commit review queueing is off by default); skip with `--no-hooks`.
- **Headless CLI & MCP:** `anvil` MCP starts enabled in [`.agents/mcp_config.json`](.agents/mcp_config.json) over synchronous stdio JSON-RPC 2.0.

**Opt-in (off by default)**
- **Automatic code review:** Off by default (`auto_enqueue_on_commit: false` and `auto_run_worker: false`); trigger reviews manually via `/code-review`, `anvil review run`, or `anvil review pack` + `ingest`, or opt into commit queueing in [`REVIEW.md`](REVIEW.md) and `.anvil/worker.json`.
- **`pre-push` verification gate:** Pass `anvil init --pre-push` (or `anvil hooks install --pre-push`) to block pushes until `HEAD` is verified clean.
- **Restricted MCP & shell Git guard:** `anvil-reviewer` and `anvil-readonly` start disabled in [`.agents/mcp_config.json`](.agents/mcp_config.json), and `anvil git-guard` only intercepts shells/rules routed through it.

## Compatibility

- **Full verification & workflow:** Rust (`cargo`), Python (`uv`, `ruff`, `ty`), and TypeScript (`bun` toolchain). Auto-formatting (`cargo fmt`/`rustfmt`, `uv run ruff format`, `bun fmt`) is automatically scoped to `owned_paths` when an active task lease exists.
- **Any other Git repository:** Task tracking (`intent`), worktree isolation, `owned_paths` leases, `git-guard` / `git-override`, `pre-commit` / `post-commit` hooks, code-review queues & findings, `anvil ui`, `statusline`, `stats`, and `pr-bundle` all work out of the box (skip `--pre-push` and pass `--force` to `anvil intent close`).
- **Currently Rust-only:** `anvil ctx pack` and AST anti-tautology test scanning operate on `*.rs` files via `tree-sitter-rust`.

## Documentation

- [Supervision & Integration Guide](docs/architecture/antigravity-supervision.md) — Architecture, `anvil ui` controls, and existing-repo setup.
- [Architecture Overview](docs/architecture/overview.md) — Crate layout, `.anvil/` storage, and permissions baseline.
- [Local AI Code Review Engine](docs/architecture/review-engine.md) — Review queues, panel synthesis, learnings, and refine loop.

## License

Licensed under the [BSD-3-Clause License](LICENSE).
