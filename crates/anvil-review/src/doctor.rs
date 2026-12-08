use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anvil_git::{git_ls_files, worktree_list};
use anvil_intent::{
    GlobMatcher, IntentStore, RepoPolicy, TaskStatus, load_repo_policy, read_bounded_file,
    reject_if_symlink,
};
use anvil_verify::{PolicyViolationKind, lint_policy_in_diff};
use serde::{Deserialize, Serialize};

use crate::error::Result;

const MAX_RULE_BYTES: usize = 24_000;
const MAX_CONFIG_FILE_BYTES: usize = 64_000;
const MAX_AGENTS_TOKENS: usize = 4_000;
const MAX_ALWAYS_ON_BUDGET_TOKENS: usize = 20_000;

/// Severity of a repository hygiene issue detected by `anvil doctor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueLevel {
    Error,
    Warning,
}

/// Single diagnostic issue from `anvil doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorIssue {
    pub level: IssueLevel,
    pub check: String,
    pub path: String,
    pub message: String,
}

/// Options controlling `anvil doctor` audits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DoctorOptions {
    pub garden: bool,
}

/// Policy or structural workaround surfaced during `anvil doctor --garden`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GardenViolation {
    pub rule_id: String,
    pub kind: String,
    pub file: String,
    pub line: usize,
    pub detail: String,
    pub remediation: String,
}

/// Deep codebase gardening report enabled by `anvil doctor --garden`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GardenAudit {
    pub policy_violations: Vec<GardenViolation>,
    pub uncovered_source_files: Vec<String>,
    pub unwired_verify_steps: Vec<String>,
    pub stale_worktrees: Vec<String>,
}

/// Structured hygiene report returned by `anvil doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks_passed: usize,
    pub errors: Vec<DoctorIssue>,
    pub warnings: Vec<DoctorIssue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub garden: Option<GardenAudit>,
}

fn push_issue(
    dst: &mut Vec<DoctorIssue>,
    level: IssueLevel,
    check: &str,
    path: impl Into<String>,
    message: impl Into<String>,
) {
    dst.push(DoctorIssue {
        level,
        check: check.to_string(),
        path: path.into(),
        message: message.into(),
    });
}

/// Audits Antigravity integration files, rules, skills, symlinks, and repo hygiene.
pub fn doctor_check(workspace_root: impl AsRef<Path>) -> Result<DoctorReport> {
    doctor_check_with_options(workspace_root, DoctorOptions::default())
}

/// Audits Antigravity integration files, `anvil.json` policy/feature maps, and optional `--garden` hygiene.
pub fn doctor_check_with_options(
    workspace_root: impl AsRef<Path>,
    options: DoctorOptions,
) -> Result<DoctorReport> {
    let root = workspace_root.as_ref();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut checks_passed = 0usize;
    let mut always_on_tokens = 0usize;

    let has_policy = root.join("anvil.json").symlink_metadata().is_ok();
    reject_if_symlink(&root.join(".agents"), ".agents directory")?;
    let has_agents_scaffold = root.join("AGENTS.md").symlink_metadata().is_ok()
        || [
            ".agents/rules",
            ".agents/skills",
            ".agents/mcp_config.json",
            ".agents/workflows",
        ]
        .iter()
        .any(|p| root.join(p).symlink_metadata().is_ok());

    if has_agents_scaffold {
        check_agents_and_claude(
            root,
            &mut errors,
            &mut warnings,
            &mut checks_passed,
            &mut always_on_tokens,
        )?;
        check_rules_and_skills(
            root,
            &mut errors,
            &mut warnings,
            &mut checks_passed,
            &mut always_on_tokens,
        )?;
        check_workspace_configs(root, &mut errors, &mut warnings, &mut checks_passed)?;
    } else {
        if !has_policy {
            push_issue(
                &mut errors,
                IssueLevel::Error,
                "repo_init",
                "anvil.json",
                "Repository is not initialized for anvil; run `anvil init` to add anvil.json (or `anvil init --scaffold-agents` for per-repo .agents/ files)",
            );
        }
        check_local_state(root, &mut errors, &mut warnings, &mut checks_passed)?;
    }

    let workspace_files = collect_workspace_files(root);
    let loaded_policy = check_repo_policy(
        root,
        &workspace_files,
        &mut errors,
        &mut warnings,
        &mut checks_passed,
    )?;

    let garden = if options.garden {
        let audit = run_garden_audit(
            root,
            loaded_policy.as_ref(),
            &workspace_files,
            &mut warnings,
        )?;
        if audit.policy_violations.is_empty()
            && audit.uncovered_source_files.is_empty()
            && audit.unwired_verify_steps.is_empty()
            && audit.stale_worktrees.is_empty()
        {
            checks_passed += 1;
        }
        Some(audit)
    } else {
        None
    };

    Ok(DoctorReport {
        ok: errors.is_empty() && warnings.is_empty(),
        checks_passed,
        errors,
        warnings,
        garden,
    })
}

