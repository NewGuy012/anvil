# Google Antigravity Plugin Integration & Opt-In Supervision

`anvil` integrates into **Google Antigravity** primarily as an **install-once global plugin** (`~/.gemini/config/plugins/anvil/`) driven by native lifecycle hooks (`hooks.json`) and 3 lean CLI-backed skills (`/verify`, `/code-review`, `/pr-bundle`). For multi-agent or unattended work, you can also opt into its local control plane (`.anvil/`), `anvil ui` terminal cockpit, and stdio MCP server.

---

## 1. Plugin-First Architecture (Default)

```mermaid
flowchart LR
    subgraph AGY["Google Antigravity"]
        Prompt["Direct User Prompting"]
        Pre["PreToolUse Hook (run_command, edit/write)"]
        Stop["Stop Hook (NO_TOOL_CALL)"]
        Skills["3 On-Demand Skills (/verify, /code-review, /pr-bundle)"]
    end

    subgraph Plugin["~/.gemini/config/plugins/anvil/"]
        Manifest["plugin.json + assets/anvil-logo.jpg"]
        Hooks["hooks.json -> quoted anvil binary"]
        SkillFiles["skills/{verify,code-review,pr-bundle}/SKILL.md"]
    end

    subgraph Anvil["anvil Single Binary (Zero-Lag Fast Path)"]
        ShellGuard["check_shell_command_for_git (0 subprocesses on non-git/safe git)"]
        WriteGuard["find_git_root_fast + lease/governance/markdown check (0 subprocesses)"]
        FastLint["lint_diff_fast (<200ms single-pass policy + AST lint)"]
        OptVerify["verify_run (opt-in Stop verify or /verify)"]
    end

    Prompt --> Pre --> Hooks
    Hooks --> ShellGuard
    Hooks --> WriteGuard
    ShellGuard -->|"Destructive git"| ForceAsk["Inline Antigravity force_ask"]
    WriteGuard -->|"governance_paths"| ForceAsk
    WriteGuard -->|"Unsolicited .md / out-of-lease"| Deny["Hard deny with remediation"]

    Prompt --> Stop --> Hooks --> FastLint
    FastLint -->|"Violations (<= max_retries)"| Continue["decision: continue + line diagnostics"]
    FastLint -->|"Clean + stop_hook.mode=verify"| OptVerify
    Skills --> SkillFiles --> OptVerify
```

### Performance Guarantees (Why It Does Not Bog Down Antigravity)

- **Zero hooks on read/search/thinking tools:** `PreToolUse` only matches `run_command` and file edit/write tools; `read_file`, search, and planning calls never spawn `anvil`.
- **Zero child processes on the common path:**
  - `PreToolUse` (`run_command`) skips tokenization immediately when `git` does not appear, and allows known-safe Git builtins (`status`, `diff`, `log`, `add`, `commit` without `--amend`, non-force `push`) purely in-memory.
  - `PreToolUse` (edit/write) discovers the enclosing Git root via pure filesystem ancestor `stat` (`find_git_root_fast`), skips repos without `anvil.json`/`.anvil/` immediately, and checks leases/policies purely in-memory.
- **Zero repo pollution:** Unconfigured repositories never get `.anvil/` directories or `.agents/` files created.
- **Fast `Stop` short-circuit & loop breaker:**
  - Skips non-`NO_TOOL_CALL` terminations (`USER_CANCELED`, `ERROR`, budget caps), non-`anvil.json` repos, and unchanged Q&A turns via an ephemeral `0o700`/`0o600` state fingerprint in `$XDG_RUNTIME_DIR/anvil-hooks` (or user-scoped temp dir).
  - Default `stop_hook.mode = "policy"` runs single-pass `lint_diff_fast` (`<200ms`, zero disk writes) and caps forced continuations at `stop_hook.max_retries` (default `2`, max `5`).
  - Repos wanting full compile/lint/test gating on `Stop` opt in via `anvil.json`:
    ```json
    {
      "stop_hook": {
        "mode": "verify",
        "profile": "quick",
        "max_retries": 2
      }
    }
    ```

