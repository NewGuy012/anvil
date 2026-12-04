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

`anvil` is a single-binary CLI, terminal dashboard, and MCP server (built for Google Antigravity) that keeps AI agents organized, isolated, and verifiable.

<p align="center">
  <img src="docs/assets/anvil-ui.png" alt="anvil ui supervision dashboard" width="840" />
</p>

## What it does

- **Isolates edits:** Runs tasks in separate Git worktrees (`.anvil/worktrees/<task_id>`) with file-path allowlists (`owned_paths`).
- **Blocks Git accidents:** Guards against destructive Git commands (`reset`, `stash`, `clean`, `--amend`, force-push) unless you issue a temporary override token.
- **Verifies real behavior** *(Rust/Cargo)*: Runs `cargo check`, `clippy`, `cargo test`, and AST checks for hollow/fake tests, stamped to `HEAD`.
- **Manages tasks & reviews:** Tracks task handoffs, local code-review findings, learnings, and clean 3-section PR summaries (`Outcome`, `Verification`, `Risk`).
- **Live supervision TUI:** `anvil ui` gives you a 5-tab dashboard to monitor agents, inspect diffs/leases, trigger checks, and approve work.

## Quickstart

```bash
# 1. Install onto PATH
cargo install --path crates/anvil-cli

# 2. Initialize a repository (skips existing files)
cd /path/to/your-repo
anvil init
anvil doctor

# 3. Launch the live supervision dashboard
anvil ui
```

Run `anvil --help` to see all CLI commands (`intent`, `worktree`, `verify`, `review`, `finding`, `learning`, `pr-bundle`, `git-guard`, `hooks`, `ui`).

<details>
<summary>Example CLI task workflow</summary>

```bash
anvil intent create --title "Harden parser" --own "src/**"
anvil worktree open ANV-1 --own "src/**"
anvil worktree exec ANV-1 --audit -- cargo test
anvil verify --task ANV-1
anvil intent close ANV-1 --evidence "tests and clippy clean"
anvil pr-bundle --task ANV-1
```

</details>

## Antigravity MCP & Compatibility

- **MCP modes:** `anvil init` generates [`.agents/mcp_config.json`](.agents/mcp_config.json) with read-write (`anvil`), review-only (`--reviewer`), and strict read-only (`--read-only`) servers. Register `anvil` in your Antigravity MCP settings to attach it across sessions.
- **Non-Rust repos:** Task tracking, worktrees, path leases, `git-guard`, findings, `anvil ui`, and `pr-bundle` work in **any** Git repo. Only `anvil verify` and `anvil ctx pack` are Rust/Cargo-specific (pass `--force` to `anvil intent close`).

## Documentation

- [Supervision & Integration Guide](docs/architecture/antigravity-supervision.md) — Architecture, `anvil ui` controls, and existing-repo setup.
- [Architecture Overview](docs/architecture/overview.md) — Crate layout, `.anvil/` storage, and permissions baseline.

## License

Dual-licensed under [MIT](https://opensource.org/licenses/MIT) or [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0).
