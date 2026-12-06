use std::fs;
use std::path::{Path, PathBuf};

use anvil_git::hooks_install;
use anvil_intent::{read_bounded_file, reject_if_symlink, write_atomic};
use serde::{Deserialize, Serialize};

use crate::doctor::{DoctorReport, doctor_check};
use crate::error::Result;

/// Summary of files created, Git hooks installed, and health checks run by `anvil init`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitReport {
    pub created: Vec<String>,
    pub skipped: Vec<String>,
    #[serde(default)]
    pub hooks_installed: Vec<String>,
    #[serde(default)]
    pub doctor: Option<DoctorReport>,
}

/// Options controlling `anvil init` scaffolding, Git hook installation, and health checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitOptions {
    pub force: bool,
    pub install_hooks: bool,
    pub pre_push: bool,
    pub anvil_bin: Option<PathBuf>,
}

impl Default for InitOptions {
    fn default() -> Self {
        Self {
            force: false,
            install_hooks: true,
            pre_push: false,
            anvil_bin: None,
        }
    }
}

const STARTER_AGENTS_MD: &str = "\
# Workspace Agent Constitution

- State only verified facts observed in current files, tool outputs, and `HEAD`.
- Perform non-trivial edits inside an isolated `.anvil/worktrees/<task_id>` lease.
- Never run destructive Git operations (`reset`, `stash`, `clean`, `commit --amend`, force-push).
- Verify changes with `anvil verify` before closing tasks.
";

const STARTER_RULE_MD: &str = "\
---
trigger: glob
globs: \"**/*.rs, **/*.py, **/*.ts, **/*.tsx, Cargo.toml, pyproject.toml, package.json, tsconfig.json\"
description: \"Baseline engineering and verification standards.\"
---
# Engineering Standards

- Keep changes minimal, tested, and verified on current `HEAD`.
";

const STARTER_SKILL_MD: &str = "\
---
name: verify-branch
description: Run HEAD-stamped verification before closing or opening a PR.
---
# Verify Branch

1. Run `anvil.verify_run` against the active task worktree.
2. Resolve all open findings before running `anvil.intent_close` and `anvil.pr_bundle`.
";

const STARTER_REVIEW_SKILL_MD: &str = "\
---
name: code-review
description: Run AST-aware code review with walkthroughs, Mermaid diagrams, and patch-backed findings via anvil.
---
# Code Review

1. Call `anvil.review_pack` for the active task or branch to collect enclosing AST, blast radius, verify status, and learnings.
2. Skip compiler, typecheck, linter, formatting, or AST-lint issues already checked by `anvil.verify_run`.
3. Emit structured JSON with layer-ordered walkthrough, `guideline_checks` (pass/fail/na per rule), Mermaid diagram (when multi-module control flow changed), and line-anchored findings (`title`, `guideline_ref`, `mechanism`, `suggested_patch`) via `anvil.review_ingest` or `anvil.finding_open`.
";

const STARTER_NO_COMMENTS_SKILL_MD: &str = "\
---
name: no-comments
description: Encode recurring review constraints in types, APIs, and anvil.json rules instead of inline comment rationales.
---
# No-Comments Rule

1. Do not add explanatory workaround comments or lint suppressions (`#[allow(...)]`, `eslint-disable`, `type: ignore`).
2. When a reviewer catches a recurring pattern, add a `structural_rules` entry or tighten `comment_guard` in `anvil.json` so `anvil verify` enforces it deterministically.
";

const STARTER_VERIFY_SKILL_MD: &str = "\
---
name: create-verification-skill
description: Add declarative runtime or benchmark verify_steps in anvil.json with local bindings in .anvil/worker.json.
---
# Create Verification Step

1. Declare the step name, `kind` (`runtime`, `property`, or `benchmark`), `profiles`, `artifact_paths`, and `trigger_paths` in repo-tracked `anvil.json`.
2. Bind executable commands only in untracked `.anvil/worker.json` under `verify_commands`, writing proof files to `$ANVIL_ARTIFACT_DIR`.
3. Re-run `anvil verify --profile release` to capture stamped artifacts and benchmark baselines.
";

const STARTER_FORMAL_VERIFY_SKILL_MD: &str = "\
---
name: create-formal-verification-skill
description: Model concurrent or algorithmic invariants in TLA+ or Lean and register release-tier formal verify_steps.
---
# Create Formal Verification Step

1. Write TLA+ specs for distributed state transitions or Lean proofs for critical algorithms where single runs miss interleavings.
2. Register `\"kind\": \"formal\"` and `\"profiles\": [\"release\"]` in `anvil.json` with `trigger_paths` scoping the modeled files.
";

const STARTER_STATECHART_SKILL_MD: &str = "\
---
name: statechart
description: Produce user-POV Mermaid stateDiagram-v2 statecharts alongside review walkthroughs and runtime evidence.
---
# User-POV Statechart

1. Map initial state, user actions, transitions, error/blocked states, and terminal states as seen by the user.
2. Emit `statechart_mermaid` (`stateDiagram-v2`) in review output so `anvil pr-bundle --with-walkthrough` pairs state behavior with stamped verification artifacts.
";

