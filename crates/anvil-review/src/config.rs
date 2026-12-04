use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anvil_intent::{FindingConfidence, FindingSeverity, TaskTier};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{Result, ReviewError};

pub const MAX_REVIEW_MD_BYTES: usize = 24_000;

/// External agent CLI runner specification configured in `REVIEW.md` frontmatter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentBackendSpec {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Custom user-defined review type stored under `REVIEW.md` frontmatter `custom_types`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomReviewType {
    pub description: String,
    pub instructions: String,
    #[serde(default)]
    pub lenses: Vec<String>,
}

/// Declarative repository review configuration parsed from optional `REVIEW.md` frontmatter.
/// Executable worker settings live strictly in untracked local `worker.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewConfig {
    pub auto_enqueue_on_commit: bool,
    pub min_severity: FindingSeverity,
    pub min_confidence: FindingConfidence,
    pub max_diff_bytes: usize,
    pub default_lenses: Vec<String>,
    pub custom_types: BTreeMap<String, CustomReviewType>,
    pub ignore_paths: Vec<String>,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            auto_enqueue_on_commit: true,
            min_severity: FindingSeverity::Low,
            min_confidence: FindingConfidence::Medium,
            max_diff_bytes: 180_000,
            default_lenses: vec!["correctness".to_string(), "tests".to_string()],
            custom_types: BTreeMap::new(),
            ignore_paths: Vec::new(),
        }
    }
}

/// Local untracked execution configuration loaded from `.anvil/worker.json` or `~/.config/anvil/worker.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkerConfig {
    pub auto_run_worker: bool,
    pub panel_agents: Vec<AgentBackendSpec>,
}

/// Loads executable worker settings from untracked `.anvil/worker.json` (or user config fallback).
pub fn load_worker_config(workspace_root: &Path) -> Result<WorkerConfig> {
    let anvil_dir = workspace_root.join(".anvil");
    reject_if_symlink(&anvil_dir, "worker config directory")?;
    let local_path = anvil_dir.join("worker.json");
    if let Some(cfg) = read_worker_config_file(&local_path)? {
        return Ok(cfg);
    }

    if let Some(explicit) = std::env::var_os("ANVIL_WORKER_CONFIG").filter(|v| !v.is_empty())
        && let Some(cfg) = read_worker_config_file(Path::new(&explicit))?
    {
        return Ok(cfg);
    }

    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        let p = Path::new(&xdg).join("anvil").join("worker.json");
        if let Some(cfg) = read_worker_config_file(&p)? {
            return Ok(cfg);
        }
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let p = Path::new(&home)
            .join(".config")
            .join("anvil")
            .join("worker.json");
        if let Some(cfg) = read_worker_config_file(&p)? {
            return Ok(cfg);
        }
    }

    Ok(WorkerConfig::default())
}

fn reject_if_symlink(path: &Path, label: &str) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(ReviewError::InvalidInput(format!(
            "{label} '{}' cannot be a symlink",
            path.display()
        ))),
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn read_worker_config_file(path: &Path) -> Result<Option<WorkerConfig>> {
    let Some(meta) = reject_if_symlink(path, "worker config")? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path)?;
    if raw.len() > MAX_REVIEW_MD_BYTES {
        return Err(ReviewError::InvalidInput(format!(
            "worker config '{}' exceeds {MAX_REVIEW_MD_BYTES} byte limit",
            path.display()
        )));
    }
    let cfg = serde_json::from_str::<WorkerConfig>(&raw).map_err(|e| {
        ReviewError::InvalidInput(format!("invalid worker config '{}': {e}", path.display()))
    })?;
    Ok(Some(cfg))
}

/// Loads unified review settings and Markdown guidelines from root `REVIEW.md`.
pub fn load_review_config(workspace_root: &Path) -> Result<(ReviewConfig, Option<String>)> {
    let review_md_path = workspace_root.join("REVIEW.md");
    let Some(meta) = reject_if_symlink(&review_md_path, "REVIEW.md")? else {
        return Ok((ReviewConfig::default(), None));
    };
    if !meta.is_file() {
        return Ok((ReviewConfig::default(), None));
    }

    let content = fs::read_to_string(&review_md_path)?;
    if content.len() > MAX_REVIEW_MD_BYTES {
        return Err(ReviewError::InvalidInput(format!(
            "REVIEW.md exceeds {MAX_REVIEW_MD_BYTES} byte limit ({} bytes)",
            content.len()
        )));
    }

    parse_review_md(&content)
}