fn read_rule_bounded(path: &Path, label: &str) -> Result<std::result::Result<Option<String>, u64>> {
    let Some(meta) = reject_if_symlink(path, label)? else {
        return Ok(Ok(None));
    };
    if !meta.is_file() {
        return Ok(Ok(None));
    }
    if meta.len() > MAX_RULE_BYTES as u64 {
        return Ok(Err(meta.len()));
    }
    Ok(Ok(read_bounded_file(path, MAX_RULE_BYTES, label)?))
}

fn check_agents_and_claude(
    root: &Path,
    errors: &mut Vec<DoctorIssue>,
    warnings: &mut Vec<DoctorIssue>,
    checks_passed: &mut usize,
    always_on_tokens: &mut usize,
) -> Result<()> {
    let agents_path = root.join("AGENTS.md");
    match read_rule_bounded(&agents_path, "AGENTS.md")? {
        Ok(None) => push_issue(
            errors,
            IssueLevel::Error,
            "agents_md",
            "AGENTS.md",
            "Missing root AGENTS.md",
        ),
        Err(bytes) => {
            *always_on_tokens += (bytes as usize).div_ceil(4);
            push_issue(
                errors,
                IssueLevel::Error,
                "agents_md_size",
                "AGENTS.md",
                format!("AGENTS.md exceeds 24,000 byte limit ({bytes} bytes)"),
            );
        }
        Ok(Some(content)) => {
            let est_tokens = content.len().div_ceil(4);
            *always_on_tokens += est_tokens;
            if content.trim_start().starts_with("---") {
                push_issue(
                    errors,
                    IssueLevel::Error,
                    "agents_md_frontmatter",
                    "AGENTS.md",
                    "AGENTS.md must be plain Markdown without YAML frontmatter",
                );
            } else if est_tokens > MAX_AGENTS_TOKENS {
                push_issue(
                    warnings,
                    IssueLevel::Warning,
                    "agents_md_budget",
                    "AGENTS.md",
                    format!("AGENTS.md is large (~{est_tokens} tokens); keep concise"),
                );
            } else {
                *checks_passed += 1;
            }
        }
    }

    let claude_path = root.join("CLAUDE.md");
    match fs::symlink_metadata(&claude_path) {
        Ok(meta) if !meta.file_type().is_symlink() => push_issue(
            errors,
            IssueLevel::Error,
            "claude_symlink",
            "CLAUDE.md",
            "CLAUDE.md must be a symlink pointing to AGENTS.md",
        ),
        Ok(_) => {
            let target = fs::read_link(&claude_path)?;
            let resolved = if target.is_absolute() {
                target.clone()
            } else {
                root.join(&target)
            };
            match (fs::canonicalize(&resolved), fs::canonicalize(&agents_path)) {
                (Ok(a), Ok(b)) if a == b => *checks_passed += 1,
                _ => push_issue(
                    errors,
                    IssueLevel::Error,
                    "claude_symlink",
                    "CLAUDE.md",
                    format!(
                        "CLAUDE.md symlink target `{}` does not resolve to AGENTS.md",
                        target.display()
                    ),
                ),
            }
        }
        Err(_) => push_issue(
            errors,
            IssueLevel::Error,
            "claude_symlink",
            "CLAUDE.md",
            "Missing CLAUDE.md symlink to AGENTS.md",
        ),
    }
    Ok(())
}

