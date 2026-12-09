# Onboarding & High-Level Architecture

Welcome to **`anvil`** — a single-binary Rust guardrail, verification, and local workflow toolkit built natively for **Google Antigravity**.

This guide is designed to give a new contributor the **big picture** in a few minutes: why `anvil` exists, how the 7 crates fit together, how core workflows run at runtime, and which invariants you need to preserve. For an exhaustive symbol-by-symbol and storage reference sheet, see [overview.md](overview.md).

---

## 1. The 30-Second Mental Model

Rules written in prompts or `AGENTS.md` are only advisory — as AI sessions grow long, models can forget them, drop stray scratchpad files, silence warnings (`#[allow(...)]`), run destructive Git commands, or collide when editing the same checkout in parallel.

`anvil` moves critical safety and quality checks **out of prompts and into deterministic local enforcement**:

- **Zero-lag interception:** Catches destructive Git commands (`reset`, `clean`, `stash`, `--amend`, force-push) and out-of-scope file edits at Antigravity tool boundaries (`PreToolUse` / `Stop`).
- **Progressive opt-in:** Works globally with zero repo setup, adds lightweight repo guardrails via `anvil.json`, and unlocks an opt-in multi-agent control plane (`.anvil/`, TUI cockpit, and stdio MCP server) when tasks grow larger.
- **Self-contained binary:** Compiles to one Rust binary (`anvil`, Rust 2024 edition) with **no async runtime** (zero `tokio`), **no C Git library** (shells out to `git` + fast filesystem `stat`), **no external YAML parser**, and **bundled SQLite (WAL mode)**.

### Three Progressive Layers of Adoption

| Layer | How It Is Activated | What You Get | Repo Footprint |
| --- | --- | --- | --- |
| **1. Global Plugin** *(default)* | `anvil plugin install` | Inline confirmation on destructive Git commands + 3 on-demand skills (`/verify`, `/code-review`, `/pr-bundle`). | **Zero** files created in repos |
| **2. Repo Guardrails** | `anvil init` | Adds `anvil.json` rules, unsolicited `.md` & governance-path guards, `<200ms` turn-end diff lint, and safe `pre-commit`/`post-commit` Git hooks. | `anvil.json` + `.gitignore` update |
| **3. Supervision Control Plane** | `anvil ui` / `anvil intent` / `--with-mcp` | Task ledger (`state.db`), isolated Git worktrees + path leases, `HEAD`-stamped verification, local AI code review engine, TUI cockpit, and stdio MCP tools. | `.anvil/` directory (gitignored) |

---

## 2. System Context

The diagram below shows how Google Antigravity, the global plugin, the `anvil` binary, repository configuration, and local runtime state connect:

```mermaid
flowchart LR
    subgraph AGY["Google Antigravity"]
        Agent["AI Agent Session"]
        HooksAPI["Lifecycle Hooks (PreToolUse and Stop)"]
        MCPClient["Optional MCP Client"]
        SkillsUI["Skills (/verify, /code-review, /pr-bundle)"]
    end

    subgraph Plugin["Global Plugin (~/.gemini/config/plugins/anvil/)"]
        PluginJSON["plugin.json + hooks.json"]
        CoreSkills["3 CLI-Backed Skills"]
    end

    subgraph Binary["anvil Single Binary (crates/anvil-cli)"]
        HookCmd["hook pre-tool-use / stop"]
        CLICmd["CLI Subcommands and statusline"]
        TUI["anvil ui (5-Tab Ratatui Cockpit)"]
        MCPServer["anvil mcp (Sync Stdio JSON-RPC 2.0)"]
    end

    subgraph Repo["Git Repository"]
        Policy["anvil.json and REVIEW.md (Declarative, Tracked)"]
        LocalState[".anvil/ (SQLite WAL, Leases, Worktrees, Verify Stamps)"]
        Tools["git + cargo / uv / ruff / ty / pytest / bun"]
    end

    Agent --> HooksAPI --> PluginJSON --> HookCmd
    Agent --> SkillsUI --> CoreSkills --> CLICmd
    MCPClient -. opt-in with --with-mcp .-> MCPServer
    Human["Developer / Reviewer"] --> CLICmd
    Human --> TUI

    HookCmd --> Policy
    HookCmd --> LocalState
    CLICmd --> LocalState
    TUI --> LocalState
    MCPServer --> LocalState
    CLICmd --> Tools
    MCPServer --> Tools
```

