<div align="center">

<img src="docs/assets/anvil-logo.jpg" alt="anvil logo" width="180" />

# anvil

**Zero-ceremony Antigravity plugin for Git safety, repo guardrails, and verified AI coding.**

[![Rust 2024](https://img.shields.io/badge/Rust-2024-E44D26?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Antigravity Plugin](https://img.shields.io/badge/Antigravity-Plugin%20%2B%20Hooks-0EA5E9?style=flat-square)](docs/architecture/antigravity-supervision.md)
[![SQLite WAL](https://img.shields.io/badge/SQLite-WAL%20%2B%20JSONL-003B57?style=flat-square&logo=sqlite&logoColor=white)](https://sqlite.org/)
[![License](https://img.shields.io/badge/License-BSD--3--Clause-64748B?style=flat-square)](LICENSE)

</div>

---

`anvil` is a single-binary guardrail and workflow toolkit for **Google Antigravity**. Install it once globally and keep prompting as usual—`anvil` stays out of the way on normal work and steps in only when a guardrail trips.

<p align="center">
  <img src="docs/assets/anvil-ui.png" alt="anvil ui supervision dashboard" width="840" />
</p>

## Why `anvil`?

Rules written in chat or `AGENTS.md` are only suggestions—models forget them as sessions grow. `anvil` enforces key safety and quality checks deterministically at tool and turn boundaries, with near-zero latency.

| | Prompting Alone | Antigravity + `anvil` |
| --- | --- | --- |
| **Git safety** | Relies on the agent remembering not to `reset`, `amend`, or force-push | Pauses destructive Git commands for one-click approval in every repo |
| **Code & file hygiene** | Agents can drop stray `.md` notes, silence warnings (`#[allow(...)]`), or skip tests | Blocks stray `.md` files and catches lint shortcuts or skipped tests before a turn finishes |
| **Verified results** | "Tests pass" claims go stale as soon as another file changes | Stamps build, lint, and test results to your exact `HEAD` commit (`/verify`) |
| **Reviews & parallel work** | Long chats lose context; multiple agents collide in one checkout | Runs local AST-aware reviews (`/code-review`), writes clean PR summaries (`/pr-bundle`), and isolates parallel tasks in worktrees |

- **No slowdown:** Read and search tools never invoke `anvil`, safe commands spawn zero extra processes, and unchanged Q&A turns skip checks automatically.

## Quickstart

### 1. Install globally (works in every Git repo)

```bash
cargo install --path crates/anvil-cli
anvil plugin install
```

This installs the Antigravity plugin under `~/.gemini/config/plugins/anvil/` with zero per-repo files or `.anvil/` setup:

- **Destructive Git protection everywhere:** Commands like `git reset`, `clean`, `stash`, `--amend`, or force/delete `push` pause for one-click approval. Safe commands (`status`, `diff`, `log`, `add`, `commit`) pass right through.
- **3 on-demand slash commands:** Run `/verify`, `/code-review`, and `/pr-bundle` whenever you want them, with zero MCP context overhead.
- **Manage anytime:** Check plugin/hook binary health or remove the plugin with `anvil plugin status` or `anvil plugin uninstall`, or toggle it in Antigravity Customizations. *(Upgrading from an older per-repo setup? `anvil doctor` flags any legacy `.agents/hooks.json` so hooks don't fire twice.)*

### 2. Optional: Add project rules to a repo

```bash
cd /path/to/your-repo
anvil init
```

Creates a minimal `anvil.json`, adds `.anvil/` to `.gitignore`, and installs safe `pre-commit`/`post-commit` Git hooks (pass `--no-hooks` to skip). Once a repo has `anvil.json`:

- **Edit guardrails:** Asks before editing protected governance files (`governance_paths` in `anvil.json`), blocks unsolicited `.md` scratchpads, and enforces active worktree file leases.
- **Fast turn-end check (`<200ms`):** Catches rule violations, lint suppressions, and skipped tests before the agent stops (with automatic retry caps so loops never get stuck).
- **Optional build/test gating:** Add `"stop_hook": { "mode": "verify", "profile": "quick" }` to `anvil.json` to run tests automatically before a turn finishes.

## Optional: Supervision Mode (TUI, Worktrees & MCP)

For long autonomous runs or parallel agents, `anvil` includes an opt-in local control plane (`.anvil/`):

- **Terminal dashboard (`anvil` or `anvil ui`):** Track and trigger all manual workflows (task edit/claim/AST `ctx pack`, worktree prune/Git hooks, verify profiles/options, code review run/pack/refine, insights & learnings, `doctor --garden`, and PR walkthrough/export) across 5 tabs, plus press **`T`** anywhere to toggle opt-in/inactive rules, hooks, workers, and MCP servers.
- **Opt-in MCP server (`anvil plugin install --with-mcp`):** Exposes `anvil` tools over stdio JSON-RPC (`anvil mcp`, plus `--read-only` and `--reviewer` modes).

<details>
<summary>Example Supervision CLI workflow</summary>

```bash
anvil intent create --title "Harden parser" --own "src/**"
anvil worktree open ANV-1 --own "src/**"
anvil worktree exec ANV-1 --audit -- cargo test   # or `uv run pytest` / `bun test`
anvil verify --task ANV-1
anvil intent close ANV-1 --evidence "verification clean on HEAD"
anvil pr-bundle --task ANV-1
```

</details>

Run `anvil --help` to explore all subcommands.

## Defaults vs. Opt-In

| Setup | What's Active |
| --- | --- |
| **Global plugin** (`anvil plugin install`) | Inline destructive-Git confirmation in every repo + `/verify`, `/code-review`, and `/pr-bundle` skills (no MCP tools loaded). |
| **Repo config** (`anvil init`) | Adds `anvil.json` rules, unsolicited `.md` & lease blocking, `<200ms` turn-end policy lint, and safe `pre-commit`/`post-commit` hooks. |
| **Opt-in extras** | Full build/test turn-end gating (`stop_hook.mode: "verify"`), global MCP (`--with-mcp`), `pre-push` gate (`--pre-push`), legacy `.agents/` scaffolding (`--scaffold-agents`), and auto-queued commit reviews (`auto_enqueue_on_commit: true` in [`REVIEW.md`](REVIEW.md)) — all toggleable live from `anvil ui` (`[T]`). |

## Compatibility

- **Full verification & workflows:** Rust (`cargo`), Python (`uv`, `ruff`, `ty`), and TypeScript (`bun`), plus profile-gated custom steps in `anvil.json` / `.anvil/worker.json`.
- **Any other Git repo:** Safety guards, `anvil init`, reviews, PR summaries, worktrees, and `anvil ui` all work out of the box.
- **Rust-only today:** AST symbol packing (`anvil ctx pack`) and AST anti-tautology checks target `*.rs`.

## Documentation

- [Onboarding & High-Level Architecture](docs/architecture/onboarding.md) — Mental model, 7-crate dependency DAG, runtime flows, and contributor cheat sheet.
- [Antigravity Plugin & Supervision Guide](docs/architecture/antigravity-supervision.md) — Hook lifecycle, global plugin setup, and `anvil ui` controls.
- [Architecture Overview](docs/architecture/overview.md) — Crate layout, `.anvil/` storage, and plugin layout.
- [Local AI Code Review Engine](docs/architecture/review-engine.md) — Review queues, panel synthesis, learnings, and refine loop.

## License

Licensed under the [BSD-3-Clause License](LICENSE).
