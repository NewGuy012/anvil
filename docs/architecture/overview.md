# Anvil Architecture Overview

> **New to the repo?** Start with the [Onboarding & High-Level Architecture](onboarding.md) guide for the mental model, crate dependency DAG, and runtime flow diagrams.

`anvil` compiles to a single binary (`./target/release/anvil`) from a 7-crate workspace with zero C Git/YAML, async runtime, or external time/glob dependencies, providing a local CLI, optional TUI cockpit (`tui` feature, on by default), and synchronous stdio JSON-RPC 2.0 MCP server for Google Antigravity.

## Workspace Crate Boundaries

| Crate | Responsibility | Error Strategy |
| --- | --- | --- |
| `anvil-intent` | `.anvil/state.db` (SQLite WAL, `PRAGMA user_version = 3`), `.anvil/events.jsonl` log, `Timestamp` (UTC RFC3339) and bounded `GlobMatcher`, `safe_rel_path`, `reject_if_symlink` + `(dev, ino)`-checked `read_bounded_bytes`/`read_bounded_file`, shared `write_safe_under_root` / `ensure_dir_no_symlink` / `shell_quote_posix` / `validate_safe_token`, bounded `run_command_bounded` subprocess runner, declarative `RepoPolicy` (`anvil.json`, incl. `stop_hook` & validated `update_repo_policy`) + validated `WorkerConfig` (`worker.json`, `save_worker_config`, `builtin_agent_preset`), `CompiledMarkdownGuard`, `merge_feature_paths`, Trust Zone Scale Router (`route_task_with_policy`), TTL claims, handoffs, gated close, `findings`, `review_jobs`, `finding_comments`, `learnings`, atomic file writes | `thiserror` |
| `anvil-git` | `git` CLI wrapper (`run_git_raw`, `validate_git_ref`), zero-subprocess `find_git_root_fast` / `main_workspace_for_git_root`, bounded unified diff & hunk parsing, hunk `blake3` hashing, lease-checked line patching, `git_health_metrics` (revert rate, 48h fix-forward, net LOC), `.anvil/worktrees/<task_id>` lifecycle (`exec`, `prune`, `audit` incl. `markdown_guard`, fast `find_lease_for_path`), hardened `git-guard` + zero-subprocess shell-command inspector (`check_shell_command_for_git`), bounded `hooks` (`hooks_status`, `hooks_configure`) | `thiserror` |
| `anvil-ctx` | Tree-sitter Rust AST symbol map + bounded XML bundle (`ctx_pack` with `--feature` Feature Map context and 4 MiB source caps), enclosing AST & blast-radius extraction (`build_review_context`), shared parser/walker helpers (`new_rust_parser`, `visit_ast`), `<quoted_data>` XML escaping (`ctx_fence`) | `thiserror` |
| `anvil-verify` | `HEAD`-stamped + streaming `blake3`-fingerprinted verification: single-pass `DiffScope` + `<200ms` zero-write `lint_diff_fast`, Rust (`cargo fmt`/`rustfmt`, `cargo check`/`clippy`/`test` + AST anti-tautology), Python (`uv`, `ruff`, `ty`, `pytest`), TypeScript (`bun`), declarative `anvil.json` policy linter (incl. multi-module Python imports & quote-aware TS comment stripping), and `VerifyProfile` (`quick`/`standard`/`release`) custom runtime/benchmark/artifact/formal step orchestration via `run_command_bounded` | `thiserror` |
| `anvil-review` | Local AI review engine: declarative `REVIEW.md` (`set_review_auto_enqueue`) + untracked `worker.json`, `review_pack` (`ctx_fence` over `REVIEW.md`, learnings, findings, and comments; `enqueue_and_pack_review`), multi-model panel `review_ingest` (with `guideline_checks`, `statechart_mermaid`), shared human/Markdown formatters (`format.rs`), `finding_compact`, `finding_apply`, Inverse-Pyramid `review_insights`, `refine_task` (with 2x repeat-failure circuit breaker), `Arch`-enforced `task_close`, `pr_bundle`, plugin-aware `doctor` (with `--garden`), lean `anvil.json`-first `init`, and shared 3-skill `CORE_SKILLS` templates | `thiserror` |
| `anvil-mcp` | Synchronous stdio JSON-RPC 2.0 MCP server (8 MiB frame cap -> `-32700`, validated per-call `workspace` override) supporting `--read-only` (13 tools), `--reviewer` (17 tools), and full read-write (29 tools) modes | `thiserror` -> JSON-RPC `-32602`/`-32603` |
| `anvil-cli` | Unified `anvil` binary with zero-lag Antigravity lifecycle hooks (`anvil hook pre-tool-use\|stop\|explain`), fast diff lint (`anvil verify --fast`), global plugin installer (`anvil plugin install\|status\|uninstall` incl. hook binary health checks), shared session workspace resolution, bounded `stdin` reads, human-first subcommands (`finding list/show`, `review status/show` with `--json` opt-in), full-parity `ratatui` supervision cockpit (`tui` feature on by default: all 5 tabs, async verify/review/refine/garden workers, and `[T]` feature toggles; `--no-default-features` builds headless CLI + MCP), `statusline` stdin HUD, and `stats` | `anyhow` |

