use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anvil_intent::{FindingConfidence, FindingSeverity, TaskTier};
use serde::{Deserialize, Serialize};

use crate::error::{Result, ReviewError};

pub const MAX_REVIEW_MD_BYTES: usize = 24_000;

/// External agent CLI runner specification configured in `.anvil/review.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Custom user-defined review type stored under `.anvil/review.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomReviewType {
    pub description: String,
    pub instructions: String,
    #[serde(default)]
    pub lenses: Vec<String>,
}

/// Repository review configuration persisted in `.anvil/review.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewConfig {
    pub auto_enqueue_on_commit: bool,
    pub auto_run_worker: bool,
    pub min_severity: FindingSeverity,
    pub min_confidence: FindingConfidence,
    pub max_diff_bytes: usize,
    pub default_lenses: Vec<String>,
    pub panel_agents: Vec<AgentBackendSpec>,
    pub custom_types: BTreeMap<String, CustomReviewType>,
    pub ignore_paths: Vec<String>,
    pub guidelines_supersede_review_md: bool,
    pub review_guidelines: Option<String>,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            auto_enqueue_on_commit: true,
            auto_run_worker: false,
            min_severity: FindingSeverity::Low,
            min_confidence: FindingConfidence::Medium,
            max_diff_bytes: 180_000,
            default_lenses: vec!["correctness".to_string(), "tests".to_string()],
            panel_agents: Vec::new(),
            custom_types: BTreeMap::new(),
            ignore_paths: Vec::new(),
            guidelines_supersede_review_md: false,
            review_guidelines: None,
        }
    }
}

/// Loads `.anvil/review.json` and optional `REVIEW.md` repository guidelines.
pub fn load_review_config(workspace_root: &Path) -> Result<(ReviewConfig, Option<String>)> {
    let cfg_path = workspace_root.join(".anvil/review.json");
    let config = if cfg_path.exists() {
        let raw = fs::read_to_string(&cfg_path)?;
        serde_json::from_str::<ReviewConfig>(&raw).map_err(|e| {
            ReviewError::InvalidInput(format!("invalid .anvil/review.json: {e}"))
        })?
    } else {
        ReviewConfig::default()
    };

    let review_md_path = workspace_root.join("REVIEW.md");
    let md_guidelines = if review_md_path.exists() {
        let content = fs::read_to_string(&review_md_path)?;
        if content.len() > MAX_REVIEW_MD_BYTES {
            return Err(ReviewError::InvalidInput(format!(
                "REVIEW.md exceeds {MAX_REVIEW_MD_BYTES} byte limit ({} bytes)",
                content.len()
            )));
        }
        Some(content)
    } else {
        None
    };

    let combined_guidelines = match (&config.review_guidelines, md_guidelines) {
        (Some(inline), Some(_)) if config.guidelines_supersede_review_md => Some(inline.clone()),
        (Some(inline), Some(md)) => Some(format!("{md}\n\n{inline}")),
        (Some(inline), None) => Some(inline.clone()),
        (None, Some(md)) => Some(md),
        (None, None) => None,
    };

    Ok((config, combined_guidelines))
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
        "correctness" => "Check logic bugs, edge cases, off-by-one indexing, panics/unwraps, state machine drift, TOCTOU races, and error handling.",
        "security" => "Check path traversal, symlink escapes, command/SQL injection, auth/lease bypasses, unsafe blocks, and secret/token handling.",
        "design" => "Check crate dependency boundaries, duplicated logic across modules, leaky abstractions, and brittle coupling.",
        "tests" => "Check missing behavioral tests for new code paths and failure modes; skip compiler/clippy/AST lints already checked by `anvil verify`.",
        "duplication" => "Identify duplicated logic blocks that should be unified into shared helpers or parameterized functions.",
        "complexity" => "Identify deep nesting, overly long monolithic functions, and convoluted control flow that obscure invariants.",
        "exhaustive" => "Audit every changed hunk thoroughly and report all supportable non-trivial defects scaled to diff size.",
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