---

## 3. Workspace Architecture: The 7-Crate DAG

The repository is a 7-crate Cargo workspace organized as a strict **directed acyclic graph (DAG)**. Lower layers know nothing about higher layers, and `anvil-intent` sits at the root with zero internal crate dependencies.

```mermaid
flowchart TB
    subgraph L4["4. Delivery and Interfaces"]
        CLI["anvil-cli (Binary: CLI, Hooks, Plugin Installer, Statusline, Ratatui TUI)"]
        MCP["anvil-mcp (Sync Stdio JSON-RPC 2.0 Server)"]
    end

    subgraph L3["3. Workflow Orchestration"]
        REV["anvil-review (Review Engine, Refine Loop, Insights, Doctor, Init, PR Bundle)"]
    end

    subgraph L2["2. Domain Engines"]
        VER["anvil-verify (HEAD-Stamped Verifier, AST Anti-Tautology, Policy Lint)"]
        GIT["anvil-git (Worktrees, Path Leases, Git Guard, Diffs, Hooks)"]
        CTX["anvil-ctx (Tree-sitter Rust AST Packer and quoted_data Fence)"]
    end

    subgraph L1["1. Foundation (DAG Root)"]
        INT["anvil-intent (SQLite WAL, JSONL Events, anvil.json Policy, Scale Router)"]
    end

    CLI --> MCP
    CLI --> REV
    MCP --> REV
    REV --> VER
    VER --> GIT
    VER --> CTX
    GIT --> INT
    CTX --> INT
```

> *Arrows highlight the primary architectural layering. Higher crates (`anvil-cli`, `anvil-mcp`, `anvil-review`, `anvil-verify`) also import lower crates directly down to `anvil-intent`, while `anvil-git` and `anvil-ctx` are independent domain peers that depend only on `anvil-intent`.*

### Crate-by-Crate Responsibilities

| Crate | Layer | What It Owns | Error Type |
| --- | --- | --- | --- |
| **`anvil-intent`** | Foundation (Root) | `.anvil/state.db` (SQLite WAL, schema v3), `.anvil/events.jsonl`, `anvil.json` & `worker.json` parsing/validation, Task-Scale Router (`quick`/`standard`/`arch` + `trust_zones`), TTL claims, safe bounded I/O (`reject_if_symlink`, `safe_rel_path`), bounded subprocess runner, UTC RFC3339 timestamps, and glob matching. | `thiserror` |
| **`anvil-git`** | Domain | Isolated `.anvil/worktrees/<task_id>` lifecycle, `owned_paths` lease enforcement, zero-subprocess Git root discovery (`find_git_root_fast`), destructive-Git command inspector & override tokens, unified diff parsing + hunk `blake3` hashing, safe line patching, Git health metrics, and `pre-commit`/`post-commit`/`pre-push` hook management. | `thiserror` |
| **`anvil-ctx`** | Domain | Tree-sitter Rust AST symbol map & XML context packer (`ctx_pack` with `anvil.json` Feature Map scoping), enclosing-item & blast-radius extraction for code reviews, and XML-escaped `<quoted_data>` untrusted input fencing (`ctx_fence`). | `thiserror` |
| **`anvil-verify`** | Domain | `HEAD`-stamped + `blake3`-fingerprinted verification across Rust (`cargo`), Python (`uv`/`ruff`/`ty`/`pytest`), and TypeScript (`bun`); `<200ms` single-pass `lint_diff_fast`; Tree-sitter AST anti-tautology test checks; `anvil.json` `comment_guard` & `structural_rules`; and `quick`/`standard`/`release` custom `verify_steps` + benchmarks. | `thiserror` |
| **`anvil-review`** | Orchestration | Local AI code review engine: `REVIEW.md` config, `review_pack` context bundling, multi-model panel ingestion & deduplication, stale-finding compaction, inline patch application, `refine` closed loop (with 2x identical-failure circuit breaker), `insights` graduation into deterministic rules/tests, `doctor` (`--garden`), `init`, and 3-section `pr-bundle` summaries. | `thiserror` |
| **`anvil-mcp`** | Interface | Synchronous stdio JSON-RPC 2.0 MCP server (8 MiB frame cap, validated per-call `workspace` override) exposing role-filtered toolsets: **`--read-only`** (13 tools), **`--reviewer`** (17 tools), and **read-write** (29 tools). | `thiserror` -> JSON-RPC |
| **`anvil-cli`** | Binary & UI | The unified `anvil` executable: `clap` CLI subcommands, Antigravity `hook` handlers (`pre-tool-use`, `stop`, `explain`), global `plugin` installer, stdin `statusline` HUD, and the optional `ratatui` `ui` command center (5 tabs + `[T]` feature toggles, gated behind the default-on `tui` feature). | `anyhow` *(CLI only)* |

