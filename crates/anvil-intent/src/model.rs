use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::IntentError;
use crate::time::Timestamp;

macro_rules! define_str_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $(
                $(#[$vmeta:meta])*
                $variant:ident => ($canon:literal $(, $alias:literal)*)
            ),+ $(,)?
        }
        err: $err_label:literal
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $(
                $(#[$vmeta])*
                $variant
            ),+
        }

        impl $name {
            pub fn as_str(&self) -> &'static str {
                match self {
                    $(Self::$variant => $canon),+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = IntentError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s.trim().to_ascii_lowercase().as_str() {
                    $($canon $(| $alias)* => Ok(Self::$variant),)+
                    other => Err(IntentError::InvalidInput(format!(
                        "invalid {} '{other}'",
                        $err_label
                    ))),
                }
            }
        }
    };
}

define_str_enum! {
    /// Task complexity tier used by the Task-Scale Router.
    pub enum TaskTier {
        Quick => ("quick"),
        Standard => ("standard"),
        Arch => ("arch"),
    }
    err: "task tier"
}

define_str_enum! {
    /// Execution mode governing whether mutations are permitted.
    pub enum TaskMode {
        ReadOnly => ("read_only", "readonly", "read-only"),
        Implement => ("implement"),
    }
    err: "task mode"
}

define_str_enum! {
    /// Lifecycle state of an intent task.
    pub enum TaskStatus {
        Open => ("open"),
        InProgress => ("in_progress", "in-progress"),
        Blocked => ("blocked"),
        InReview => ("in_review", "in-review"),
        Done => ("done"),
        Cancelled => ("cancelled", "canceled"),
    }
    err: "task status"
}

define_str_enum! {
    /// Signals whether a task needs human review or agent pickup.
    pub enum AttentionState {
        None => ("none"),
        NeedsHuman => ("needs_human", "needs-human", "human"),
        NeedsAgent => ("needs_agent", "needs-agent", "agent"),
    }
    err: "attention state"
}

fn default_auto_merge_allowed() -> bool {
    false
}

/// Routing policy produced by the Task-Scale Router.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScaleRoute {
    pub tier: TaskTier,
    pub mode: TaskMode,
    pub ceremony_bypassed: bool,
    pub requires_spec: bool,
    pub requires_plan: bool,
    pub requires_adversarial_review: bool,
    pub allows_mutations: bool,
    pub verification_scope: String,
    pub recommended_skills: Vec<String>,
    pub review_lenses: Vec<String>,
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_zone: Option<String>,
    #[serde(default = "default_auto_merge_allowed")]
    pub auto_merge_allowed: bool,
}

/// Primary task entity persisted in `.anvil/state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub description: String,
    pub tier: TaskTier,
    pub mode: TaskMode,
    pub status: TaskStatus,
    pub acceptance_criteria: Vec<String>,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub owned_paths: Vec<String>,
    pub last_verified_sha: Option<String>,
    pub last_verify_passed: Option<bool>,
    pub verify_runs: i64,
    pub findings_opened: i64,
    pub findings_resolved: i64,
    pub revision: i64,
    pub claimed_by: Option<String>,
    pub claim_expires_at: Option<Timestamp>,
    pub attention: AttentionState,
    pub attention_msg: Option<String>,
    pub handoff_note: Option<String>,
    pub closed_sha: Option<String>,
    pub close_evidence: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Compact YAML task card returned by `intent_get_card`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCard {
    pub id: String,
    pub title: String,
    pub status: TaskStatus,
    pub tier: TaskTier,
    pub mode: TaskMode,
    pub scale_route: ScaleRoute,
    pub description: String,
    pub acceptance_criteria: Vec<String>,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub owned_paths: Vec<String>,
    pub last_verified_sha: Option<String>,
    pub last_verify_passed: Option<bool>,
    pub verify_runs: i64,
    pub open_findings: i64,
    pub resolved_findings: i64,
    pub revision: i64,
    pub claimed_by: Option<String>,
    pub claim_expires_at: Option<Timestamp>,
    pub attention: AttentionState,
    pub attention_msg: Option<String>,
    pub handoff_note: Option<String>,
    pub closed_sha: Option<String>,
    pub close_evidence: Option<String>,
    pub updated_at: Timestamp,
}

