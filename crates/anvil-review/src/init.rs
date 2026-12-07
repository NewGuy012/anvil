use std::fs;
use std::path::{Path, PathBuf};

use anvil_git::hooks_install;
use anvil_intent::{read_bounded_file, reject_if_symlink, write_atomic, write_safe_under_root};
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
    pub scaffold_agents: bool,
    pub anvil_bin: Option<PathBuf>,
}

impl Default for InitOptions {
    fn default() -> Self {
        Self {
            force: false,
            install_hooks: true,
            pre_push: false,
            scaffold_agents: false,
            anvil_bin: None,
        }
    }
}

/// Shared minimal CLI-backed skills bundled by `anvil plugin install` and `anvil init --scaffold-agents`.
pub const CORE_SKILLS: &[(&str, &str)] = &[
    (
        "verify",
        "\
---
name: verify
description: Run HEAD-stamped build, lint, test, policy, and anti-tautology checks via anvil.
---
# Verify

1. Run `anvil verify` in the active repository.
2. Fix any compiler, lint, test, `anvil.json` policy, or AST anti-tautology failures until `clean_stamp` is `true`.
3. Report verified facts tied to the current `HEAD` SHA separately from inferences and unverified assumptions.
",
    ),
    (
        "code-review",
        "\
---
name: code-review
description: Run AST-aware local code review with walkthroughs, Mermaid diagrams, and actionable findings via anvil.
---
# Code Review

1. Run `anvil review pack` in the active repository to gather enclosing AST, blast radius, verify status, and learnings (or inspect `git diff` if uninitialized).
2. Skip compiler, lint, formatting, and policy checks already enforced by `anvil verify`.
3. Report concrete, line-anchored findings (severity, mechanism, suggested patch) and a concise layer-ordered walkthrough (with a Mermaid diagram when multi-module control flow changed).
",
    ),
    (
        "pr-bundle",
        "\
---
name: pr-bundle
description: Generate a transcript-free Outcome, Verification, and Risk PR summary via anvil.
---
# PR Bundle

1. Run `anvil verify --status-only` (or `anvil verify` if stale) to confirm `HEAD` is cleanly verified.
2. Run `anvil pr-bundle --with-walkthrough` and present the resulting Outcome, Verification, and Risk sections cleanly.
",
    ),
];

const STARTER_ANVIL_JSON: &str = r#"{
  "markdown_guard": {
    "enabled": true,
    "allow_new_globs": [
      "README.md",
      "REVIEW.md",
      "AGENTS.md",
      "docs/**"
    ],
    "governance_paths": [
      "AGENTS.md",
      "REVIEW.md",
      "anvil.json"
    ]
  },
  "comment_guard": {
    "forbid_suppressions": true,
    "forbid_skipped_tests": true
  },
  "stop_hook": {
    "mode": "policy",
    "profile": "quick",
    "max_retries": 2
  }
}
"#;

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

/// Initializes a repo with starter `anvil.json`, `.gitignore`, optional Git hooks, and runs `doctor_check`.
pub fn init_workspace(workspace_root: impl AsRef<Path>, force: bool) -> Result<InitReport> {
    init_workspace_with_options(
        workspace_root,
        InitOptions {
            force,
            ..Default::default()
        },
    )
}

/// Initializes a repo (`anvil.json` + `.gitignore` + optional Git hooks, plus `.agents/` when `scaffold_agents` is true).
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
        "anvil.json",
        STARTER_ANVIL_JSON,
        force,
        &mut created,
        &mut skipped,
    )?;

    if options.scaffold_agents {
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
        for (name, body) in CORE_SKILLS {
            let rel = format!(".agents/skills/{name}/SKILL.md");
            write_scaffold(root, &rel, body, force, &mut created, &mut skipped)?;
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
    if reject_if_symlink(&target, rel)?.is_some() && !force {
        skipped.push(rel.to_string());
        return Ok(());
    }
    write_safe_under_root(root, Path::new(rel), content.as_bytes(), false)?;
    created.push(rel.to_string());
    Ok(())
}