### Installing & Managing the Plugin

```bash
cargo install --path crates/anvil-cli
anvil plugin install               # installs ~/.gemini/config/plugins/anvil/ (hooks + 3 skills, zero MCP)
anvil plugin status                # inspect installed version, hook binary health/staleness, skills, MCP
anvil plugin uninstall             # validates plugin.json ownership before removing directory
```

- `anvil plugin install` writes `plugin.json`, `assets/anvil-logo.jpg`, `hooks.json` (`PreToolUse` for `run_command` and `edit_file|write_file|write_to_file|replace_file_content|multi_replace_file_content`, plus `Stop`), and `skills/{verify,code-review,pr-bundle}/SKILL.md` under `~/.gemini/config/plugins/anvil/`. It resolves and POSIX-quotes the canonical `anvil` executable path (`--anvil-bin` to override) so GUI/Electron Antigravity sessions work even when `~/.cargo/bin` is not in launchd's `$PATH`. `anvil plugin status` verifies that the embedded hook binary exists and matches the active `anvil` executable.
- **Upgrading from per-repo `.agents/hooks.json`:** Remove any legacy `.agents/hooks.json` in repositories once the global plugin is installed so `PreToolUse` and `Stop` hooks do not run twice (`anvil doctor` flags legacy `.agents/hooks.json` with a `legacy_hooks_config` warning).
- **Terminal dry-run & fast check:** Run `anvil hook explain --cmd "..."` or `--path "..."` to test `PreToolUse` guardrails without piping hook stdin JSON, and `anvil verify --fast` to run the `<200ms` single-pass policy/AST lint directly without Cargo or `.anvil/` writes.
- **Native Antigravity hook responses:**
  - `PreToolUse` (`run_command`): **Anvil Git Guard** → inline `force_ask`.
  - `PreToolUse` (edit/write in `anvil.json`/`.anvil/` repos): **Anvil Governance Guard** → inline `force_ask` (`governance_paths`); **Anvil Markdown Guard**, **Anvil Lease Guard**, and **Anvil Path Guard** → immediate `deny`.
  - `Stop` (`NO_TOOL_CALL`): **Anvil Stop Check** → `continue` with file/line remediation when `lint_diff_fast` finds violations (such as `[no-lint-suppressions]` for `#[allow(...)]` or `[anti-tautology]`), or **Anvil Stop Verify** when `stop_hook.mode = "verify"`.
- Toggle the plugin on/off live in Antigravity Customizations (`customization://anvil`).
- Pass `anvil plugin install --with-mcp` only if you want global stdio MCP tools attached (writes `mcp_config.json` for the read-write server; every tool accepts an optional per-call `"workspace"` directory override, validated against symlinks and non-directories).

---

## 2. Progressive Repo Opt-In (`anvil init`)

Run `anvil init` inside any repository when you want repo-tracked policy rules and `Stop` checks:

```bash
cd /path/to/existing-repo
anvil init            # creates starter anvil.json, appends .anvil/ to .gitignore, installs pre/post-commit hooks
anvil doctor          # validates anvil.json (passes cleanly without requiring .agents/ boilerplate)
```

Optional flags:
- `--no-hooks`: skip Git hook installation.
- `--pre-push`: also install the `HEAD`-verified `pre-push` gate.
- `--scaffold-agents`: also scaffold legacy per-repo `AGENTS.md`, `CLAUDE.md` symlink, `.agents/rules/standards.md`, the 3 `CORE_SKILLS`, and `.agents/mcp_config.json` (does not create `.agents/hooks.json`, which lives in the global plugin).

---

## 3. Opt-In Supervision Mode (Worktrees, Tasks, MCP & `anvil ui`)

When running multiple agents concurrently or supervising unattended tasks, `anvil` provides a shared local control plane in `.anvil/` (`state.db` SQLite WAL + `events.jsonl` + `worktrees/` + `leases/` + `verify/`):