impl TaskCard {
    /// Formats this task card as deterministic, valid YAML without external YAML crates.
    pub fn to_yaml(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let _ = writeln!(out, "id: {}", yaml_scalar(&self.id));
        let _ = writeln!(out, "title: {}", yaml_scalar(&self.title));
        let _ = writeln!(out, "status: {}", self.status);
        let _ = writeln!(out, "tier: {}", self.tier);
        let _ = writeln!(out, "mode: {}", self.mode);
        let _ = writeln!(out, "revision: {}", self.revision);
        let _ = writeln!(
            out,
            "claimed_by: {}",
            yaml_opt_str(self.claimed_by.as_deref())
        );
        let claim_exp = self.claim_expires_at.map(|t| t.to_rfc3339());
        let _ = writeln!(
            out,
            "claim_expires_at: {}",
            yaml_opt_str(claim_exp.as_deref())
        );
        let _ = writeln!(out, "attention: {}", self.attention);
        let _ = writeln!(
            out,
            "attention_msg: {}",
            yaml_opt_str(self.attention_msg.as_deref())
        );
        let _ = writeln!(
            out,
            "handoff_note: {}",
            yaml_opt_str(self.handoff_note.as_deref())
        );
        let _ = writeln!(out, "scale_route:");
        let _ = writeln!(out, "  tier: {}", self.scale_route.tier);
        let _ = writeln!(out, "  mode: {}", self.scale_route.mode);
        let _ = writeln!(
            out,
            "  ceremony_bypassed: {}",
            self.scale_route.ceremony_bypassed
        );
        let _ = writeln!(out, "  requires_spec: {}", self.scale_route.requires_spec);
        let _ = writeln!(out, "  requires_plan: {}", self.scale_route.requires_plan);
        let _ = writeln!(
            out,
            "  requires_adversarial_review: {}",
            self.scale_route.requires_adversarial_review
        );
        let _ = writeln!(
            out,
            "  allows_mutations: {}",
            self.scale_route.allows_mutations
        );
        let _ = writeln!(
            out,
            "  verification_scope: {}",
            yaml_scalar(&self.scale_route.verification_scope)
        );
        write_yaml_list(
            &mut out,
            "  recommended_skills",
            &self.scale_route.recommended_skills,
            "  ",
        );
        write_yaml_list(
            &mut out,
            "  review_lenses",
            &self.scale_route.review_lenses,
            "  ",
        );
        let _ = writeln!(
            out,
            "  rationale: {}",
            yaml_scalar(&self.scale_route.rationale)
        );
        let _ = writeln!(
            out,
            "  trust_zone: {}",
            yaml_opt_str(self.scale_route.trust_zone.as_deref())
        );
        let _ = writeln!(
            out,
            "  auto_merge_allowed: {}",
            self.scale_route.auto_merge_allowed
        );
        let _ = writeln!(out, "description: {}", yaml_scalar(&self.description));
        write_yaml_list(
            &mut out,
            "acceptance_criteria",
            &self.acceptance_criteria,
            "",
        );
        let _ = writeln!(
            out,
            "worktree_path: {}",
            yaml_opt_str(self.worktree_path.as_deref())
        );
        let _ = writeln!(out, "branch: {}", yaml_opt_str(self.branch.as_deref()));
        write_yaml_list(&mut out, "owned_paths", &self.owned_paths, "");
        let _ = writeln!(
            out,
            "last_verified_sha: {}",
            yaml_opt_str(self.last_verified_sha.as_deref())
        );
        let _ = writeln!(
            out,
            "last_verify_passed: {}",
            self.last_verify_passed
                .map_or_else(|| "null".to_string(), |b| b.to_string())
        );
        let _ = writeln!(out, "verify_runs: {}", self.verify_runs);
        let _ = writeln!(out, "open_findings: {}", self.open_findings);
        let _ = writeln!(out, "resolved_findings: {}", self.resolved_findings);
        let _ = writeln!(
            out,
            "closed_sha: {}",
            yaml_opt_str(self.closed_sha.as_deref())
        );
        let _ = writeln!(
            out,
            "close_evidence: {}",
            yaml_opt_str(self.close_evidence.as_deref())
        );
        let _ = writeln!(
            out,
            "updated_at: {}",
            yaml_scalar(&self.updated_at.to_rfc3339())
        );
        out
    }
}

fn yaml_opt_str(val: Option<&str>) -> String {
    val.map_or_else(|| "null".to_string(), yaml_scalar)
}