fn check_rules_and_skills(
    root: &Path,
    errors: &mut Vec<DoctorIssue>,
    warnings: &mut Vec<DoctorIssue>,
    checks_passed: &mut usize,
    always_on_tokens: &mut usize,
) -> Result<()> {
    if root.join(".agents/workflows").exists() {
        push_issue(
            errors,
            IssueLevel::Error,
            "deprecated_workflows",
            ".agents/workflows",
            "Deprecated .agents/workflows/ directory found; use .agents/skills/*/SKILL.md instead",
        );
    } else {
        *checks_passed += 1;
    }

    let rules_dir = root.join(".agents/rules");
    reject_if_symlink(&rules_dir, ".agents/rules directory")?;
    if !rules_dir.is_dir() {
        push_issue(
            errors,
            IssueLevel::Error,
            "rules_dir",
            ".agents/rules",
            "Missing .agents/rules directory",
        );
    } else {
        let mut rule_count = 0usize;
        for entry in fs::read_dir(&rules_dir)? {
            let entry = entry?;
            let path = entry.path();
            let rel = format!(".agents/rules/{}", entry.file_name().to_string_lossy());
            if path.is_dir() {
                push_issue(
                    errors,
                    IssueLevel::Error,
                    "rules_flat",
                    rel,
                    ".agents/rules/ must be a flat directory with no subfolders",
                );
                continue;
            }
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            rule_count += 1;
            let content = match read_rule_bounded(&path, &rel)? {
                Ok(Some(c)) => c,
                Ok(None) => continue,
                Err(bytes) => {
                    push_issue(
                        errors,
                        IssueLevel::Error,
                        "rule_size",
                        rel,
                        format!("Rule exceeds 24,000 bytes ({bytes} bytes)"),
                    );
                    continue;
                }
            };
            match parse_frontmatter(&content) {
                Ok(Some(fm)) => {
                    let trigger = fm.get("trigger").map(String::as_str).unwrap_or("");
                    if trigger.is_empty() || !is_snake_case(trigger) {
                        push_issue(
                            errors,
                            IssueLevel::Error,
                            "rule_trigger",
                            rel,
                            "Rule frontmatter missing valid snake_case `trigger`",
                        );
                    } else if !matches!(trigger, "always_on" | "glob" | "model_decision" | "manual")
                    {
                        push_issue(
                            warnings,
                            IssueLevel::Warning,
                            "rule_trigger",
                            rel,
                            format!("Unrecognized rule trigger `{trigger}`"),
                        );
                    } else {
                        if trigger == "always_on" {
                            *always_on_tokens += content.len().div_ceil(4);
                        }
                        if trigger == "glob"
                            && fm.get("globs").map(|s| s.trim().is_empty()).unwrap_or(true)
                        {
                            push_issue(
                                errors,
                                IssueLevel::Error,
                                "rule_globs",
                                rel,
                                "Rule with `trigger: glob` must declare `globs`",
                            );
                        } else {
                            *checks_passed += 1;
                        }
                    }
                }
                Ok(None) => push_issue(
                    errors,
                    IssueLevel::Error,
                    "rule_frontmatter",
                    rel,
                    "Rule file missing YAML frontmatter",
                ),
                Err(msg) => push_issue(
                    errors,
                    IssueLevel::Error,
                    "rule_frontmatter",
                    rel,
                    format!("Invalid YAML frontmatter: {msg}"),
                ),
            }
        }
        if rule_count == 0 {
            push_issue(
                warnings,
                IssueLevel::Warning,
                "rules_empty",
                ".agents/rules",
                "No .md rules found in .agents/rules/",
            );
        }
    }

    if *always_on_tokens > MAX_ALWAYS_ON_BUDGET_TOKENS {
        push_issue(
            warnings,
            IssueLevel::Warning,
            "rules_budget",
            "AGENTS.md",
            format!(
                "Always-on rules estimated at {} tokens (limit {MAX_ALWAYS_ON_BUDGET_TOKENS})",
                *always_on_tokens
            ),
        );
    } else {
        *checks_passed += 1;
    }

    let skills_dir = root.join(".agents/skills");
    reject_if_symlink(&skills_dir, ".agents/skills directory")?;
    if !skills_dir.is_dir() {
        push_issue(
            warnings,
            IssueLevel::Warning,
            "skills_dir",
            ".agents/skills",
            "Missing .agents/skills directory",
        );
    } else {
        let mut skill_count = 0usize;
        for entry in fs::read_dir(&skills_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let skill_md = path.join("SKILL.md");
            let rel = format!(
                ".agents/skills/{}/SKILL.md",
                entry.file_name().to_string_lossy()
            );
            let Some(content) = read_bounded_file(&skill_md, MAX_CONFIG_FILE_BYTES, &rel)? else {
                push_issue(
                    errors,
                    IssueLevel::Error,
                    "skill_file",
                    rel,
                    "Skill folder missing SKILL.md",
                );
                continue;
            };
            skill_count += 1;
            match parse_frontmatter(&content) {
                Ok(Some(fm))
                    if !fm.get("name").map(|s| s.trim()).unwrap_or("").is_empty()
                        && !fm
                            .get("description")
                            .map(|s| s.trim())
                            .unwrap_or("")
                            .is_empty() =>
                {
                    *checks_passed += 1;
                }
                Ok(Some(_)) => push_issue(
                    errors,
                    IssueLevel::Error,
                    "skill_frontmatter",
                    rel,
                    "SKILL.md frontmatter must include non-empty `name` and `description`",
                ),
                _ => push_issue(
                    errors,
                    IssueLevel::Error,
                    "skill_frontmatter",
                    rel,
                    "SKILL.md missing valid YAML frontmatter",
                ),
            }
        }
        if skill_count == 0 {
            push_issue(
                warnings,
                IssueLevel::Warning,
                "skills_empty",
                ".agents/skills",
                "No skills registered under .agents/skills/",
            );
        }
    }
    Ok(())
}

