# Human Supervision, Existing Repos & Google Antigravity Integration

`anvil` acts as a **shared local control plane (`.anvil/`)** between Google Antigravity agents and the human operator. Agents read workspace rules and invoke tools over stdio MCP (`anvil mcp`), while you supervise, constrain, and sign off on their work through the terminal cockpit (`anvil ui`) and Git/verification gates.

---

## 1. High-Level Integration Architecture

```mermaid
flowchart LR
    subgraph AGY["Google Antigravity"]
        CtxLoad["Context Discovery (AGENTS.md, .agents/rules, .agents/skills)"]
        McpClient["Stdio MCP Client (global/plugin mcp_config.json)"]
        ShellHud["Agent Shell & CLI HUD (run_command, settings.json, statusline)"]
    end

    subgraph ANV["Anvil Binary (anvil) & Workspace State"]
        McpSrv["anvil mcp Server (stdio JSON-RPC 2.0: 29 RW / 17 Reviewer / 13 RO)"]
        Engines["Engines (git-guard, hooks, cargo+AST verify, ctx, review)"]
        Ledger[".anvil/ Control Plane (state.db WAL, events.jsonl, worktrees/, leases/, verify/)"]
    end

    subgraph HUM["Human Supervisor"]
        Tui["Cockpit TUI: anvil ui (5 tabs, 2s refresh, !HUMAN, RO/RW)"]
        Gates["Operator Gates (git-override 0600 token, verify, pr-bundle)"]
    end

    CtxLoad -->|"Teaches agent workflow"| McpSrv
    McpClient <-->|"JSON-RPC over stdin/stdout"| McpSrv
    ShellHud -->|"git-guard, worktree exec, statusline JSON"| Engines

    McpSrv <-->|"Reads & mutates tasks, leases, findings"| Ledger
    Engines <-->|"Audits leases, stamps HEAD, verifies token"| Ledger

    Ledger <-->|"2s live sync & status/mode controls"| Tui
    Ledger -->|"doctor, findings & diff bundle"| Gates
    Gates -->|"Issues 0600 override token & triggers verify"| Engines
```

### The Four Integration Touchpoints

| Channel | How Antigravity Connects | Where It Lives / How It Is Controlled |
| --- | --- | --- |
| **1. Rules & Skills Discovery** | Antigravity walks up from the working directory to the repository root to load `AGENTS.md`, flat `.agents/rules/*.md`, and `.agents/skills/*/SKILL.md` on demand. | Scaffolded by `anvil init` and audited by `anvil doctor`. Skills (`worktree-start`, `spec-converge`, `verify-branch`, `pr-distill`) steer agents to use `anvil` tools. |
| **2. Live Stdio MCP Bridge** | Antigravity spawns `anvil mcp --workspace .` over synchronous `stdin`/`stdout` JSON-RPC 2.0, exposing 29 tools (or 17 with `--reviewer`, or 13 strict read-only tools with `--read-only`). | `anvil init` writes workspace `.agents/mcp_config.json` (checked by `anvil doctor`). Register the `anvil` server in Antigravity's global `~/.gemini/config/mcp_config.json`, UI **MCP Servers** settings, or a plugin `mcp_config.json` so sessions attach the tools. |
| **3. Shell Guardrails & HUD** | Agent terminal commands can execute via `anvil git-guard` and `anvil worktree exec <task_id> --audit`, backed by `.git/hooks/` and `settings.json` command deny rules. | Baseline `permissions.deny` rules live in `~/.gemini/antigravity-cli/settings.json`; `anvil statusline` reads Antigravity session JSON on `stdin`. |
| **4. Shared `.anvil/` Ledger** | Antigravity (`anvil mcp`) and the human (`anvil ui` / CLI) read and write the same workspace-local files — there is no separate background daemon or socket. | `.anvil/state.db` (SQLite WAL), `.anvil/events.jsonl`, `.anvil/worktrees/<task_id>/`, `.anvil/leases/<task_id>.json`, `.anvil/verify/*.json`, and `.anvil/override_token.json`. |

