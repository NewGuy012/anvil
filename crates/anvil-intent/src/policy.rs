use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{IntentError, Result};
use crate::glob::GlobMatcher;
use crate::store::validate_task_id;

pub const MAX_POLICY_BYTES: usize = 64_000;

/// Checks `symlink_metadata` and fails closed if `path` is a symlink.
pub fn reject_if_symlink(path: &Path, label: &str) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(IntentError::InvalidInput(format!(
            "{label} '{}' cannot be a symlink",
            path.display()
        ))),
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Reads a bounded non-symlink regular file, returning `Ok(None)` when absent.
pub fn read_bounded_file(path: &Path, max_bytes: usize, label: &str) -> Result<Option<String>> {
    let Some(meta) = reject_if_symlink(path, label)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path)?;
    if raw.len() > max_bytes {
        return Err(IntentError::InvalidInput(format!(
            "{label} '{}' exceeds {max_bytes} byte limit ({} bytes)",
            path.display(),
            raw.len()
        )));
    }
    Ok(Some(raw))
}

/// Policy controlling unsolicited Markdown creation and human-gated governance paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MarkdownGuardConfig {
    pub enabled: bool,
    pub allow_new_globs: Vec<String>,
    pub governance_paths: Vec<String>,
}

/// Policy blocking lint/type suppressions, skipped tests, and opt-in inline comment slop.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CommentGuardConfig {
    pub forbid_suppressions: bool,
    pub allow_suppression_globs: Vec<String>,
    pub forbid_skipped_tests: bool,
    pub forbid_inline_comments: bool,
    pub allow_comment_prefixes: Vec<String>,
}

/// Deterministic architecture wall, banned import, or banned pattern rule with remediation guidance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructuralRule {
    pub id: String,
    pub files: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub forbid_imports: Vec<String>,
    #[serde(default)]
    pub forbid_patterns: Vec<String>,
    pub remediation: String,
}

/// Declarative repository policy loaded from optional root `anvil.json`.
/// Executable commands belong strictly in untracked `.anvil/worker.json` or `~/.config/anvil/worker.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RepoPolicy {
    pub markdown_guard: MarkdownGuardConfig,
    pub comment_guard: CommentGuardConfig,
    pub structural_rules: Vec<StructuralRule>,
}

/// Loads and validates optional repo-tracked `anvil.json` from `workspace_root`.
pub fn load_repo_policy(workspace_root: &Path) -> Result<Option<RepoPolicy>> {
    let path = workspace_root.join("anvil.json");
    let Some(raw) = read_bounded_file(&path, MAX_POLICY_BYTES, "anvil.json")? else {
        return Ok(None);
    };
    let policy = parse_repo_policy_str(&raw)?;
    Ok(Some(policy))
}

/// Parses and validates `anvil.json` content, rejecting executable command keys.
pub fn parse_repo_policy_str(raw: &str) -> Result<RepoPolicy> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| IntentError::InvalidInput(format!("invalid anvil.json: {e}")))?;
    reject_exec_keys_in_repo_policy(&val)?;
    let policy: RepoPolicy = serde_json::from_value(val)
        .map_err(|e| IntentError::InvalidInput(format!("invalid anvil.json schema: {e}")))?;
    validate_repo_policy(&policy)?;
    Ok(policy)
}

fn reject_exec_keys_in_repo_policy(val: &Value) -> Result<()> {
    let Some(obj) = val.as_object() else {
        return Err(IntentError::InvalidInput(
            "anvil.json root must be a JSON object".to_string(),
        ));
    };
    for forbidden in [
        "command",
        "verify_commands",
        "panel_agents",
        "auto_run_worker",
    ] {
        if obj.contains_key(forbidden) {
            return Err(IntentError::InvalidInput(format!(
                "`{forbidden}` is forbidden in repo-tracked anvil.json; configure executable commands in untracked `.anvil/worker.json` or `~/.config/anvil/worker.json`"
            )));
        }
    }
    if let Some(steps) = obj.get("verify_steps").and_then(|v| v.as_array()) {
        for step in steps {
            if step.get("command").is_some() {
                return Err(IntentError::InvalidInput(
                    "`verify_steps[].command` is forbidden in repo-tracked anvil.json; bind executable commands in untracked `.anvil/worker.json` or `~/.config/anvil/worker.json`".to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// Validates globs, rule identifiers, and required remediation fields in a `RepoPolicy`.
pub fn validate_repo_policy(policy: &RepoPolicy) -> Result<()> {
    GlobMatcher::compile(&policy.markdown_guard.allow_new_globs)?;
    GlobMatcher::compile(&policy.markdown_guard.governance_paths)?;
    GlobMatcher::compile(&policy.comment_guard.allow_suppression_globs)?;

    let mut seen_ids = BTreeSet::new();
    for rule in &policy.structural_rules {
        let id = rule.id.trim();
        validate_task_id(id).map_err(|_| {
            IntentError::InvalidInput(format!(
                "invalid structural_rule id '{}': must be 1..64 ASCII [A-Za-z0-9._-] chars",
                rule.id
            ))
        })?;
        if !seen_ids.insert(id.to_string()) {
            return Err(IntentError::InvalidInput(format!(
                "duplicate structural_rule id '{id}'"
            )));
        }
        if rule.files.is_empty() {
            return Err(IntentError::InvalidInput(format!(
                "structural_rule '{id}' must specify at least one file glob in `files`"
            )));
        }
        GlobMatcher::compile(&rule.files)?;
        GlobMatcher::compile(&rule.exclude)?;
        if rule.forbid_imports.is_empty() && rule.forbid_patterns.is_empty() {
            return Err(IntentError::InvalidInput(format!(
                "structural_rule '{id}' must declare non-empty `forbid_imports` or `forbid_patterns`"
            )));
        }
        if rule.forbid_imports.iter().any(|s| s.trim().is_empty())
            || rule.forbid_patterns.iter().any(|s| s.trim().is_empty())
        {
            return Err(IntentError::InvalidInput(format!(
                "structural_rule '{id}' contains an empty import or pattern entry"
            )));
        }
        if rule.remediation.trim().is_empty() {
            return Err(IntentError::InvalidInput(format!(
                "structural_rule '{id}' must provide a non-empty `remediation` message"
            )));
        }
    }
    Ok(())
}
