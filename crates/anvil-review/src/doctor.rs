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

/// Audits Antigravity integration files, rules, skills, symlinks, and repo hygiene.
pub fn doctor_check(workspace_root: impl AsRef<Path>) -> Result<DoctorReport> {
    let root = workspace_root.as_ref();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut checks_passed = 0usize;
    let mut always_on_tokens = 0usize;

    // 1. Check AGENTS.md
    let agents_path = root.join("AGENTS.md");
    if !agents_path.exists() {
        errors.push(DoctorIssue {
            level: IssueLevel::Error,
            check: "agents_md".to_string(),
            path: "AGENTS.md".to_string(),
            message: "Missing root AGENTS.md".to_string(),
        });
    } else {
        let content = fs::read_to_string(&agents_path)?;
        let bytes = content.len();
        let est_tokens = bytes.div_ceil(4);
        always_on_tokens += est_tokens;

        if content.trim_start().starts_with("---") {
            errors.push(DoctorIssue {
                level: IssueLevel::Error,
                check: "agents_md_frontmatter".to_string(),
                path: "AGENTS.md".to_string(),
                message: "AGENTS.md must be plain Markdown without YAML frontmatter".to_string(),
            });
        } else if bytes > MAX_RULE_BYTES {
            errors.push(DoctorIssue {
                level: IssueLevel::Error,
                check: "agents_md_size".to_string(),
                path: "AGENTS.md".to_string(),
                message: format!("AGENTS.md exceeds 24,000 byte limit ({bytes} bytes)"),
            });
        } else if est_tokens > MAX_AGENTS_TOKENS {
            warnings.push(DoctorIssue {
                level: IssueLevel::Warning,
                check: "agents_md_budget".to_string(),
                path: "AGENTS.md".to_string(),
                message: format!("AGENTS.md is large (~{est_tokens} tokens); keep concise"),
            });
        } else {
            checks_passed += 1;
        }
    }

    // 2. Check CLAUDE.md -> AGENTS.md symlink
    let claude_path = root.join("CLAUDE.md");
    match fs::symlink_metadata(&claude_path) {
        Ok(meta) => {
            if !meta.file_type().is_symlink() {
                errors.push(DoctorIssue {
                    level: IssueLevel::Error,
                    check: "claude_symlink".to_string(),
                    path: "CLAUDE.md".to_string(),
                    message: "CLAUDE.md must be a symlink pointing to AGENTS.md".to_string(),
                });
            } else {
                let target = fs::read_link(&claude_path)?;
                let resolved = if target.is_absolute() {
                    target.clone()
                } else {
                    root.join(&target)
                };
                match (fs::canonicalize(&resolved), fs::canonicalize(&agents_path)) {
                    (Ok(a), Ok(b)) if a == b => checks_passed += 1,
                    _ => {
                        errors.push(DoctorIssue {
                            level: IssueLevel::Error,
                            check: "claude_symlink".to_string(),
                            path: "CLAUDE.md".to_string(),
                            message: format!(
                                "CLAUDE.md symlink target `{}` does not resolve to AGENTS.md",
                                target.display()
                            ),
                        });
                    }
                }
            }
        }
        Err(_) => {
            errors.push(DoctorIssue {
                level: IssueLevel::Error,
                check: "claude_symlink".to_string(),
                path: "CLAUDE.md".to_string(),
                message: "Missing CLAUDE.md symlink to AGENTS.md".to_string(),
            });
        }
    }

    // 3. Check deprecated .agents/workflows/
    let workflows_dir = root.join(".agents/workflows");
    if workflows_dir.exists() {
        errors.push(DoctorIssue {
            level: IssueLevel::Error,
            check: "deprecated_workflows".to_string(),
            path: ".agents/workflows".to_string(),
            message: "Deprecated .agents/workflows/ directory found; use .agents/skills/*/SKILL.md instead".to_string(),
        });
    } else {
        checks_passed += 1;
    }

    // 4. Check flat .agents/rules/*.md and YAML trigger frontmatter
    let rules_dir = root.join(".agents/rules");
    if !rules_dir.is_dir() {
        errors.push(DoctorIssue {
            level: IssueLevel::Error,
            check: "rules_dir".to_string(),
            path: ".agents/rules".to_string(),
            message: "Missing .agents/rules directory".to_string(),
        });
    } else {
        let mut rule_count = 0usize;
        for entry in fs::read_dir(&rules_dir)? {
            let entry = entry?;
            let path = entry.path();
            let rel = format!(".agents/rules/{}", entry.file_name().to_string_lossy());
            if path.is_dir() {
                errors.push(DoctorIssue {
                    level: IssueLevel::Error,
                    check: "rules_flat".to_string(),
                    path: rel,
                    message: ".agents/rules/ must be a flat directory with no subfolders".to_string(),
                });
                continue;
            }
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            rule_count += 1;
            let content = fs::read_to_string(&path)?;
            if content.len() > MAX_RULE_BYTES {
                errors.push(DoctorIssue {
                    level: IssueLevel::Error,
                    check: "rule_size".to_string(),
                    path: rel.clone(),
                    message: format!("Rule exceeds 24,000 bytes ({} bytes)", content.len()),
                });
                continue;
            }
            match parse_frontmatter(&content) {
                Ok(Some(fm)) => {
                    let trigger = fm.get("trigger").map(String::as_str).unwrap_or("");
                    if trigger.is_empty() || !is_snake_case(trigger) {
                        errors.push(DoctorIssue {
                            level: IssueLevel::Error,
                            check: "rule_trigger".to_string(),
                            path: rel,
                            message: "Rule frontmatter missing valid snake_case `trigger`".to_string(),
                        });
                    } else if !matches!(
                        trigger,
                        "always_on" | "glob" | "model_decision" | "manual"
                    ) {
                        warnings.push(DoctorIssue {
                            level: IssueLevel::Warning,
                            check: "rule_trigger".to_string(),
                            path: rel,
                            message: format!("Unrecognized rule trigger `{trigger}`"),
                        });
                    } else {
                        if trigger == "always_on" {
                            always_on_tokens += content.len().div_ceil(4);
                        }
                        if trigger == "glob"
                            && fm.get("globs").map(|s| s.trim().is_empty()).unwrap_or(true)
                        {
                            errors.push(DoctorIssue {
                                level: IssueLevel::Error,
                                check: "rule_globs".to_string(),
                                path: rel,
                                message: "Rule with `trigger: glob` must declare `globs`".to_string(),
                            });
                        } else {
                            checks_passed += 1;
                        }
                    }
                }
                Ok(None) => {
                    errors.push(DoctorIssue {
                        level: IssueLevel::Error,
                        check: "rule_frontmatter".to_string(),
                        path: rel,
                        message: "Rule file missing YAML frontmatter".to_string(),
                    });
                }
                Err(msg) => {
                    errors.push(DoctorIssue {
                        level: IssueLevel::Error,
                        check: "rule_frontmatter".to_string(),
                        path: rel,
                        message: format!("Invalid YAML frontmatter: {msg}"),
                    });
                }
            }
        }
        if rule_count == 0 {
            warnings.push(DoctorIssue {
                level: IssueLevel::Warning,
                check: "rules_empty".to_string(),
                path: ".agents/rules".to_string(),
                message: "No .md rules found in .agents/rules/".to_string(),
            });
        }
    }

    if always_on_tokens > MAX_ALWAYS_ON_BUDGET_TOKENS {
        warnings.push(DoctorIssue {
            level: IssueLevel::Warning,
            check: "rules_budget".to_string(),
            path: "AGENTS.md".to_string(),
            message: format!(
                "Always-on rules estimated at {always_on_tokens} tokens (limit {MAX_ALWAYS_ON_BUDGET_TOKENS})"
            ),
        });
    } else {
        checks_passed += 1;
    }

    // 5. Check .agents/skills/*/SKILL.md
    let skills_dir = root.join(".agents/skills");
    if !skills_dir.is_dir() {
        warnings.push(DoctorIssue {
            level: IssueLevel::Warning,
            check: "skills_dir".to_string(),
            path: ".agents/skills".to_string(),
            message: "Missing .agents/skills directory".to_string(),
        });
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
                errors.push(DoctorIssue {
                    level: IssueLevel::Error,
                    check: "skill_file".to_string(),
                    path: rel,
                    message: "Skill folder missing SKILL.md".to_string(),
                });
                continue;
            }
            skill_count += 1;
            let content = fs::read_to_string(&skill_md)?;
            match parse_frontmatter(&content) {
                Ok(Some(fm)) => {
                    let name = fm.get("name").map(String::as_str).unwrap_or("");
                    let desc = fm.get("description").map(String::as_str).unwrap_or("");
                    if name.trim().is_empty() || desc.trim().is_empty() {
                        errors.push(DoctorIssue {
                            level: IssueLevel::Error,
                            check: "skill_frontmatter".to_string(),
                            path: rel,
                            message: "SKILL.md frontmatter must include non-empty `name` and `description`".to_string(),
                        });
                    } else {
                        checks_passed += 1;
                    }
                }
                _ => {
                    errors.push(DoctorIssue {
                        level: IssueLevel::Error,
                        check: "skill_frontmatter".to_string(),
                        path: rel,
                        message: "SKILL.md missing valid YAML frontmatter".to_string(),
                    });
                }
            }
        }
        if skill_count == 0 {
            warnings.push(DoctorIssue {
                level: IssueLevel::Warning,
                check: "skills_empty".to_string(),
                path: ".agents/skills".to_string(),
                message: "No skills registered under .agents/skills/".to_string(),
            });
        }
    }

    // 6. Check .agents/mcp_config.json (valid JSON, no ${VAR} placeholders)
    let mcp_path = root.join(".agents/mcp_config.json");
    if !mcp_path.exists() {
        errors.push(DoctorIssue {
            level: IssueLevel::Error,
            check: "mcp_config".to_string(),
            path: ".agents/mcp_config.json".to_string(),
            message: "Missing .agents/mcp_config.json".to_string(),
        });
    } else {
        let raw = fs::read_to_string(&mcp_path)?;
        if contains_env_placeholder(&raw) {
            errors.push(DoctorIssue {
                level: IssueLevel::Error,
                check: "mcp_env_interpolation".to_string(),
                path: ".agents/mcp_config.json".to_string(),
                message: "Workspace mcp_config.json must not contain `${VAR}` placeholders (not expanded by Antigravity)".to_string(),
            });
        } else {
            match serde_json::from_str::<serde_json::Value>(&raw) {
                Ok(val) if val.get("mcpServers").and_then(|v| v.as_object()).is_some() => {
                    checks_passed += 1;
                }
                Ok(_) => {
                    errors.push(DoctorIssue {
                        level: IssueLevel::Error,
                        check: "mcp_config_schema".to_string(),
                        path: ".agents/mcp_config.json".to_string(),
                        message: "mcp_config.json missing top-level `mcpServers` object".to_string(),
                    });
                }
                Err(e) => {
                    errors.push(DoctorIssue {
                        level: IssueLevel::Error,
                        check: "mcp_config_json".to_string(),
                        path: ".agents/mcp_config.json".to_string(),
                        message: format!("Invalid JSON in mcp_config.json: {e}"),
                    });
                }
            }
        }
    }

    // 7. Check for rotting plan/scratch files
    check_rotting_plans(root, &mut warnings, &mut checks_passed)?;

    // 8. Check .anvil/state.db integrity if initialized
    if root.join(".anvil/state.db").exists() {
        match IntentStore::open_readonly(root) {
            Ok(_) => checks_passed += 1,
            Err(e) => errors.push(DoctorIssue {
                level: IssueLevel::Error,
                check: "intent_db".to_string(),
                path: ".anvil/state.db".to_string(),
                message: format!("Failed to open .anvil/state.db: {e}"),
            }),
        }
    }

    Ok(DoctorReport {
        ok: errors.is_empty() && warnings.is_empty(),
        checks_passed,
        errors,
        warnings,
    })
}