---

## 2. End-to-End Supervision Workflow

```mermaid
sequenceDiagram
    autonumber
    participant H as Human via anvil ui
    participant A as Antigravity Agent
    participant M as anvil mcp and .anvil
    participant G as Git Worktree and Verify

    H->>M: anvil init (scaffolds, installs hooks, runs doctor)
    M-->>A: AGENTS.md, rules, and skills discovered

    H->>M: Create task ANV-1 with owned_paths globs
    A->>M: intent_get_card and intent_claim
    A->>M: worktree_open ANV-1
    M->>G: Create .anvil/worktrees/ANV-1 and lease JSON

    A->>M: ctx_pack and ctx_fence
    A->>G: Edit files and run anvil git-guard / pre-commit
    G-->>M: post-commit logs commit into events.jsonl

    A->>M: verify_run
    M->>G: Run cargo check, clippy, test, AST anti-tautology lint
    G-->>M: Write HEAD SHA + blake3 stamp to .anvil/verify/

    Note over A,M: Optional reviewer agent using --read-only MCP
    A->>M: finding_open (if issues remain)
    A->>M: intent_handoff (sets attention = needs_human)

    M-->>H: !HUMAN badge and live events appear in anvil ui
    H->>M: Inspect diffs/leases, press v to verify, x to resolve
    H->>M: intent_close (requires clean HEAD stamp and 0 open findings)
    H->>M: pr_bundle (transcript-free Outcome / Verification / Risk)
```

### How You Supervise in `anvil ui`

Launch `anvil` (or `anvil ui` / `anvil tui`) in a terminal split alongside your Antigravity session. It polls `.anvil/` and Git every 2 seconds across five tabs (`1`–`5` or `Tab`), each using a consistent flex layout (left queue/checklist, top-right Decision Card, bottom-right details):

| Tab | What You Supervise | Operator Actions |
| --- | --- | --- |
| **`1 Tasks`** | Task queue (`YOUR TURN` / `AI WORKING` badges), Getting Started card when uninitialized (`SETUP NEEDED` + `How Anvil Works` guide), top-right `Next Step` verdict (`READY TO APPROVE`, `NEEDS REVIEW`, `BLOCKED`, `APPROVED`), latest note, and plain-English recent activity. | `I` set up repo · `A` approve & close · `R` request changes · `n` new task · `s` change status · `m` toggle edit access · `w` open workspace |
| **`2 Workspaces`** | Isolated `.anvil/worktrees/<task_id>` checkouts, dirty file list, live **`OUTSIDE ALLOWED FILES`** alerts for edits outside `owned_paths`, and Git Safety unlock token status. | `X` remove workspace · `o` unlock Git safety for 2m (`ANVIL_GIT_OVERRIDE_TOKEN`) |
| **`3 Checks`** | Structured check suite (`Compile`, `Linter`, `Tests`, `Test quality`), verdict (`ALL CHECKS PASSED`, `CHECKS FAILED`, `OUTDATED`, `NOT CHECKED YET`), and `What Passed` / `Errors & Warnings`. | `v` run checks async · `A` approve task · `j`/`k` scroll output |
| **`4 Review`** | Open-by-default severity-sorted review issues (`title`, `guideline_ref`, filename-preserving paths), calm resolved history, `What's Wrong` + `Suggested Fix` `-`/`+` diff + `Code Context` before compact metadata, comments, and `Project Rules Checked` / Mermaid summary (`L`). | `a` apply fix · `x` fixed · `W` ignore · `c` comment · `l` mute rule · `f` open/all · `t` task/all · `L` summary |
| **`5 Ship & PR`** | Pre-Ship Checklist (`Repo setup`, `Tests & lint`, `Review issues`, `File scope`) and styled `anvil pr-bundle` Pull Request Summary preview. | `A` approve task · `v` run checks · `r` refresh · `j`/`k` scroll PR summary |