## Local Storage Layout (`.anvil/`)

- `.anvil/state.db` — SQLite (WAL mode, schema v3) storing `tasks`, `verify_runs`, `findings` (with `title`, `guideline_ref`), `finding_comments`, `review_jobs` (verdicts, `guideline_checks`, walkthrough layers, Mermaid & `statechart_mermaid` diagrams), `learnings`, and `counters`.
- `anvil.json` (repo root, tracked in Git) — Strict **declarative** policy (executable keys forbidden): `markdown_guard`, `comment_guard`, `structural_rules`, declarative `verify_steps` + benchmark bounds, `features` (Feature Map), `trust_zones`, and `stop_hook`.
- `REVIEW.md` (repo root, tracked in Git) — Optional declarative review guidelines and frontmatter settings (`auto_enqueue_on_commit`, `min_severity`, `min_confidence`, `max_diff_bytes`, `default_lenses`, `custom_types`, `ignore_paths`).
- `.anvil/worker.json` (or `~/.config/anvil/worker.json`, untracked) — Optional executable local config (`auto_run_worker`, `panel_agents`, `verify_commands`).
- `.anvil/events.jsonl` — Append-only JSONL log written after SQLite transaction commits.
- `.anvil/worktrees/<task_id>/` — Isolated Git worktrees managed by `anvil-git`.
- `.anvil/leases/<task_id>.json` — `owned_paths` glob allowlists written atomically and enforced before/after edits.
- `.anvil/verify/latest.json`, `.anvil/verify/<task_id>.json`, `.anvil/verify/benchmarks.json`, `.anvil/verify/artifacts/` — `HEAD`-stamped verification reports, benchmark baselines, and blake3-stamped runtime proof artifacts.
- `.anvil/override_token.json` — Short-lived CSPRNG override token (`0o600` on Unix) for `anvil git-guard`.

## Global Antigravity Plugin Layout (`~/.gemini/config/plugins/anvil/`)

Installed and refreshed via `anvil plugin install`:

- `plugin.json` + `assets/anvil-logo.jpg` — Plugin manifest (`Anvil`) for Antigravity Customizations (`customization://anvil`).
- `hooks.json` — Registers `anvil-guard` `PreToolUse` (`run_command` and file edit/write tools → `anvil hook pre-tool-use`) and `Stop` (`anvil hook stop`) pointing to the POSIX-quoted `anvil` binary.
- `skills/{verify,code-review,pr-bundle}/SKILL.md` — On-demand `/verify`, `/code-review`, and `/pr-bundle` CLI-backed skills (zero MCP context overhead).
- `mcp_config.json` — Written only when `anvil plugin install --with-mcp` is passed (attaches the stdio `anvil` MCP server globally).