fn check_workspace_configs(
    root: &Path,
    errors: &mut Vec<DoctorIssue>,
    warnings: &mut Vec<DoctorIssue>,
    checks_passed: &mut usize,
) -> Result<()> {
    let mcp_path = root.join(".agents/mcp_config.json");
    let Some(raw) = read_bounded_file(&mcp_path, MAX_CONFIG_FILE_BYTES, ".agents/mcp_config.json")?
    else {
        push_issue(
            errors,
            IssueLevel::Error,
            "mcp_config",
            ".agents/mcp_config.json",
            "Missing .agents/mcp_config.json",
        );
        return check_local_state(root, errors, warnings, checks_passed);
    };
    if contains_env_placeholder(&raw) {
        push_issue(
            errors,
            IssueLevel::Error,
            "mcp_env_interpolation",
            ".agents/mcp_config.json",
            "Workspace mcp_config.json must not contain `${VAR}` placeholders (not expanded by Antigravity)",
        );
    } else {
        match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(val) if val.get("mcpServers").and_then(|v| v.as_object()).is_some() => {
                *checks_passed += 1;
            }
            Ok(_) => push_issue(
                errors,
                IssueLevel::Error,
                "mcp_config_schema",
                ".agents/mcp_config.json",
                "mcp_config.json missing top-level `mcpServers` object",
            ),
            Err(e) => push_issue(
                errors,
                IssueLevel::Error,
                "mcp_config_json",
                ".agents/mcp_config.json",
                format!("Invalid JSON in mcp_config.json: {e}"),
            ),
        }
    }
    check_local_state(root, errors, warnings, checks_passed)
}

fn check_local_state(
    root: &Path,
    errors: &mut Vec<DoctorIssue>,
    warnings: &mut Vec<DoctorIssue>,
    checks_passed: &mut usize,
) -> Result<()> {
    check_rotting_plans(root, warnings, checks_passed);

    if root.join(".anvil/state.db").exists() {
        match IntentStore::open_readonly(root).and_then(|s| s.quick_check()) {
            Ok(()) => *checks_passed += 1,
            Err(e) => push_issue(
                errors,
                IssueLevel::Error,
                "intent_db",
                ".anvil/state.db",
                format!("Failed .anvil/state.db integrity check: {e}"),
            ),
        }
    }
    if root.join("REVIEW.md").exists() {
        match crate::config::load_review_config(root) {
            Ok(_) => *checks_passed += 1,
            Err(e) => push_issue(
                errors,
                IssueLevel::Error,
                "review_config",
                "REVIEW.md",
                format!("Invalid REVIEW.md configuration: {e}"),
            ),
        }
    }
    if root.join(".anvil/worker.json").exists() {
        match crate::config::load_worker_config(root) {
            Ok(_) => *checks_passed += 1,
            Err(e) => push_issue(
                errors,
                IssueLevel::Error,
                "worker_config",
                ".anvil/worker.json",
                format!("Invalid .anvil/worker.json configuration: {e}"),
            ),
        }
    }
    if root.join(".anvil/review.json").exists() {
        push_issue(
            warnings,
            IssueLevel::Warning,
            "legacy_review_config",
            ".anvil/review.json",
            "Legacy .anvil/review.json is deprecated and ignored; move settings into REVIEW.md frontmatter and delete .anvil/review.json",
        );
    }
    if root.join(".agents/hooks.json").symlink_metadata().is_ok() {
        push_issue(
            warnings,
            IssueLevel::Warning,
            "legacy_hooks_config",
            ".agents/hooks.json",
            "Legacy .agents/hooks.json found; delete it and use the global plugin (`anvil plugin install`) so PreToolUse and Stop hooks do not fire twice",
        );
    }
    Ok(())
}

