<div align="center">

<img src="docs/assets/anvil-logo.jpg" alt="anvil logo" width="200" />

# anvil

**Local-first CLI, TUI cockpit, and stdio MCP server for safe, verifiable agentic coding in Google Antigravity.**

[![Rust 2024](https://img.shields.io/badge/Rust-2024-E44D26?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![MCP](https://img.shields.io/badge/MCP-rmcp-0EA5E9?style=flat-square)](https://modelcontextprotocol.io/)
[![SQLite WAL](https://img.shields.io/badge/SQLite-WAL%20%2B%20JSONL-003B57?style=flat-square&logo=sqlite&logoColor=white)](https://sqlite.org/)
[![License](https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-64748B?style=flat-square)](#license)

</div>

---

## Why anvil?

- **Isolated worktrees & path leases:** Confine edits to `.anvil/worktrees/<task_id>` with glob `owned_paths` allowlists and symlink-safe checks.
- **Destructive-Git guard:** `anvil git-guard` blocks `reset`, `stash`, `clean`, `commit --amend`, `-c` alias overrides, and force/delete pushes unless an operator issues a short-lived `0600` override token.
- **Deterministic HEAD verification:** `anvil verify` stamps `cargo check`, `clippy`, `test`, and Tree-sitter AST anti-tautology lints with the current `HEAD` SHA and workspace `blake3` digest.
- **Multi-agent task discipline:** Local SQLite + JSONL ledger with timed claims, revision checks, attention flags (`needs_human`/`needs_agent`), structured handoffs, evidence-gated closing, and transcript-free PR summaries.

## Quickstart

```bash
# 1. Build the single release binary
cargo build --release -p anvil-cli

# 2. Bootstrap a repository (AGENTS.md, CLAUDE.md symlink, rules, skills, mcp_config.json)
./target/release/anvil init
./target/release/anvil doctor

# 3. Typical task loop
./target/release/anvil intent create --title "Harden parser" --own "src/**"
./target/release/anvil worktree open ANV-1 --own "src/**"
./target/release/anvil worktree exec ANV-1 --audit -- cargo test
./target/release/anvil verify --task ANV-1 --scan-all-tests
./target/release/anvil intent close ANV-1 --evidence "cargo test + clippy clean"
./target/release/anvil pr-bundle --task ANV-1

# 4. Launch the interactive 5-tab supervision TUI
./target/release/anvil ui
```

## CLI Commands

| Group | Commands | Purpose |
| --- | --- | --- |
| **Tasks & Handoff** | `intent create`, `list`, `card`, `update`, `claim`, `handoff`, `close`, `sweep-claims` | Task ledger, scale routing (`quick`/`standard`/`arch`), TTL claims, attention flags, and gated close |
| **Worktrees & Hooks** | `worktree open`, `list`, `exec`, `audit`, `check-lease`, `prune`, `close` · `hooks install`, `uninstall` | Isolated checkouts, `owned_paths` enforcement, merged cleanup, and non-destructive Git hooks |
| **Git Safety** | `git-guard <args...>` · `git-override [--ttl-secs 120]` | Blocks destructive Git commands unless overridden by an operator token |
| **Verify & Context** | `verify [--status-only] [--scan-all-tests]` · `ctx pack` · `ctx fence` | `HEAD` + `blake3` Cargo verification, AST anti-tautology lints, Tree-sitter symbol packing, XML fencing |
| **Review & Cockpit** | `finding open`, `list`, `resolve` · `pr-bundle` · `doctor` · `init` · `ui` · `statusline` · `stats` | SARIF-lite findings ledger, 3-section PR summary, repo hygiene check, and supervision TUI |

## Antigravity MCP Server

[`.agents/mcp_config.json`](.agents/mcp_config.json) registers both read-write (`anvil`) and read-only (`anvil-readonly`) stdio servers:

```bash
./target/release/anvil mcp --workspace .              # Full toolset
./target/release/anvil mcp --workspace . --read-only  # Omits mutating tools & never writes .anvil/
```

## Documentation

- [`docs/architecture/antigravity-supervision.md`](docs/architecture/antigravity-supervision.md) — High-level diagrams, Antigravity integration channels, `anvil ui` human supervision workflow, and adopting `anvil` in existing repositories.
- [`docs/architecture/overview.md`](docs/architecture/overview.md) — Crate boundaries, `.anvil/` storage layout, and Antigravity global permissions baseline.

## License

Dual-licensed under [MIT](https://opensource.org/licenses/MIT) or [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0).