fn write_yaml_list(out: &mut String, key: &str, items: &[String], indent: &str) {
    use std::fmt::Write;
    if items.is_empty() {
        let _ = writeln!(out, "{key}: []");
    } else {
        let _ = writeln!(out, "{key}:");
        for item in items {
            let _ = writeln!(out, "{indent}- {}", yaml_scalar(item));
        }
    }
}

fn yaml_scalar(s: &str) -> String {
    let plain = !s.is_empty()
        && !s.starts_with([
            '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%',
            '@', '`', ' ',
        ])
        && !s.ends_with(' ')
        && !s.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && !matches!(
            s.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off"
        )
        && s.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
        && !s.contains(": ")
        && !s.contains(" #");
    if plain {
        s.to_string()
    } else {
        serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
    }
}

/// Parameters for creating a new task.
#[derive(Debug, Clone, Default)]
pub struct CreateTaskInput {
    pub id: Option<String>,
    pub title: String,
    pub description: String,
    pub tier: Option<TaskTier>,
    pub mode: Option<TaskMode>,
    pub acceptance_criteria: Vec<String>,
    pub owned_paths: Vec<String>,
}

/// Parameters for updating an existing task.
#[derive(Debug, Clone, Default)]
pub struct UpdateTaskInput {
    pub id: String,
    pub expected_revision: Option<i64>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub tier: Option<TaskTier>,
    pub mode: Option<TaskMode>,
    pub status: Option<TaskStatus>,
    pub acceptance_criteria: Option<Vec<String>>,
    pub worktree_path: Option<Option<String>>,
    pub branch: Option<Option<String>>,
    pub owned_paths: Option<Vec<String>>,
}

/// Filter options for listing tasks.
#[derive(Debug, Clone, Default)]
pub struct ListTasksFilter {
    pub status: Option<TaskStatus>,
    pub tier: Option<TaskTier>,
    pub mode: Option<TaskMode>,
}

define_str_enum! {
    /// Severity levels for SARIF-lite adversarial review findings (ordered Info -> Critical).
    #[derive(Default, PartialOrd, Ord)]
    pub enum FindingSeverity {
        Info => ("info", "note"),
        Low => ("low"),
        #[default]
        Medium => ("medium", "med"),
        High => ("high"),
        Critical => ("critical"),
    }
    err: "finding severity"
}

define_str_enum! {
    /// Defect category for CodeRabbit-style structured review findings.
    #[derive(Default)]
    pub enum FindingCategory {
        #[default]
        Bug => ("bug"),
        Security => ("security", "sec"),
        Concurrency => ("concurrency", "race"),
        ErrorHandling => ("error_handling", "error-handling", "errors"),
        Performance => ("performance", "perf"),
        TestGap => ("test_gap", "test-gap", "tests"),
        Design => ("design", "architecture"),
        Nitpick => ("nitpick", "nit", "style"),
    }
    err: "finding category"
}

define_str_enum! {
    /// Reviewer confidence score for noise filtering (ordered Low -> High).
    #[derive(Default, PartialOrd, Ord)]
    pub enum FindingConfidence {
        Low => ("low"),
        Medium => ("medium", "med"),
        #[default]
        High => ("high"),
    }
    err: "finding confidence"
}

define_str_enum! {
    /// Resolution status for an adversarial finding.
    pub enum FindingStatus {
        Open => ("open"),
        Resolved => ("resolved"),
        WontFix => ("wont_fix", "wontfix"),
    }
    err: "finding status"
}

/// SARIF-lite finding record persisted in `.anvil/state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub id: String,
    pub task_id: Option<String>,
    pub severity: FindingSeverity,
    pub category: FindingCategory,
    pub confidence: FindingConfidence,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub guideline_ref: Option<String>,
    pub file: String,
    pub line: Option<u32>,
    pub line_end: Option<u32>,
    pub mechanism: String,
    pub repro_cmd: Option<String>,
    pub reviewer_model: Option<String>,
    pub hunk_hash: Option<String>,
    pub suggested_patch: Option<String>,
    pub commit_sha: Option<String>,
    pub review_job_id: Option<String>,
    pub status: FindingStatus,
    pub resolved_sha: Option<String>,
    pub resolution_note: Option<String>,
    pub created_at: Timestamp,
    pub resolved_at: Option<Timestamp>,
}