fn check_repo_policy(
    root: &Path,
    workspace_files: &[String],
    errors: &mut Vec<DoctorIssue>,
    warnings: &mut Vec<DoctorIssue>,
    checks_passed: &mut usize,
) -> Result<Option<RepoPolicy>> {
    if !root.join("anvil.json").exists() {
        return Ok(None);
    }
    match load_repo_policy(root) {
        Ok(Some(policy)) => {
            *checks_passed += 1;
            if !policy.features.is_empty() {
                let mut all_features_valid = true;
                for (slug, feat) in &policy.features {
                    let matcher = GlobMatcher::compile(&feat.paths)?;
                    if !workspace_files.iter().any(|f| matcher.is_match(f)) {
                        all_features_valid = false;
                        push_issue(
                            warnings,
                            IssueLevel::Warning,
                            "feature_map_glob",
                            format!("anvil.json#features.{slug}"),
                            format!(
                                "Feature `{slug}` paths matched 0 workspace files (stale Feature Map entry)"
                            ),
                        );
                    }
                }
                if all_features_valid {
                    *checks_passed += 1;
                }
            }
            Ok(Some(policy))
        }
        Ok(None) => Ok(None),
        Err(e) => {
            push_issue(
                errors,
                IssueLevel::Error,
                "repo_policy",
                "anvil.json",
                format!("Invalid anvil.json policy: {e}"),
            );
            Ok(None)
        }
    }
}

fn run_garden_audit(
    root: &Path,
    policy: Option<&anvil_intent::RepoPolicy>,
    workspace_files: &[String],
    warnings: &mut Vec<DoctorIssue>,
) -> Result<GardenAudit> {
    let mut audit = GardenAudit::default();

    if let Some(pol) = policy {
        let violations = lint_policy_in_diff(root, root, pol, None, None, true)?;
        for v in violations {
            let kind = match v.kind {
                PolicyViolationKind::LintSuppression => "lint_suppression",
                PolicyViolationKind::SkippedTest => "skipped_test",
                PolicyViolationKind::ForbiddenImport => "forbidden_import",
                PolicyViolationKind::ForbiddenPattern => "forbidden_pattern",
                PolicyViolationKind::InlineComment => "inline_comment",
                PolicyViolationKind::UnsolicitedMarkdown => "unsolicited_markdown",
            };
            push_issue(
                warnings,
                IssueLevel::Warning,
                "garden_policy",
                format!("{}:{}", v.file, v.line),
                format!("[{}] {}", v.rule_id, v.detail),
            );
            audit.policy_violations.push(GardenViolation {
                rule_id: v.rule_id,
                kind: kind.to_string(),
                file: v.file,
                line: v.line,
                detail: v.detail,
                remediation: v.remediation,
            });
        }
    }

    if let Some(pol) = policy {
        if !pol.features.is_empty() {
            let mut all_globs = Vec::new();
            for feat in pol.features.values() {
                all_globs.extend(feat.paths.iter().cloned());
            }
            let covered = GlobMatcher::compile(&all_globs)?;
            for file in workspace_files {
                let is_source = (file.starts_with("src/") || file.contains("/src/"))
                    && (file.ends_with(".rs")
                        || file.ends_with(".ts")
                        || file.ends_with(".tsx")
                        || file.ends_with(".py")
                        || file.ends_with(".js"));
                if is_source && !covered.is_match(file) {
                    audit.uncovered_source_files.push(file.clone());
                }
            }
            if !audit.uncovered_source_files.is_empty() {
                push_issue(
                    warnings,
                    IssueLevel::Warning,
                    "garden_feature_coverage",
                    "anvil.json#features",
                    format!(
                        "{} source file(s) are not mapped under any Feature Map entry (first: {})",
                        audit.uncovered_source_files.len(),
                        audit.uncovered_source_files[0]
                    ),
                );
            }
        }

        if !pol.verify_steps.is_empty()
            && let Ok(worker_cfg) = crate::config::load_worker_config(root)
        {
            for step in &pol.verify_steps {
                if !worker_cfg.verify_commands.contains_key(&step.name) {
                    audit.unwired_verify_steps.push(step.name.clone());
                    push_issue(
                        warnings,
                        IssueLevel::Warning,
                        "garden_unwired_verify_step",
                        ".anvil/worker.json",
                        format!(
                            "Declarative verify_step `{}` in anvil.json has no local binding in .anvil/worker.json",
                            step.name
                        ),
                    );
                }
            }
        }
    }

    if root.join(".git").exists()
        && let Ok(leases) = worktree_list(root)
    {
        let store = if root.join(".anvil/state.db").exists() {
            IntentStore::open_readonly(root).ok()
        } else {
            None
        };
        for wt in leases {
            let stale = match store.as_ref().and_then(|s| s.get_task(&wt.task_id).ok()) {
                Some(task) => matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled),
                None => store.is_some(),
            };
            if stale {
                audit.stale_worktrees.push(wt.task_id.clone());
                push_issue(
                    warnings,
                    IssueLevel::Warning,
                    "garden_stale_worktree",
                    wt.worktree_path.display().to_string(),
                    format!(
                        "Worktree `{}` belongs to a closed/missing task; prune with `anvil worktree close`",
                        wt.task_id
                    ),
                );
            }
        }
    }

    Ok(audit)
}