const STARTER_SKILLS: &[(&str, &str)] = &[
    (".agents/skills/verify-branch/SKILL.md", STARTER_SKILL_MD),
    (
        ".agents/skills/code-review/SKILL.md",
        STARTER_REVIEW_SKILL_MD,
    ),
    (
        ".agents/skills/no-comments/SKILL.md",
        STARTER_NO_COMMENTS_SKILL_MD,
    ),
    (
        ".agents/skills/create-verification-skill/SKILL.md",
        STARTER_VERIFY_SKILL_MD,
    ),
    (
        ".agents/skills/create-formal-verification-skill/SKILL.md",
        STARTER_FORMAL_VERIFY_SKILL_MD,
    ),
    (
        ".agents/skills/statechart/SKILL.md",
        STARTER_STATECHART_SKILL_MD,
    ),
];

const STARTER_MCP_JSON: &str = "\
{
  \"mcpServers\": {
    \"anvil\": {
      \"command\": \"anvil\",
      \"args\": [\"mcp\", \"--workspace\", \".\"]
    },
    \"anvil-reviewer\": {
      \"command\": \"anvil\",
      \"args\": [\"mcp\", \"--workspace\", \".\", \"--reviewer\"],
      \"disabled\": true
    },
    \"anvil-readonly\": {
      \"command\": \"anvil\",
      \"args\": [\"mcp\", \"--workspace\", \".\", \"--read-only\"],
      \"disabled\": true
    }
  }
}
";

/// Scaffolds Antigravity rules, skills, `AGENTS.md`, `CLAUDE.md` symlink, `mcp_config.json`,
/// installs non-destructive Git hooks when inside a Git repository, and runs `doctor_check`.
pub fn init_workspace(workspace_root: impl AsRef<Path>, force: bool) -> Result<InitReport> {
    init_workspace_with_options(
        workspace_root,
        InitOptions {
            force,
            ..Default::default()
        },
    )
}

/// Scaffolds Antigravity rules, skills, `AGENTS.md`, `CLAUDE.md`, `mcp_config.json`,
/// optionally installs Git hooks, and runs `doctor_check`.
pub fn init_workspace_with_options(
    workspace_root: impl AsRef<Path>,
    options: InitOptions,
) -> Result<InitReport> {
    let root = workspace_root.as_ref();
    let force = options.force;
    let mut created = Vec::new();
    let mut skipped = Vec::new();

    write_scaffold(
        root,
        "AGENTS.md",
        STARTER_AGENTS_MD,
        force,
        &mut created,
        &mut skipped,
    )?;
    write_scaffold(
        root,
        ".agents/rules/standards.md",
        STARTER_RULE_MD,
        force,
        &mut created,
        &mut skipped,
    )?;
    for (rel, body) in STARTER_SKILLS {
        write_scaffold(root, rel, body, force, &mut created, &mut skipped)?;
    }
    write_scaffold(
        root,
        ".agents/mcp_config.json",
        STARTER_MCP_JSON,
        force,
        &mut created,
        &mut skipped,
    )?;

    let claude_path = root.join("CLAUDE.md");
    if claude_path.symlink_metadata().is_err() || force {
        if claude_path.symlink_metadata().is_ok() {
            let _ = fs::remove_file(&claude_path);
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("AGENTS.md", &claude_path)?;
        #[cfg(not(unix))]
        fs::write(&claude_path, STARTER_AGENTS_MD)?;
        created.push("CLAUDE.md".to_string());
    } else {
        skipped.push("CLAUDE.md".to_string());
    }

    let gitignore_path = root.join(".gitignore");
    let gi = read_bounded_file(&gitignore_path, 256 * 1024, ".gitignore")?.unwrap_or_default();
    if !gi.lines().any(|l| matches!(l.trim(), ".anvil" | ".anvil/")) {
        let mut next = gi;
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(".anvil/\n");
        write_atomic(&gitignore_path, next.as_bytes(), false)?;
        created.push(".gitignore".to_string());
    } else {
        skipped.push(".gitignore".to_string());
    }

    let hooks_installed = if options.install_hooks && root.join(".git").exists() {
        hooks_install(root, options.anvil_bin.as_deref(), options.pre_push)?
    } else {
        Vec::new()
    };

    let doctor = Some(doctor_check(root)?);

    Ok(InitReport {
        created,
        skipped,
        hooks_installed,
        doctor,
    })
}

fn write_scaffold(
    root: &Path,
    rel: &str,
    content: &str,
    force: bool,
    created: &mut Vec<String>,
    skipped: &mut Vec<String>,
) -> Result<()> {
    let target = root.join(rel);
    if let Some(parent) = target.parent()
        && parent != root
    {
        let mut cursor = root.to_path_buf();
        if let Ok(rel_parent) = parent.strip_prefix(root) {
            for comp in rel_parent.components() {
                cursor.push(comp);
                reject_if_symlink(&cursor, &cursor.display().to_string())?;
            }
        }
        fs::create_dir_all(parent)?;
    }
    if reject_if_symlink(&target, rel)?.is_some() && !force {
        skipped.push(rel.to_string());
        return Ok(());
    }
    write_atomic(&target, content.as_bytes(), false)?;
    created.push(rel.to_string());
    Ok(())
}