/// Parses `REVIEW.md` with optional `---` frontmatter (JSON or YAML subset) and Markdown body.
pub fn parse_review_md(content: &str) -> Result<(ReviewConfig, Option<String>)> {
    let (config, body) = match split_frontmatter(content).map_err(ReviewError::InvalidInput)? {
        Some((fm, body)) => (parse_frontmatter_config(fm)?, body),
        None => (ReviewConfig::default(), content),
    };

    let trimmed_body = body.trim();
    let guidelines = if trimmed_body.is_empty() {
        None
    } else {
        Some(trimmed_body.to_string())
    };
    Ok((config, guidelines))
}

/// Splits optional leading `---` frontmatter from the remaining Markdown body.
pub(crate) fn split_frontmatter(
    content: &str,
) -> std::result::Result<Option<(&str, &str)>, String> {
    let mut offset = 0usize;
    let mut lines = content.split_inclusive('\n');
    let Some(first_raw) = lines.next() else {
        return Ok(None);
    };
    if first_raw.trim_end_matches(['\r', '\n']) != "---" {
        return Ok(None);
    }
    offset += first_raw.len();
    let fm_start = offset;

    for raw_line in lines {
        let line_start = offset;
        offset += raw_line.len();
        let trimmed = raw_line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" || trimmed == "..." {
            return Ok(Some((&content[fm_start..line_start], &content[offset..])));
        }
    }

    Err("unclosed YAML frontmatter delimiter".to_string())
}

pub(crate) fn unquote_yaml_scalar(raw: &str) -> std::result::Result<String, String> {
    if raw.starts_with('"') {
        return serde_json::from_str::<String>(raw)
            .map_err(|_| "unclosed or invalid double quote in YAML frontmatter".to_string());
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        let inner = rest
            .strip_suffix('\'')
            .ok_or_else(|| "unclosed single quote in YAML frontmatter".to_string())?;
        return Ok(inner.replace("''", "'"));
    }
    Ok(raw.split(" #").next().unwrap_or(raw).trim().to_string())
}

fn parse_frontmatter_config(fm: &str) -> Result<ReviewConfig> {
    let trimmed = fm.trim();
    if trimmed.is_empty() {
        return Ok(ReviewConfig::default());
    }
    if trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed).map_err(|e| {
            ReviewError::InvalidInput(format!("invalid REVIEW.md JSON config: {e}"))
        })?;
        reject_exec_keys_in_review_md(&val)?;
        return serde_json::from_value::<ReviewConfig>(val)
            .map_err(|e| ReviewError::InvalidInput(format!("invalid REVIEW.md JSON config: {e}")));
    }

    let mut map = Map::new();
    let mut active_list_key: Option<String> = None;

    for raw_line in fm.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            let Some(ref key) = active_list_key else {
                return Err(ReviewError::InvalidInput(
                    "unexpected indented line in REVIEW.md frontmatter".to_string(),
                ));
            };
            let Some(item_raw) = t.strip_prefix("- ") else {
                return Err(ReviewError::InvalidInput(format!(
                    "expected `- <item>` list entry under `{key}`, got `{t}`"
                )));
            };
            let item_val = parse_frontmatter_value(item_raw.trim(), false)?;
            if let Some(Value::Array(arr)) = map.get_mut(key) {
                arr.push(item_val);
            }
            continue;
        }

        let Some((raw_key, raw_val)) = line.split_once(':') else {
            return Err(ReviewError::InvalidInput(format!(
                "expected `key: value` in REVIEW.md frontmatter, got `{t}`"
            )));
        };
        let key = raw_key.trim();
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ReviewError::InvalidInput(format!(
                "invalid frontmatter key `{key}` in REVIEW.md"
            )));
        }

        let val_str = raw_val.trim();
        if val_str.is_empty() || val_str.starts_with('#') {
            active_list_key = Some(key.to_string());
            map.insert(key.to_string(), Value::Array(Vec::new()));
        } else {
            active_list_key = None;
            let val = parse_frontmatter_value(val_str, true)?;
            map.insert(key.to_string(), val);
        }
    }

    let val = Value::Object(map);
    reject_exec_keys_in_review_md(&val)?;
    serde_json::from_value::<ReviewConfig>(val)
        .map_err(|e| ReviewError::InvalidInput(format!("invalid REVIEW.md config: {e}")))
}

fn reject_exec_keys_in_review_md(val: &Value) -> Result<()> {
    if let Some(obj) = val.as_object()
        && (obj.contains_key("panel_agents") || obj.contains_key("auto_run_worker"))
    {
        return Err(ReviewError::InvalidInput(
            "`panel_agents` and `auto_run_worker` are forbidden in repo-tracked REVIEW.md; configure executable workers in untracked `.anvil/worker.json` or `~/.config/anvil/worker.json`".to_string(),
        ));
    }
    Ok(())
}