fn collect_workspace_files(root: &Path) -> Vec<String> {
    if let Ok(tracked) = git_ls_files(root, false) {
        let mut set: BTreeSet<String> = tracked
            .into_iter()
            .filter(|rel| !rel.starts_with(".anvil/") && !rel.starts_with("target/"))
            .collect();
        if let Ok(untracked) = git_ls_files(root, true) {
            for rel in untracked {
                if !rel.starts_with(".anvil/") && !rel.starts_with("target/") {
                    set.insert(rel);
                }
            }
        }
        return set.into_iter().collect();
    }
    let mut files = Vec::new();
    walk_workspace_files(root, root, &mut files);
    files.sort();
    files
}

fn walk_workspace_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if matches!(name.to_str(), Some(".git" | ".anvil" | "target")) {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            walk_workspace_files(root, &path, out);
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push(rel);
        }
    }
}

fn check_rotting_plans(root: &Path, warnings: &mut Vec<DoctorIssue>, checks_passed: &mut usize) {
    let mut found = false;
    for candidate in [
        "PLAN.md",
        "TODO_PLAN.md",
        "IMPLEMENTATION_PLAN.md",
        ".agents/plans",
    ] {
        if root.join(candidate).exists() {
            found = true;
            push_issue(
                warnings,
                IssueLevel::Warning,
                "rotting_plans",
                candidate,
                "Temporary plan artifact found in repository; keep living docs in docs/architecture/",
            );
        }
    }
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".plan.md") {
                found = true;
                push_issue(
                    warnings,
                    IssueLevel::Warning,
                    "rotting_plans",
                    name,
                    "Rotting *.plan.md file found in repository root",
                );
            }
        }
    }
    if !found {
        *checks_passed += 1;
    }
}

fn is_snake_case(s: &str) -> bool {
    !s.is_empty()
        && s.split('_')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase()))
}

fn contains_env_placeholder(s: &str) -> bool {
    let mut rest = s;
    while let Some(idx) = rest.find("${") {
        let after = &rest[idx + 2..];
        if let Some(end) = after.find('}') {
            let name = &after[..end];
            let mut bytes = name.bytes();
            if bytes
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return true;
            }
        }
        rest = &rest[idx + 2..];
    }
    false
}

fn parse_frontmatter(
    content: &str,
) -> std::result::Result<Option<BTreeMap<String, String>>, String> {
    let Some((fm, _)) = crate::config::split_frontmatter(content)? else {
        return Ok(None);
    };
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    let mut last_key: Option<String> = None;
    for raw_line in fm.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            if let Some(ref key) = last_key {
                let entry = map.entry(key.clone()).or_default();
                if !entry.is_empty() {
                    entry.push(' ');
                }
                entry.push_str(trimmed.strip_prefix("- ").unwrap_or(trimmed).trim());
                continue;
            }
            return Err("unexpected indented line in YAML frontmatter".to_string());
        }
        let (key, raw_val) = crate::config::parse_yaml_kv_line(line)?;
        map.insert(
            key.to_string(),
            crate::config::unquote_yaml_scalar(raw_val)?,
        );
        last_key = Some(key.to_string());
    }
    Ok(Some(map))
}