### Mechanical Guardrails (Enforced Beyond Prompts)

- **Destructive-Git block & override (`anvil git-guard` / `anvil git-override`):** Blocks `reset`, `stash`, `clean`, `commit --amend`, force/delete `push`, `-c`/`--config-env`/`--exec-path` overrides, and destructive or flag-bearing Git aliases (recursively resolved while sanitizing `GIT_*` config/dir/SSH/editor env vars) unless an operator mints a short-lived `0600` token in `.anvil/override_token.json` (`o` in `anvil ui`, or `anvil git-override --ttl-secs 120`) and exports `ANVIL_GIT_OVERRIDE_TOKEN`.
- **Non-destructive Git hooks (`anvil init` / `anvil hooks install`):**
  - `pre-commit`: installed automatically by `anvil init` in Git repos (`--no-hooks` skips); runs `worktree audit` inside `.anvil/worktrees/<task_id>` to catch `owned_paths` violations and enforce `anvil.json` `markdown_guard` / `governance_paths` before committing.
  - `post-commit`: logs commits into `.anvil/events.jsonl`.
  - `--pre-push` (optional): blocks `git push` unless `anvil verify --status-only` is clean on `HEAD`.
- **Declarative Policy, Feature Maps & Trust Zones (`anvil.json`):** `anvil.json` enforces `structural_rules`, `comment_guard`, `markdown_guard`, Feature Maps (`features`), declarative `verify_steps` (`quick`/`standard`/`release`), and `trust_zones` risk elevation (`critical_paths` / `guarded_paths`) while rejecting any executable keys. Audit repo health and codebase gardening with `anvil doctor --garden`.
- **Read-only MCP (`--read-only` / `--reviewer`):** `anvil mcp --workspace . --read-only` physically omits all 16 mutating/review-writing tools (exposing 13 read-only inspection tools) and never writes `.anvil/` on disk, while `--reviewer` exposes 17 tools including review ledger writes.
- **Evidence-gated closing:** `anvil intent close` (and MCP `intent_close`) refuses to close a task unless `HEAD` verification is `clean`, open findings equal `0`, and (`arch` tier) matching `formal`/`runtime` `verify_steps` passed cleanly (unless `--force` is passed).
- **Session HUD & telemetry:** Pipe Antigravity session JSON into `anvil statusline` for `[task_id | tier | worktree | HEAD: verified/dirty | N open findings | !HUMAN]`, or run `anvil stats` for per-task verify totals plus 30-day Git revert rate, 48h fix-forward churn, and net LOC metrics.

---

## 3. Adopting `anvil` in an Existing Repository

```mermaid
flowchart TD
    Install["1. Put anvil on PATH (cargo install --path crates/anvil-cli)"] --> Init["2. Run anvil init (non-destructive: skips existing files, updates .gitignore)"]
    Init --> Doctor["3. Run anvil doctor (fix AGENTS.md, CLAUDE.md symlink, rules, mcp_config.json)"]
    Doctor --> Register["4. Register anvil mcp in Antigravity global/plugin MCP config"]
    Register --> Hooks["5. Optional: anvil hooks install (marker-fenced into .git/hooks)"]
    Hooks --> Lang{"Existing repo language?"}

    Lang -->|"Rust / Cargo"| RustFlow["Full stack: tasks, worktrees, git-guard, ui, ctx pack, verify (cargo + AST lint), --pre-push"]
    Lang -->|"Python (uv, Ruff, ty)"| PyFlow["Full verify + workflow: tasks, worktrees, leases, git-guard, ui, verify (uv ruff format, ty check, ruff check, pytest/unittest), --pre-push"]
    Lang -->|"TypeScript (bun)"| TsFlow["Full verify + workflow: tasks, worktrees, leases, git-guard, ui, verify (bun fmt, bun check, bun lint, bun test), --pre-push"]
    Lang -->|"Other (Go, C++, etc.)"| GenericFlow["Git & workflow stack: tasks, worktrees, leases, git-guard, findings, ui, pr-bundle (pass --force on close; skip verify & ctx pack)"]
```