fn check_rotting_plans(
    root: &Path,
    warnings: &mut Vec<DoctorIssue>,
    checks_passed: &mut usize,
) -> Result<()> {
    let mut found = false;
    for candidate in [
        "PLAN.md",
        "TODO_PLAN.md",
        "IMPLEMENTATION_PLAN.md",
        ".agents/plans",
    ] {
        if root.join(candidate).exists() {
            found = true;
            warnings.push(DoctorIssue {
                level: IssueLevel::Warning,
                check: "rotting_plans".to_string(),
                path: candidate.to_string(),
                message: "Temporary plan artifact found in repository; keep living docs in docs/architecture/".to_string(),
            });
        }
    }
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".plan.md") {
                found = true;
                warnings.push(DoctorIssue {
                    level: IssueLevel::Warning,
                    check: "rotting_plans".to_string(),
                    path: name,
                    message: "Rotting *.plan.md file found in repository root".to_string(),
                });
            }
        }
    }
    if !found {
        *checks_passed += 1;
    }
    Ok(())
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
    let mut lines = content.lines().map(|l| l.strip_suffix('\r').unwrap_or(l));
    if lines.next() != Some("---") {
        return Ok(None);
    }
    let mut map = BTreeMap::new();
    let mut last_key: Option<String> = None;
    for line in lines {
        if line == "---" || line == "..." {
            return Ok(Some(map));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            if let Some(ref key) = last_key {
                let entry = map.entry(key.clone()).or_insert_with(String::new);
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
        map.insert(key.to_string(), unquote_yaml_scalar(raw_val.trim())?);
        last_key = Some(key.to_string());
    }
    Err("unclosed YAML frontmatter delimiter".to_string())
}

fn unquote_yaml_scalar(raw: &str) -> std::result::Result<String, String> {
    if let Some(rest) = raw.strip_prefix('"') {
        let Some(inner) = rest.strip_suffix('"') else {
            return Err("unclosed double quote in YAML frontmatter".to_string());
        };
        return Ok(inner.replace("\\\"", "\"").replace("\\\\", "\\"));
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        let Some(inner) = rest.strip_suffix('\'') else {
            return Err("unclosed single quote in YAML frontmatter".to_string());
        };
        return Ok(inner.replace("''", "'"));
    }
    let no_comment = raw.split(" #").next().unwrap_or(raw).trim();
    Ok(no_comment.to_string())
}
