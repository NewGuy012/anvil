<div align="center">

<img src="docs/assets/anvil-logo.jpg" alt="anvil logo" width="220" />

# anvil

**Single-binary Rust CLI & stdio MCP server for deterministic, worktree-isolated agentic engineering in Google Antigravity.**

[![Rust](https://img.shields.io/badge/Rust-2024_Edition-E44D26?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![MCP](https://img.shields.io/badge/MCP-2026--07--28_%2F_rmcp-0EA5E9?style=for-the-badge)](https://modelcontextprotocol.io/)
[![Antigravity](https://img.shields.io/badge/Google-Antigravity_Native-4285F4?style=for-the-badge&logo=google&logoColor=white)](https://antigravity.google/docs)
[![SQLite](https://img.shields.io/badge/SQLite-WAL_%2B_JSONL-003B57?style=for-the-badge&logo=sqlite&logoColor=white)](https://sqlite.org/)
[![Tree-sitter](https://img.shields.io/badge/Tree--sitter-AST_Verified-22C55E?style=for-the-badge)](https://tree-sitter.github.io/)
[![License](https://img.shields.io/badge/License-MIT_%2F_Apache--2.0-64748B?style=for-the-badge)](#license)

</div>

---

`anvil` compiles a 7-crate Rust workspace into a single fast executable (`./target/release/anvil`) that provides local-first task state, isolated Git worktrees with path leases, destructive-Git guards, Tree-sitter AST context packing, `HEAD`-stamped verification with anti-tautology test linting, SARIF-lite adversarial review findings, and transcript-free PR distillation over both CLI and stdio MCP.

## Quickstart

```bash
git clone https://github.com/NewGuy012/anvil.git && cd anvil

# Build the unified release binary referenced by .agents/mcp_config.json
cargo build --release -p anvil-cli

# Launch the interactive central human supervision command center (TUI)
./target/release/anvil ui

# Audit Antigravity rules, skills, symlinks, and repo hygiene
./target/release/anvil doctor

# Run HEAD-stamped cargo check + clippy + behavioral tests + AST anti-tautology lints
./target/release/anvil verify --scan-all-tests

# Start the stdio MCP server (or pass --read-only to omit mutating tools)
./target/release/anvil mcp --workspace .
```

## Workspace Crates

| Crate | Purpose |
| --- | --- |
| `anvil-intent` | Local `.anvil/state.db` (SQLite WAL) + `.anvil/events.jsonl` log, Task-Scale Router (`quick`, `standard`, `arch`), YAML task cards, and `stats` metrics |
| `anvil-git` | Isolated `.anvil/worktrees/<task_id>` lifecycle, `owned_paths` glob leases, and `git-guard` proxy blocking destructive Git operations |
| `anvil-ctx` | Tree-sitter Rust symbol map + targeted source XML bundle (`ctx_pack`) and XML-escaped `<quoted_data>` fencer (`ctx_fence`) |
| `anvil-verify` | `HEAD`-stamped & `blake3`-fingerprinted Cargo check/clippy/test runner, AST anti-tautology test linter, and epistemic reporting |
| `anvil-review` | SARIF-lite findings ledger (`finding_*`), transcript-free 3-section `pr_bundle` (`Outcome`, `Verification`, `Risk`), and `doctor` |
| `anvil-mcp` | Official `rmcp` stdio MCP server physically omitting mutating tools under `--read-only` |
| `anvil-cli` | Unified `anvil` binary, `ui`/`tui` central human command center (`ratatui`), `statusline` stdin HUD, and quality `stats` |

## Command Center TUI (`anvil ui` / `anvil tui`)

Run `./target/release/anvil ui` for an interactive 5-tab supervision terminal:

- **`1 Overview`**: Tasks, Task-Scale Router policy, worktree/lease inspector, and live `.anvil/events.jsonl` stream (`n` create task, `s` cycle status, `m` toggle `read_only`/`implement`).
- **`2 Worktrees & Git`**: Active `.anvil/worktrees/*`, `owned_paths` violation alerts, repository `git status`, and short-lived override token issuance (`w` open, `X` close, `o` issue 120s override).
- **`3 Verify & Lint`**: Async `HEAD`-stamped verification runner (`v`) with animated spinner, epistemic breakdown, AST anti-tautology findings, and blocker panel.
- **`4 Findings`**: Adversarial SARIF-lite review ledger (`f` open-only filter, `x` resolve with `HEAD` SHA, `W` mark `wont_fix`).
- **`5 Doctor & PR`**: Live `anvil doctor` hygiene audit alongside the transcript-free 3-section `pr_bundle` preview.

## Antigravity Integration Surface

| Primitive | Path | Role |
| --- | --- | --- |
| Constitution | [`AGENTS.md`](AGENTS.md) & [`CLAUDE.md`](CLAUDE.md) | Concise Clanker Constitution + Rust invariants (`CLAUDE.md -> AGENTS.md`) |
| Scoped Rules | [`.agents/rules/`](.agents/rules/) | Flat `glob` and `model_decision` rules with snake_case `trigger` frontmatter |
| Skills | [`.agents/skills/`](.agents/skills/) | `/worktree-start`, `/spec-converge`, `/verify-branch`, `/pr-distill` |
| Stdio MCP | [`.agents/mcp_config.json`](.agents/mcp_config.json) | Registers `anvil` and `anvil-readonly` without `${VAR}` placeholders |
| Architecture | [`docs/architecture/overview.md`](docs/architecture/overview.md) | Living crate boundaries, `.anvil/` storage layout, and permission baseline |

## License

Dual-licensed under [MIT](https://opensource.org/licenses/MIT) or [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0).