---

## 4. How Core Workflows Execute

### A. Antigravity Hook Fast Path (`PreToolUse` & `Stop`)

`anvil` is engineered so normal reading, searching, and Q&A turns add **zero** overhead:

```mermaid
flowchart LR
    ToolCall["Antigravity Tool Call"] --> Match{"Matches run_command or file write?"}
    Match -- No, read or search --> Skip["Anvil never spawned"]
    Match -- run_command --> GitCheck["In-memory shell inspector (0 subprocesses on safe/non-git)"]
    GitCheck -- Safe --> Allow1["allow"]
    GitCheck -- Destructive git --> Ask1["force_ask (1-click approval)"]

    Match -- edit or write --> RootStat["stat ancestor .git and check anvil.json / .anvil/"]
    RootStat -- Unconfigured repo --> Allow1
    RootStat -- Configured repo --> Guards["Lease Guard + Markdown Guard + Governance Guard"]
    Guards -- governance_paths --> Ask1
    Guards -- Out of lease or unsolicited md --> Deny["deny with remediation"]
    Guards -- Clean --> Allow1

    TurnEnd["Turn Ends (Stop Hook, NO_TOOL_CALL)"] --> Fingerprint{"Repo has anvil.json and diff changed?"}
    Fingerprint -- No --> StopAllow["Done (skipped via fingerprint)"]
    Fingerprint -- Yes --> FastLint["lint_diff_fast (under 200ms policy and AST lint, 0 disk writes)"]
    FastLint -- Violations within max_retries --> Continue["continue with file/line diagnostics"]
    FastLint -- Clean and stop_hook mode verify --> FullVerify["verify_run (profile tests and checks)"]
    FastLint -- Clean, default policy mode --> StopAllow
```

See [antigravity-supervision.md](antigravity-supervision.md) for the full hook configuration, retry loop-breaker details, and `anvil ui` controls.

### B. Supervised Task, Worktree, Verification & Review Flow

For non-trivial features or parallel agents, `anvil` coordinates work around a single task ID (such as `ANV-1`) tracked in `.anvil/state.db`:

```mermaid
sequenceDiagram
    actor Dev as Developer or Agent
    participant Intent as anvil-intent
    participant Git as anvil-git
    participant Ctx as anvil-ctx
    participant Verify as anvil-verify
    participant Review as anvil-review

    Dev->>Intent: intent create (title, --own globs)
    Intent-->>Dev: Task card + ScaleRoute (quick / standard / arch + trust_zones)

    Dev->>Git: worktree open ANV-1 --own "crates/..."
    Git-->>Dev: .anvil/worktrees/ANV-1 + .anvil/leases/ANV-1.json

    Dev->>Ctx: ctx pack (--feature / target_files)
    Ctx-->>Dev: Bounded XML (AST signatures + targeted sources)

    Note over Dev,Git: Edits stay inside leased owned_paths

    Dev->>Verify: verify --task ANV-1
    Verify-->>Dev: .anvil/verify/ANV-1.json (HEAD SHA + blake3 tree stamp)

    Dev->>Review: review pack / run / refine (/code-review)
    Review->>Ctx: Fence REVIEW.md, learnings, findings, and diffs
    Review-->>Dev: Findings and walkthrough stored in .anvil/state.db

    Dev->>Review: intent close ANV-1 and pr-bundle
    Note over Review: Arch tasks require clean HEAD verify and 0 open findings
    Review-->>Dev: Transcript-free 3-section PR summary (Outcome / Verification / Risk)
```

### C. Local AI Review & Refinement Loop

Code reviews are **manual by default** (`/code-review`, `anvil review run`, or `anvil review pack` + `ingest`), with optional commit-triggered queueing (`auto_enqueue_on_commit: true` in `REVIEW.md`):

