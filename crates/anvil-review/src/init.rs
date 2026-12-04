use std::fs;
use std::path::{Path, PathBuf};

use anvil_git::hooks_install;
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
3. Emit structured JSON with layer-ordered walkthrough, Mermaid diagram (when multi-module control flow changed), and line-anchored findings via `anvil.review_ingest` or `anvil.finding_open`.
";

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
    write_scaffold(
        root,
        ".agents/skills/verify-branch/SKILL.md",
        STARTER_SKILL_MD,
        force,
        &mut created,
        &mut skipped,
    )?;
    write_scaffold(
        root,
        ".agents/skills/code-review/SKILL.md",
        STARTER_REVIEW_SKILL_MD,
        force,
        &mut created,
        &mut skipped,
    )?;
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
    let gi = if gitignore_path.exists() {
        fs::read_to_string(&gitignore_path)?
    } else {
        String::new()
    };
    if !gi.lines().any(|l| matches!(l.trim(), ".anvil" | ".anvil/")) {
        let mut next = gi;
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(".anvil/\n");
        fs::write(&gitignore_path, next)?;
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
    if target.exists() && !force {
        skipped.push(rel.to_string());
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&target, content)?;
    created.push(rel.to_string());
    Ok(())
}