impl Finding {
    /// Returns a concise 1-line human headline, falling back to the first sentence/line of `mechanism`.
    pub fn display_title(&self) -> String {
        if let Some(ref title) = self.title {
            let norm = normalize_headline(title);
            if !norm.is_empty() {
                return clamp_headline(&norm, 96);
            }
        }
        let norm = normalize_headline(&self.mechanism);
        if let Some(pos) = first_sentence_break(&norm)
            && norm[..pos].chars().count() >= 16
            && norm[..pos].chars().count() <= 96
        {
            return norm[..pos].trim().to_string();
        }
        clamp_headline(&norm, 96)
    }
}

fn normalize_headline(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn first_sentence_break(s: &str) -> Option<usize> {
    for (idx, _) in s.match_indices(". ") {
        let prefix = &s[..idx];
        let lower = prefix.to_ascii_lowercase();
        if ["e.g", "i.e", "etc", "vs"]
            .iter()
            .any(|abbr| lower.ends_with(abbr))
        {
            continue;
        }
        return Some(idx);
    }
    None
}

fn clamp_headline(s: &str, max_chars: usize) -> String {
    if max_chars <= 1 || s.chars().count() <= max_chars {
        return s.to_string();
    }
    let cut_byte = s
        .char_indices()
        .nth(max_chars - 1)
        .map_or(s.len(), |(idx, _)| idx);
    let slice = &s[..cut_byte];
    let snapped = slice
        .rfind(' ')
        .filter(|&pos| slice[..pos].chars().count() >= max_chars / 2)
        .map_or(slice, |pos| &slice[..pos]);
    format!("{}…", snapped.trim_end())
}

/// Input to open a new adversarial finding.
#[derive(Debug, Clone, Default)]
pub struct OpenFindingInput {
    pub task_id: Option<String>,
    pub severity: FindingSeverity,
    pub title: Option<String>,
    pub guideline_ref: Option<String>,
    pub file: String,
    pub line: Option<u32>,
    pub mechanism: String,
    pub repro_cmd: Option<String>,
    pub reviewer_model: Option<String>,
    pub line_end: Option<u32>,
    pub category: Option<FindingCategory>,
    pub confidence: Option<FindingConfidence>,
    pub hunk_hash: Option<String>,
    pub suggested_patch: Option<String>,
    pub commit_sha: Option<String>,
    pub review_job_id: Option<String>,
}

/// Discussion / rebuttal comment attached to an adversarial finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingComment {
    pub id: i64,
    pub finding_id: String,
    pub author: String,
    pub body: String,
    pub created_at: Timestamp,
}

define_str_enum! {
    /// Execution status of a queued or completed AI code review job.
    pub enum ReviewJobStatus {
        Pending => ("pending"),
        Running => ("running"),
        Completed => ("completed"),
        Failed => ("failed"),
        Superseded => ("superseded"),
    }
    err: "review job status"
}

define_str_enum! {
    /// Synthesized verdict emitted by a code review job.
    pub enum ReviewVerdict {
        Pass => ("pass"),
        PassWithNitpicks => ("pass_with_nitpicks", "pass-with-nitpicks"),
        Fail => ("fail"),
    }
    err: "review verdict"
}

define_str_enum! {
    /// Overall change risk rating for walkthroughs (ordered Minimal -> Critical).
    #[derive(PartialOrd, Ord)]
    pub enum RiskLevel {
        Minimal => ("minimal"),
        Low => ("low"),
        Medium => ("medium", "med"),
        High => ("high"),
        Critical => ("critical"),
    }
    err: "risk level"
}

/// Layer-ordered file entry inside a CodeRabbit-style PR/branch walkthrough.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalkthroughFile {
    pub path: String,
    pub layer: String,
    pub summary: String,
}

define_str_enum! {
    /// Compliance status for a single project guideline or acceptance criterion.
    pub enum GuidelineCheckStatus {
        Pass => ("pass"),
        Fail => ("fail"),
        Na => ("na", "n/a", "n_a"),
    }
    err: "guideline check status"
}

/// Compliance check entry emitted by a code review against `REVIEW.md` or acceptance criteria.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuidelineCheck {
    pub guideline: String,
    pub status: GuidelineCheckStatus,
    #[serde(default)]
    pub note: String,
}