fn parse_frontmatter_value(raw: &str, allow_inline_list: bool) -> Result<Value> {
    if raw.starts_with(['"', '\'']) {
        let s = unquote_yaml_scalar(raw).map_err(ReviewError::InvalidInput)?;
        return Ok(Value::String(s));
    }
    if raw.starts_with('{') {
        return serde_json::from_str::<Value>(raw).map_err(|e| {
            ReviewError::InvalidInput(format!("invalid JSON object in REVIEW.md frontmatter: {e}"))
        });
    }
    if allow_inline_list && raw.starts_with('[') {
        if let Ok(val @ Value::Array(_)) = serde_json::from_str::<Value>(raw) {
            return Ok(val);
        }
        let inner = raw
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .ok_or_else(|| {
                ReviewError::InvalidInput(format!(
                    "unclosed inline list in REVIEW.md frontmatter: `{raw}`"
                ))
            })?;
        let mut items = Vec::new();
        for part in inner.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                items.push(parse_frontmatter_value(trimmed, false)?);
            }
        }
        return Ok(Value::Array(items));
    }

    let scalar = raw.split(" #").next().unwrap_or(raw).trim();
    if scalar == "true" {
        return Ok(Value::Bool(true));
    }
    if scalar == "false" {
        return Ok(Value::Bool(false));
    }
    if !scalar.is_empty()
        && scalar.bytes().all(|b| b.is_ascii_digit())
        && let Ok(num) = scalar.parse::<u64>()
    {
        return Ok(Value::Number(num.into()));
    }
    Ok(Value::String(scalar.to_string()))
}

/// Resolves active review lenses for a requested `review_type`, config, and optional task tier.
pub fn resolve_lenses(
    review_type: Option<&str>,
    config: &ReviewConfig,
    tier: Option<TaskTier>,
) -> (String, Vec<String>, Option<String>) {
    let rtype = review_type
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("standard")
        .to_string();

    if let Some(custom) = config.custom_types.get(&rtype) {
        let lenses = if custom.lenses.is_empty() {
            config.default_lenses.clone()
        } else {
            custom.lenses.clone()
        };
        return (rtype, lenses, Some(custom.instructions.clone()));
    }

    let lenses = match rtype.as_str() {
        "security" => vec!["security".to_string()],
        "design" | "architecture" => vec!["design".to_string()],
        "tests" => vec!["tests".to_string()],
        "duplication" => vec!["duplication".to_string()],
        "complexity" => vec!["complexity".to_string()],
        "exhaustive" => vec![
            "correctness".to_string(),
            "security".to_string(),
            "design".to_string(),
            "tests".to_string(),
            "duplication".to_string(),
            "complexity".to_string(),
        ],
        "panel" => vec![
            "correctness".to_string(),
            "security".to_string(),
            "design".to_string(),
            "tests".to_string(),
        ],
        _ => match tier {
            Some(TaskTier::Arch) => vec![
                "correctness".to_string(),
                "security".to_string(),
                "design".to_string(),
                "tests".to_string(),
            ],
            Some(TaskTier::Quick) => vec!["correctness".to_string()],
            _ => config.default_lenses.clone(),
        },
    };

    (rtype, lenses, None)
}

/// Returns built-in rubric prompt instructions for a named review lens.
pub fn lens_instructions(lens: &str) -> &'static str {
    match lens {
        "correctness" => {
            "Check logic bugs, edge cases, off-by-one indexing, panics/unwraps, state machine drift, TOCTOU races, and error handling."
        }
        "security" => {
            "Check path traversal, symlink escapes, command/SQL injection, auth/lease bypasses, unsafe blocks, and secret/token handling."
        }
        "design" => {
            "Check crate dependency boundaries, duplicated logic across modules, leaky abstractions, and brittle coupling."
        }
        "tests" => {
            "Check missing behavioral tests for new code paths and failure modes; skip compiler/clippy/AST lints already checked by `anvil verify`."
        }
        "duplication" => {
            "Identify duplicated logic blocks that should be unified into shared helpers or parameterized functions."
        }
        "complexity" => {
            "Identify deep nesting, overly long monolithic functions, and convoluted control flow that obscure invariants."
        }
        "exhaustive" => {
            "Audit every changed hunk thoroughly and report all supportable non-trivial defects scaled to diff size."
        }
        _ => "Check code quality, invariants, and regressions.",
    }
}

pub fn severity_rank(sev: FindingSeverity) -> u8 {
    match sev {
        FindingSeverity::Info => 0,
        FindingSeverity::Low => 1,
        FindingSeverity::Medium => 2,
        FindingSeverity::High => 3,
        FindingSeverity::Critical => 4,
    }
}

pub fn confidence_rank(conf: FindingConfidence) -> u8 {
    match conf {
        FindingConfidence::Low => 0,
        FindingConfidence::Medium => 1,
        FindingConfidence::High => 2,
    }
}