| Tab | What You Supervise | Operator Actions |
| --- | --- | --- |
| **Global** | Live status header (`verifying`, `reviewing`, `refining`, `garden audit`) and **`[T]` Automation & Inactive Feature Toggles** (`anvil.json`, `REVIEW.md`, `.anvil/worker.json`, `.git/hooks/`, `.agents/mcp_config.json`, plugin MCP). | `1-5`/`Tab` tabs · `T` feature toggles · `v` run checks · `A` approve · `R` request changes · `I` init repo · `r` refresh · `?` help |
| **`1 Tasks`** | Task queue (`YOUR TURN` / `AI WORKING`), `Next Step` verdict (`READY TO APPROVE`, `NEEDS REVIEW`, `BLOCKED`, `APPROVED`), latest note, and recent activity. | `n` new · `e` edit tier/paths · `y` claim/sweep · `p` AST `ctx pack` · `s` status · `m` mode · `w` open workspace |
| **`2 Workspaces`** | Isolated `.anvil/worktrees/<task_id>` checkouts, dirty files, live `OUTSIDE ALLOWED FILES` lease alerts, Git hooks status, and Git Safety unlock token status. | `X` remove workspace · `P` prune stale · `h` Git hooks manager · `o` unlock Git safety for 2m (`ANVIL_GIT_OVERRIDE_TOKEN`) |
| **`3 Checks`** | Structured check suite (`Compile`, `Linter`, `Tests`, `Test quality`), active verify profile, `stop_hook` mode, `HEAD`-stamped verdict, and diagnostics. | `v` run checks async · `p` cycle profile (`quick`/`standard`/`release`) · `O` verify options · `H` cycle `stop_hook` mode |
| **`4 Review`** | Open review findings (`title`, `guideline_ref`, inline `-`/`+` diff, context), `Walkthrough` summary/Mermaid (`L`), and `Insights & Learnings` (`i`). | `g` run/pack code review · `F` refine loop · `N` open finding · `a` apply fix · `x` fixed · `W` ignore · `c` comment · `l` mute · `C` compact · `f`/`t` filters · `L` summary · `i` insights (`a` add / `d` remove learning) |
| **`5 Ship & PR`** | Pre-Ship Checklist (`Repo setup`, `Tests & lint`, `Review issues`, `File scope`, `Garden audit`), and `anvil pr-bundle` preview. | `g` toggle `doctor --garden` · `p` toggle PR `--with-walkthrough` · `e` export `.anvil/pr-bundle-latest.md` + copy · `A` approve · `r` refresh |

### Mechanical Guardrails (Beyond Prompts)

- **Destructive-Git guard (`PreToolUse` + `anvil git-guard`):** Inspects shell commands (chained `&&`/`||`/`;`/`|`, `cd`, `-C`, `GIT_*` env overrides, `sh -c`, `$(...)`, and recursive Git aliases). Inside Antigravity, `PreToolUse` triggers inline `force_ask`; in CLI proxy mode, `anvil git-override --ttl-secs 120` mints a `0600` override token.
- **Non-destructive Git hooks (`anvil hooks install`):** Marker-fenced `pre-commit` (worktree lease + `markdown_guard` audit), `post-commit` (activity log), and optional `--pre-push` (`HEAD` verification gate), using bounded file reads.
- **Read-only / Reviewer MCP (`--read-only` / `--reviewer`):** Physically omits mutating tools (13 read-only / 17 reviewer / 29 read-write) with validated per-call `workspace` overrides.
- **Evidence-gated closing:** `anvil intent close` requires clean `HEAD` verification, zero open findings, and (`arch` tier) passing matching `formal`/`runtime` `verify_steps` unless `--force` is passed.
- **Session HUD & telemetry:** `anvil statusline` consumes Antigravity session JSON (`workspacePaths` / `cwd` / `workspace_root`) on stdin; `anvil stats` reports verify counts and 30-day Git revert/churn/net-LOC health.