/// Queued or completed review job persisted in `.anvil/state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewJob {
    pub id: String,
    pub task_id: Option<String>,
    pub commit_sha: Option<String>,
    pub base_ref: Option<String>,
    pub review_type: String,
    pub panel_models: Vec<String>,
    pub agent_backend: Option<String>,
    pub status: ReviewJobStatus,
    pub verdict: Option<ReviewVerdict>,
    pub effort_score: Option<u8>,
    pub risk_level: Option<RiskLevel>,
    pub summary_md: Option<String>,
    pub walkthrough_layers: Vec<WalkthroughFile>,
    #[serde(default)]
    pub guideline_checks: Vec<GuidelineCheck>,
    pub mermaid_diagram: Option<String>,
    #[serde(default)]
    pub statechart_mermaid: Option<String>,
    pub nitpicks: Vec<String>,
    pub prompt_hash: Option<String>,
    pub error_msg: Option<String>,
    pub duration_ms: Option<i64>,
    pub created_at: Timestamp,
    pub finished_at: Option<Timestamp>,
}

/// Input to enqueue a background or interactive code review job.
#[derive(Debug, Clone, Default)]
pub struct EnqueueReviewJobInput {
    pub task_id: Option<String>,
    pub commit_sha: Option<String>,
    pub base_ref: Option<String>,
    pub review_type: String,
    pub panel_models: Vec<String>,
    pub agent_backend: Option<String>,
    pub prompt_hash: Option<String>,
}

/// Input to finalize a review job with synthesized walkthrough and metrics.
#[derive(Debug, Clone)]
pub struct CompleteReviewJobInput {
    pub id: String,
    pub verdict: ReviewVerdict,
    pub effort_score: Option<u8>,
    pub risk_level: Option<RiskLevel>,
    pub summary_md: Option<String>,
    pub walkthrough_layers: Vec<WalkthroughFile>,
    pub guideline_checks: Vec<GuidelineCheck>,
    pub mermaid_diagram: Option<String>,
    pub statechart_mermaid: Option<String>,
    pub nitpicks: Vec<String>,
    pub panel_models: Option<Vec<String>>,
    pub agent_backend: Option<String>,
    pub prompt_hash: Option<String>,
    pub duration_ms: Option<i64>,
}

/// Persistent reviewer learning rule suppressing recurring false positives or encoding repo conventions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningRule {
    pub id: String,
    pub path_glob: String,
    pub pattern: String,
    pub rationale: String,
    pub source_finding_id: Option<String>,
    pub hit_count: i64,
    pub active: bool,
    pub created_at: Timestamp,
}

/// Input to register a new persistent review learning rule.
#[derive(Debug, Clone)]
pub struct CreateLearningInput {
    pub path_glob: String,
    pub pattern: String,
    pub rationale: String,
    pub source_finding_id: Option<String>,
}

/// Verification run summary persisted for per-task quality metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyRunRecord {
    pub id: i64,
    pub task_id: Option<String>,
    pub head_sha: String,
    pub tree_blake3: String,
    pub clean_stamp: bool,
    pub check_ok: bool,
    pub clippy_ok: bool,
    pub test_ok: bool,
    pub anti_tautology_ok: bool,
    pub tests_passed: i64,
    pub tests_failed: i64,
    pub created_at: Timestamp,
}

/// Input to persist a verification run metric.
#[derive(Debug, Clone)]
pub struct RecordVerifyRunInput {
    pub task_id: Option<String>,
    pub head_sha: String,
    pub tree_blake3: String,
    pub clean_stamp: bool,
    pub check_ok: bool,
    pub clippy_ok: bool,
    pub test_ok: bool,
    pub anti_tautology_ok: bool,
    pub tests_passed: i64,
    pub tests_failed: i64,
}

/// Per-task summary metrics returned by `anvil stats`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStats {
    pub task_id: String,
    pub title: String,
    pub tier: TaskTier,
    pub status: TaskStatus,
    pub verify_runs: i64,
    pub clean_verify_runs: i64,
    pub findings_opened: i64,
    pub findings_resolved: i64,
    pub open_findings: i64,
}

/// Aggregate workspace quality metrics returned by `anvil stats`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnvilStats {
    pub total_tasks: i64,
    pub tasks_done: i64,
    pub total_verify_runs: i64,
    pub clean_verify_runs: i64,
    pub total_findings: i64,
    pub open_findings: i64,
    pub resolved_findings: i64,
    pub pending_reviews: i64,
    pub completed_reviews: i64,
    pub active_learnings: i64,
    pub tasks: Vec<TaskStats>,
}

/// Append-only event written to `.anvil/events.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentEvent {
    pub seq: u64,
    pub ts: Timestamp,
    pub kind: String,
    pub task_id: Option<String>,
    pub payload: serde_json::Value,
}
