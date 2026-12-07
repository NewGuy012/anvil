<div align="center">

<img src="docs/assets/anvil-logo.jpg" alt="anvil logo" width="180" />

# anvil

**Zero-ceremony Antigravity plugin for Git safety, declarative policy guardrails, and verified AI coding.**

[![Rust 2024](https://img.shields.io/badge/Rust-2024-E44D26?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Antigravity Plugin](https://img.shields.io/badge/Antigravity-Plugin%20%2B%20Hooks-0EA5E9?style=flat-square)](docs/architecture/antigravity-supervision.md)
[![SQLite WAL](https://img.shields.io/badge/SQLite-WAL%20%2B%20JSONL-003B57?style=flat-square&logo=sqlite&logoColor=white)](https://sqlite.org/)
[![License](https://img.shields.io/badge/License-BSD--3--Clause-64748B?style=flat-square)](LICENSE)

</div>

---

`anvil` is a single-binary Rust CLI, native **Google Antigravity plugin** (`hooks.json` + 3 on-demand skills), and opt-in supervision cockpit (`anvil ui` / `anvil mcp`). Install it **once** globally and keep prompting Antigravity directly—`anvil` stays silent on normal work and steps in only when a real guardrail trips.

## Quickstart (2 Commands, Zero Repo Boilerplate)

1. **Install `anvil`:**

   ```bash
   cargo install --path crates/anvil-cli
   ```

2. **Install the global Antigravity plugin (`~/.gemini/config/plugins/anvil/`):**

   ```bash
   anvil plugin install
   ```

   That's it. Toggle it anytime in Antigravity Customizations (`anvil plugin status` / `anvil plugin uninstall`). You do **not** need to run `anvil init` or commit `.agents/` files into every repository:

   - **Every Git repository (zero config, zero `.anvil/` pollution):** Destructive Git commands (`reset`, `clean`, `stash`, `--amend`, force/delete `push`, `GIT_*` config overrides) trigger an inline Antigravity `force_ask` confirmation so you can approve or deny with one click. Non-git commands and safe Git builtins (`status`, `diff`, `log`, `add`, `commit`) return in a few milliseconds with **zero child processes spawned**.
   - **On-demand skills (zero MCP context overhead):** Use `/verify`, `/code-review`, and `/pr-bundle` whenever you want them.

3. **Optional — add project rules to a repo (`anvil init`):**

   ```bash
   cd /path/to/your-repo
   anvil init
   ```

   Writes a minimal `anvil.json` (plus `.anvil/` in `.gitignore` and non-destructive `pre-commit`/`post-commit` hooks; pass `--no-hooks`, `--pre-push`, or `--scaffold-agents` for legacy per-repo `.agents/` files). Once a repo has `anvil.json`:

   - **`PreToolUse` (zero child processes):** Protects `governance_paths` via inline `force_ask`, blocks unsolicited scratchpad `.md` files (`markdown_guard`) via `deny`, and enforces active worktree `owned_paths` leases.
   - **`Stop` (`<200ms` by default):** Runs single-pass diff policy (`structural_rules`, `comment_guard`, `markdown_guard`) and Rust AST anti-tautology lints before the agent stops, skips unchanged Q&A turns automatically, and caps retries (`max_retries: 2`) so loops never get stuck. Opt into full compile/lint/test `Stop` gating per repo with `"stop_hook": { "mode": "verify", "profile": "quick" }` in `anvil.json`.

## Why `anvil`?

Prompt rules fade over long contexts, while heavy agent frameworks slow down everyday work. `anvil` moves deterministic invariants into lightweight native hooks:

- **Zero-lag fast path:** `read_file` and search tools never invoke `anvil`; `run_command` (non-git / safe git) and file edits spawn **zero child processes**; unchanged `Stop` turns short-circuit immediately.
- **Declarative Policy & Anti-Slop (`anvil.json`):** Enforces import/layer walls (`structural_rules`), anti-suppression & skipped-test guards (`comment_guard`), unsolicited Markdown & governance-edit gates (`markdown_guard`), Feature Maps (`features`), and risk elevation (`trust_zones`) without allowing repo-tracked command execution.
- **`HEAD`-Stamped Tiered Verification (`anvil verify`):** Auto-formats first (lease-scoped when active), runs typechecks, lints, tests, and AST anti-tautology checks across **Rust** (`cargo`), **Python** (`uv`, `ruff`, `ty`), and **TypeScript** (`bun`), plus profile-gated (`quick`/`standard`/`release`) custom runtime/benchmark/formal steps bound strictly in untracked `.anvil/worker.json`.
- **Local AI Code Review (`/code-review`):** Uses [`REVIEW.md`](REVIEW.md) to build AST-aware review packets, ingest walkthroughs + `statechart_mermaid` diagrams, graduate recurring defects to `anvil.json` (`insights`), and distill transcript-free PR summaries (`/pr-bundle`).

## Opt-In Supervision Mode (Multi-Agent & High-Stakes Work)

For long autonomous runs or concurrent agents where chat transcripts stop scaling, `anvil` also includes an opt-in local control plane (`.anvil/` SQLite WAL + JSONL + Git worktrees):

<p align="center">
  <img src="docs/assets/anvil-ui.png" alt="anvil ui supervision dashboard" width="840" />
</p>

- **Interactive TUI (`anvil` / `anvil ui`):** Monitor tasks, isolated `.anvil/worktrees/<task_id>` leases, `HEAD` verification status, patch-backed findings, and `pr-bundle` readiness across 5 tabs.
- **Opt-in MCP Server (`anvil plugin install --with-mcp`):** Exposes stdio JSON-RPC 2.0 tools (`--read-only` / `--reviewer` / read-write) with validated per-call `workspace` overrides.

<details>
<summary>Example Supervision Mode CLI workflow</summary>

```bash
anvil intent create --title "Harden parser" --own "src/**"
anvil worktree open ANV-1 --own "src/**"
anvil worktree exec ANV-1 --audit -- cargo test   # or `uv run pytest` / `bun test`
anvil verify --task ANV-1
anvil intent close ANV-1 --evidence "verification clean on HEAD"
anvil pr-bundle --task ANV-1
```

</details>

Run `anvil --help` to see all subcommands (`plugin`, `hook`, `init`, `verify`, `review`, `pr-bundle`, `doctor`, `git-guard`, `git-override`, `hooks`, `intent`, `worktree`, `ctx`, `finding`, `learning`, `mcp`, `statusline`, `stats`, `ui`).

## Defaults vs. Opt-In

**Active out of the box after `anvil plugin install`**
- **Inline destructive-Git confirmation (`PreToolUse`):** Guards all Git repositories with zero per-repo files and zero `.anvil/` creation.
- **3 on-demand skills:** `/verify`, `/code-review`, and `/pr-bundle` (no MCP tools loaded into context).

**Active in repos with `anvil.json` (`anvil init`)**
- **Inline governance confirmation & unsolicited `.md` / lease blocking (`PreToolUse`).**
- **Sub-200ms `Stop` policy + AST anti-tautology lints** (with `max_retries: 2` circuit breaker and unchanged-turn short-circuit).
- **Non-destructive Git hooks (`pre-commit`, `post-commit`)**; skip with `--no-hooks`.

**Opt-in (off by default)**
- **Full build/test `Stop` gating:** Set `"stop_hook": { "mode": "verify", "profile": "quick" }` in `anvil.json`.
- **Global MCP server:** Pass `anvil plugin install --with-mcp`.
- **`pre-push` verification gate:** Pass `anvil init --pre-push` (or `anvil hooks install --pre-push`).
- **Legacy per-repo `.agents/` scaffolding:** Pass `anvil init --scaffold-agents`.
- **Automatic commit review queueing:** Set `auto_enqueue_on_commit: true` in [`REVIEW.md`](REVIEW.md).

## Compatibility

- **Full verification & workflow:** Rust (`cargo`), Python (`uv`, `ruff`, `ty`), and TypeScript (`bun`).
- **Any other Git repository:** Global Antigravity plugin hooks (`git-guard`, `markdown_guard`, `governance_paths`, `structural_rules`), `anvil init`, `review`, `pr-bundle`, tasks, worktrees, and `anvil ui` all work out of the box.
- **Currently Rust-only:** `anvil ctx pack` and AST anti-tautology scanning operate on `*.rs` via `tree-sitter-rust`.

## Documentation

- [Antigravity Plugin & Supervision Guide](docs/architecture/antigravity-supervision.md) — Native `hooks.json` lifecycle, plugin architecture, and opt-in `anvil ui` controls.
- [Architecture Overview](docs/architecture/overview.md) — Crate layout, `.anvil/` storage, and permissions baseline.
- [Local AI Code Review Engine](docs/architecture/review-engine.md) — Review queues, panel synthesis, learnings, and refine loop.

## License

Licensed under the [BSD-3-Clause License](LICENSE).
