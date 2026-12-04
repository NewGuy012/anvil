use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anvil_intent::IntentStore;
use serde::{Deserialize, Serialize};

use crate::error::Result;

const MAX_RULE_BYTES: usize = 24_000;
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

/// Structured hygiene report returned by `anvil doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks_passed: usize,
    pub errors: Vec<DoctorIssue>,
    pub warnings: Vec<DoctorIssue>,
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
    let root = workspace_root.as_ref();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut checks_passed = 0usize;
    let mut always_on_tokens = 0usize;

    // 1. AGENTS.md
    let agents_path = root.join("AGENTS.md");
    if !agents_path.exists() {
        push_issue(
            &mut errors,
            IssueLevel::Error,
            "agents_md",
            "AGENTS.md",
            "Missing root AGENTS.md",
        );
    } else {
        let content = fs::read_to_string(&agents_path)?;
        let bytes = content.len();
        let est_tokens = bytes.div_ceil(4);
        always_on_tokens += est_tokens;

        if content.trim_start().starts_with("---") {
            push_issue(
                &mut errors,
                IssueLevel::Error,
                "agents_md_frontmatter",
                "AGENTS.md",
                "AGENTS.md must be plain Markdown without YAML frontmatter",
            );
        } else if bytes > MAX_RULE_BYTES {
            push_issue(
                &mut errors,
                IssueLevel::Error,
                "agents_md_size",
                "AGENTS.md",
                format!("AGENTS.md exceeds 24,000 byte limit ({bytes} bytes)"),
            );
        } else if est_tokens > MAX_AGENTS_TOKENS {
            push_issue(
                &mut warnings,
                IssueLevel::Warning,
                "agents_md_budget",
                "AGENTS.md",
                format!("AGENTS.md is large (~{est_tokens} tokens); keep concise"),
            );
        } else {
            checks_passed += 1;
        }
    }

    // 2. CLAUDE.md -> AGENTS.md symlink
    let claude_path = root.join("CLAUDE.md");
    match fs::symlink_metadata(&claude_path) {
        Ok(meta) if !meta.file_type().is_symlink() => {
            push_issue(
                &mut errors,
                IssueLevel::Error,
                "claude_symlink",
                "CLAUDE.md",
                "CLAUDE.md must be a symlink pointing to AGENTS.md",
            );
        }
        Ok(_) => {
            let target = fs::read_link(&claude_path)?;
            let resolved = if target.is_absolute() {
                target.clone()
            } else {
                root.join(&target)
            };
            match (fs::canonicalize(&resolved), fs::canonicalize(&agents_path)) {
                (Ok(a), Ok(b)) if a == b => checks_passed += 1,
                _ => push_issue(
                    &mut errors,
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
            &mut errors,
            IssueLevel::Error,
            "claude_symlink",
            "CLAUDE.md",
            "Missing CLAUDE.md symlink to AGENTS.md",
        ),
    }

    // 3. Deprecated .agents/workflows/
    if root.join(".agents/workflows").exists() {
        push_issue(
            &mut errors,
            IssueLevel::Error,
            "deprecated_workflows",
            ".agents/workflows",
            "Deprecated .agents/workflows/ directory found; use .agents/skills/*/SKILL.md instead",
        );
    } else {
        checks_passed += 1;
    }

    // 4. Flat .agents/rules/*.md and YAML trigger frontmatter
    let rules_dir = root.join(".agents/rules");
    if !rules_dir.is_dir() {
        push_issue(
            &mut errors,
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
                    &mut errors,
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
            let content = fs::read_to_string(&path)?;
            if content.len() > MAX_RULE_BYTES {
                push_issue(
                    &mut errors,
                    IssueLevel::Error,
                    "rule_size",
                    rel,
                    format!("Rule exceeds 24,000 bytes ({} bytes)", content.len()),
                );
                continue;
            }
            match parse_frontmatter(&content) {
                Ok(Some(fm)) => {
                    let trigger = fm.get("trigger").map(String::as_str).unwrap_or("");
                    if trigger.is_empty() || !is_snake_case(trigger) {
                        push_issue(
                            &mut errors,
                            IssueLevel::Error,
                            "rule_trigger",
                            rel,
                            "Rule frontmatter missing valid snake_case `trigger`",
                        );
                    } else if !matches!(trigger, "always_on" | "glob" | "model_decision" | "manual")
                    {
                        push_issue(
                            &mut warnings,
                            IssueLevel::Warning,
                            "rule_trigger",
                            rel,
                            format!("Unrecognized rule trigger `{trigger}`"),
                        );
                    } else {
                        if trigger == "always_on" {
                            always_on_tokens += content.len().div_ceil(4);
                        }
                        if trigger == "glob"
                            && fm.get("globs").map(|s| s.trim().is_empty()).unwrap_or(true)
                        {
                            push_issue(
                                &mut errors,
                                IssueLevel::Error,
                                "rule_globs",
                                rel,
                                "Rule with `trigger: glob` must declare `globs`",
                            );
                        } else {
                            checks_passed += 1;
                        }
                    }
                }
                Ok(None) => push_issue(
                    &mut errors,
                    IssueLevel::Error,
                    "rule_frontmatter",
                    rel,
                    "Rule file missing YAML frontmatter",
                ),
                Err(msg) => push_issue(
                    &mut errors,
                    IssueLevel::Error,
                    "rule_frontmatter",
                    rel,
                    format!("Invalid YAML frontmatter: {msg}"),
                ),
            }
        }
        if rule_count == 0 {
            push_issue(
                &mut warnings,
                IssueLevel::Warning,
                "rules_empty",
                ".agents/rules",
                "No .md rules found in .agents/rules/",
            );
        }
    }

    if always_on_tokens > MAX_ALWAYS_ON_BUDGET_TOKENS {
        push_issue(
            &mut warnings,
            IssueLevel::Warning,
            "rules_budget",
            "AGENTS.md",
            format!(
                "Always-on rules estimated at {always_on_tokens} tokens (limit {MAX_ALWAYS_ON_BUDGET_TOKENS})"
            ),
        );
    } else {
        checks_passed += 1;
    }

    // 5. .agents/skills/*/SKILL.md
    let skills_dir = root.join(".agents/skills");
    if !skills_dir.is_dir() {
        push_issue(
            &mut warnings,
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
            if !skill_md.exists() {
                push_issue(
                    &mut errors,
                    IssueLevel::Error,
                    "skill_file",
                    rel,
                    "Skill folder missing SKILL.md",
                );
                continue;
            }
            skill_count += 1;
            let content = fs::read_to_string(&skill_md)?;
            match parse_frontmatter(&content) {
                Ok(Some(fm))
                    if !fm.get("name").map(|s| s.trim()).unwrap_or("").is_empty()
                        && !fm
                            .get("description")
                            .map(|s| s.trim())
                            .unwrap_or("")
                            .is_empty() =>
                {
                    checks_passed += 1;
                }
                Ok(Some(_)) => push_issue(
                    &mut errors,
                    IssueLevel::Error,
                    "skill_frontmatter",
                    rel,
                    "SKILL.md frontmatter must include non-empty `name` and `description`",
                ),
                _ => push_issue(
                    &mut errors,
                    IssueLevel::Error,
                    "skill_frontmatter",
                    rel,
                    "SKILL.md missing valid YAML frontmatter",
                ),
            }
        }
        if skill_count == 0 {
            push_issue(
                &mut warnings,
                IssueLevel::Warning,
                "skills_empty",
                ".agents/skills",
                "No skills registered under .agents/skills/",
            );
        }
    }

    // 6. .agents/mcp_config.json (valid JSON, no ${VAR} placeholders)
    let mcp_path = root.join(".agents/mcp_config.json");
    if !mcp_path.exists() {
        push_issue(
            &mut errors,
            IssueLevel::Error,
            "mcp_config",
            ".agents/mcp_config.json",
            "Missing .agents/mcp_config.json",
        );
    } else {
        let raw = fs::read_to_string(&mcp_path)?;
        if contains_env_placeholder(&raw) {
            push_issue(
                &mut errors,
                IssueLevel::Error,
                "mcp_env_interpolation",
                ".agents/mcp_config.json",
                "Workspace mcp_config.json must not contain `${VAR}` placeholders (not expanded by Antigravity)",
            );
        } else {
            match serde_json::from_str::<serde_json::Value>(&raw) {
                Ok(val) if val.get("mcpServers").and_then(|v| v.as_object()).is_some() => {
                    checks_passed += 1;
                }
                Ok(_) => push_issue(
                    &mut errors,
                    IssueLevel::Error,
                    "mcp_config_schema",
                    ".agents/mcp_config.json",
                    "mcp_config.json missing top-level `mcpServers` object",
                ),
                Err(e) => push_issue(
                    &mut errors,
                    IssueLevel::Error,
                    "mcp_config_json",
                    ".agents/mcp_config.json",
                    format!("Invalid JSON in mcp_config.json: {e}"),
                ),
            }
        }
    }

    // 7. Rotting plan/scratch files
    check_rotting_plans(root, &mut warnings, &mut checks_passed);

    // 8. .anvil/state.db integrity if initialized
    if root.join(".anvil/state.db").exists() {
        match IntentStore::open_readonly(root).and_then(|s| s.quick_check()) {
            Ok(()) => checks_passed += 1,
            Err(e) => push_issue(
                &mut errors,
                IssueLevel::Error,
                "intent_db",
                ".anvil/state.db",
                format!("Failed .anvil/state.db integrity check: {e}"),
            ),
        }
    }

    // 9. Optional unified REVIEW.md + .anvil/worker.json validation + legacy .anvil/review.json deprecation
    if root.join("REVIEW.md").exists() {
        match crate::config::load_review_config(root) {
            Ok(_) => checks_passed += 1,
            Err(e) => push_issue(
                &mut errors,
                IssueLevel::Error,
                "review_config",
                "REVIEW.md",
                format!("Invalid REVIEW.md configuration: {e}"),
            ),
        }
    }
    if root.join(".anvil/worker.json").exists() {
        match crate::config::load_worker_config(root) {
            Ok(_) => checks_passed += 1,
            Err(e) => push_issue(
                &mut errors,
                IssueLevel::Error,
                "worker_config",
                ".anvil/worker.json",
                format!("Invalid .anvil/worker.json configuration: {e}"),
            ),
        }
    }
    if root.join(".anvil/review.json").exists() {
        push_issue(
            &mut warnings,
            IssueLevel::Warning,
            "legacy_review_config",
            ".anvil/review.json",
            "Legacy .anvil/review.json is deprecated and ignored; move settings into REVIEW.md frontmatter and delete .anvil/review.json",
        );
    }

    Ok(DoctorReport {
        ok: errors.is_empty() && warnings.is_empty(),
        checks_passed,
        errors,
        warnings,
    })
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
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            return Err(format!("expected `key: value`, got `{trimmed}`"));
        };
        let key = raw_key.trim();
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!("invalid frontmatter key `{key}`"));
        }
        map.insert(
            key.to_string(),
            crate::config::unquote_yaml_scalar(raw_val.trim())?,
        );
        last_key = Some(key.to_string());
    }
    Ok(Some(map))
}