- `review_pack` bundles the diff, enclosing Rust AST items, blast-radius imports, latest verification state, `REVIEW.md` guidelines, and active `learnings` — wrapping untrusted inputs in `<quoted_data>` fences via `ctx_fence`.
- `review_ingest` deduplicates multi-model panel findings, filters by severity/confidence and muted learnings, and records structured findings, walkthrough layers, `guideline_checks`, and Mermaid diagrams in `.anvil/state.db`.
- `anvil review refine` runs a bounded fix-verify-review loop (`compact` -> `verify` -> `review` -> fixer) and trips a circuit breaker (`NeedsHuman`) if the exact same failure signature persists across two consecutive iterations.
- `anvil review insights` mines resolved/recurring issues to suggest deterministic **Inverse-Pyramid** upgrades (`anvil.json` structural rules, `comment_guard` rules, or behavioral tests) instead of bloated prompt checklists.

See [review-engine.md](review-engine.md) for details.

### D. Three-Mode MCP Server (`anvil mcp`)

When an AI agent connects over synchronous stdio JSON-RPC 2.0, `anvil-mcp` enforces permissions structurally by **physically omitting** out-of-privilege tools from `tools/list` and rejecting disallowed `tools/call` calls:

| Mode Flag | Exposed Tools | Intended Consumer |
| --- | --- | --- |
| `--read-only` | **13 tools** (`intent_list`, `intent_get_card`, `ctx_pack`, `ctx_fence`, `verify_status`, `finding_list`, `pr_bundle`, `doctor_check`, `review_pack`, `review_status`, `finding_comment_list`, `learning_list`, `review_insights`) | Research, planning, or read-only subagents |
| `--reviewer` | **17 tools** (all 13 read-only tools + `finding_open`, `finding_comment`, `review_ingest`, `learning_add`) | Isolated adversarial code-review subagents |
| *(default)* | **29 tools** (all 17 above + task/worktree mutations, `verify_run`, `finding_resolve`, `finding_compact`, `finding_apply`, `learning_remove`) | Full implementation and supervision agents |

Every MCP call also accepts an optional `"workspace"` directory override, validated against symlinks and non-directories before execution.

---

## 5. Where Everything Lives on Disk

Separating **tracked repository policy**, **untracked local runtime state**, and **global plugin files** keeps repositories clean while keeping enforcement deterministic:

```text
anvil/                                    # Repository root
├── AGENTS.md                             # Workspace constitution & agent invariants
├── CLAUDE.md -> AGENTS.md                # Symlink checked by `anvil doctor`
├── Cargo.toml                            # 7-crate workspace definition (Rust 2024)
├── anvil.json                            # Tracked DECLARATIVE policy (markdown/comment guards,
│                                         # structural_rules, verify_steps, features, trust_zones, stop_hook)
├── REVIEW.md                             # Tracked DECLARATIVE code review guidelines & thresholds
├── crates/
│   ├── anvil-intent/                     # SQLite store, policy/worker config, scale router
│   ├── anvil-git/                        # Worktrees, path leases, git-guard, diffs, hooks
│   ├── anvil-ctx/                        # Tree-sitter Rust AST packer & <quoted_data> fence
│   ├── anvil-verify/                     # HEAD-stamped verifier, anti-tautology, policy lint
│   ├── anvil-review/                     # Review queue/ingest, refine, insights, doctor, init, PR bundle
│   ├── anvil-mcp/                        # Sync stdio JSON-RPC 2.0 MCP server (13/17/29 tools)
│   └── anvil-cli/                        # Unified `anvil` binary + optional `tui` (`src/tui/`)
├── docs/architecture/                    # Living architecture & onboarding docs (never rotting plans)
├── .agents/                              # Repo-local rules & workflow skills (for developing anvil itself)
└── .anvil/                               # GITIGNORED local runtime state (created on demand)
    ├── state.db                          # SQLite WAL (schema v3: tasks, verify_runs, findings, review_jobs, learnings)
    ├── events.jsonl                      # Append-only audit log written after SQLite commits
    ├── leases/<task_id>.json             # Atomic owned_paths glob allowlists
    ├── worktrees/<task_id>/              # Isolated Git worktree checkouts
    ├── verify/                           # latest.json, <task_id>.json, benchmarks.json, artifacts/
    ├── worker.json                       # Optional UNTRACKED executable worker/panel commands
    └── override_token.json               # Short-lived (0o600) Git safety override token

~/.gemini/config/plugins/anvil/           # Global Antigravity plugin (`anvil plugin install`)
├── plugin.json + assets/anvil-logo.jpg   # Plugin manifest & icon
├── hooks.json                            # PreToolUse & Stop hooks -> quoted `anvil` binary
├── skills/{verify,code-review,pr-bundle}/SKILL.md
└── mcp_config.json                       # Written only if `--with-mcp` is passed
```