### Step-by-Step Setup

1. **Install `anvil` onto `$PATH`** (so `.agents/mcp_config.json` and `.git/hooks/` in any repository can invoke `anvil`):
   ```bash
   cargo install --path /path/to/anvil/crates/anvil-cli
   ```
   *(Or point `"command"` in your MCP config to the built `./target/release/anvil` binary.)*

2. **Bootstrap the existing repo non-destructively:**
   ```bash
   cd /path/to/existing-repo
   anvil init
   anvil doctor
   ```
   `anvil init` **skips any file that already exists** (unless `--force` is passed) and only appends `.anvil/` to `.gitignore` if missing. If the repo already has custom configs, use `anvil doctor` to reconcile them:
   - `AGENTS.md`: plain Markdown without YAML frontmatter (`<= 24,000` bytes).
   - `CLAUDE.md`: symlink pointing to `AGENTS.md`.
   - `.agents/rules/*.md`: flat directory (no subfolders) with YAML frontmatter `trigger` (`always_on`, `glob`, `model_decision`, or `manual`).
   - `.agents/skills/*/SKILL.md`: valid `name` and `description` frontmatter; no deprecated `.agents/workflows/` directory.
   - `.agents/mcp_config.json`: valid JSON with `mcpServers` and no `${VAR}` placeholders (plus register `"anvil"` in Antigravity's global `~/.gemini/config/mcp_config.json` or UI MCP Settings).

3. **Install non-destructive Git hooks (optional):**
   ```bash
   anvil hooks install            # pre-commit lease audit + post-commit event log
   # Rust, Python (uv/ruff/ty), or TypeScript (bun) repos:
   anvil hooks install --pre-push # also blocks git push until HEAD verify stamp is clean
   ```
   Hook blocks are wrapped in `# >>> anvil-managed-hook >>>` markers so existing `.git/hooks/*` scripts stay intact (`anvil hooks uninstall` removes only `anvil`'s block).

4. **Run tasks with `anvil ui`:**
   Open `anvil ui` in the repo root (it opens cleanly even before `.anvil/state.db` exists), press `n` to create a task with `owned_paths` globs, press `w` to open `.anvil/worktrees/<task_id>`, and let your Antigravity agent work inside that worktree.

### Compatibility Scope by Language

- **Works in any Git repository:** `intent` ledger, Scale Router (`quick`/`standard`/`arch`), timed claims, `handoff` (`!HUMAN`/`!AGENT`), `worktree` isolation & `owned_paths` glob leases, `git-guard` / `git-override`, `pre-commit` / `post-commit` hooks, `finding` ledger, `ctx fence`, `doctor`, `init`, `ui`, `statusline`, `stats`, and `pr-bundle`.
- **Supported by `anvil verify`:**
  - **Rust:** auto-format (`cargo fmt` / lease-scoped `rustfmt`), `cargo check`, `cargo clippy -- -D warnings`, `cargo test`, and `tree-sitter-rust` AST anti-tautology test lints.
  - **Python:** auto-format (`uv run ruff format`), typecheck (`uv run ty check`), lint (`uv run ruff check`), and tests (`uv run pytest`, falling back to `uv run python -m unittest discover`).
  - **TypeScript:** auto-format (`bun fmt --no-script`), typecheck (`bun check --no-script`), lint (`bun lint --no-script --max-warnings=0`), and tests (`bun test`).
  - *(Auto-formatting across Rust, Python, and TypeScript is scoped to `owned_paths` when a task lease is active. In other ecosystems like Go/C++, skip `--pre-push` and pass `--force` to `anvil intent close`.)*
- **Currently Rust-only:** `anvil ctx pack` and AST anti-tautology test scanning operate on `*.rs` files via `tree-sitter-rust`.