---

## 6. Key Architectural Invariants

Several structural rules in [anvil.json](../../anvil.json) and [AGENTS.md](../../AGENTS.md) are **mechanically checked** by `anvil verify`, `cargo clippy`, and `anvil doctor`. Keep these in mind when writing code:

1. **Declarative vs. Executable Split:** `anvil.json` and `REVIEW.md` are tracked in Git and strictly declarative (executable command keys are rejected by `anvil-intent` policy validation). Executable commands (`auto_run_worker`, `panel_agents`, `verify_commands`) live strictly in untracked `.anvil/worker.json` or `~/.config/anvil/worker.json`.
2. **Error Boundary (`no-anyhow-in-libs`):** The 6 library crates (`anvil-intent`, `anvil-git`, `anvil-ctx`, `anvil-verify`, `anvil-review`, `anvil-mcp`) must use typed `thiserror` enums. `anyhow` is permitted **only** in `crates/anvil-cli`.
3. **TUI Feature Isolation (`keep-tui-feature-isolated`):** `ratatui` and `crossterm` are gated behind the default-on `tui` feature and may only be imported under `crates/anvil-cli/src/tui/`. Headless builds (`--no-default-features`) must always compile and pass tests.
4. **DAG Root Integrity (`anvil-intent-root-dag`):** `crates/anvil-intent` sits at the root of the crate graph and must never depend on higher-level `anvil-*` crates.
5. **Untrusted Input & Path Safety:** Wrap external logs, issues, `REVIEW.md` text, learnings, and diffs with `ctx_fence` (`<quoted_data>`) before feeding them to review prompts; never follow symlinks or write outside a validated workspace root (`reject_if_symlink`, `safe_rel_path`, `write_safe_under_root`).
6. **Behavioral Anti-Tautology Tests:** Tests must exercise real behavior (real SQLite databases, real temporary Git repos, real stdio JSON-RPC). Never write tests that inspect source files (`include_str!`, `fs::read_to_string` on `src/`), omit assertions, or mock the symbol under test.
7. **Living Docs Only:** Keep architectural documentation up to date under `docs/architecture/`. Do not commit temporary plans (`PLAN.md`, `*.plan.md`, `.agents/plans`) or unsolicited markdown files outside allowed globs.

---

## 7. Day-1 Contributor Cheat Sheet

### Build, Check, and Test Locally

```bash
# Fast compilation + headless check (verifies `tui` feature isolation)
cargo check --workspace
cargo check --workspace --no-default-features

# Strict lint + full behavioral test suite
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Build release binary (also used by local git hooks in this repo)
cargo build --release -p anvil-cli

# Run anvil's own fast diff lint & repo hygiene audit
cargo run -p anvil-cli -- verify --fast
cargo run -p anvil-cli -- doctor --garden
```

### Explore `anvil` Interactively

```bash
# Launch the 5-tab supervision TUI (`1 Tasks`, `2 Workspaces`, `3 Checks`, `4 Review`, `5 Ship & PR`; press `T` for toggles)
cargo run -p anvil-cli -- ui

# Dry-run PreToolUse hook decisions without needing Antigravity
cargo run -p anvil-cli -- hook explain --cmd "git reset --hard"
cargo run -p anvil-cli -- hook explain --path "AGENTS.md"
```

### Where to Read Next

- **[overview.md](overview.md)** — Detailed crate symbol/API inventory, `.anvil/` storage files, and plugin manifest layout.
- **[antigravity-supervision.md](antigravity-supervision.md)** — Hook lifecycle deep dive, `anvil init` flags, and full `anvil ui` keybindings.
- **[review-engine.md](review-engine.md)** — Code review queues, multi-model panel synthesis, learnings, and the `refine` circuit breaker.
