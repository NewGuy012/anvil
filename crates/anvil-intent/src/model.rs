use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::IntentError;

/// Task complexity tier used by the Task-Scale Router.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskTier {
    Quick,
    Standard,
    Arch,
}

impl TaskTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Standard => "standard",
            Self::Arch => "arch",
        }
    }
}

impl fmt::Display for TaskTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskTier {
    type Err = IntentError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "quick" => Ok(Self::Quick),
            "standard" => Ok(Self::Standard),
            "arch" => Ok(Self::Arch),
            other => Err(IntentError::InvalidInput(format!(
                "invalid task tier '{other}' (expected quick, standard, or arch)"
            ))),
        }
    }
}

/// Execution mode governing whether mutations are permitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskMode {
    ReadOnly,
    Implement,
}

impl TaskMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Implement => "implement",
        }
    }
}

impl fmt::Display for TaskMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskMode {
    type Err = IntentError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "read_only" | "readonly" | "read-only" => Ok(Self::ReadOnly),
            "implement" => Ok(Self::Implement),
            other => Err(IntentError::InvalidInput(format!(
                "invalid task mode '{other}' (expected read_only or implement)"
            ))),
        }
    }
}

/// Lifecycle state of an intent task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Open,
    InProgress,
    Blocked,
    InReview,
    Done,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::InReview => "in_review",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskStatus {
    type Err = IntentError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "in_progress" | "in-progress" => Ok(Self::InProgress),
            "blocked" => Ok(Self::Blocked),
            "in_review" | "in-review" => Ok(Self::InReview),
            "done" => Ok(Self::Done),
            "cancelled" | "canceled" => Ok(Self::Cancelled),
            other => Err(IntentError::InvalidInput(format!(
                "invalid task status '{other}'"
            ))),
        }
    }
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
    pub rationale: String,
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
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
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
    pub updated_at: DateTime<Utc>,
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

/// Severity levels for SARIF-lite adversarial review findings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    Critical,
    High,
    Medium,
    Low,
    Info,
}

impl FindingSeverity {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::Info => "info",
        }
    }
}

impl fmt::Display for FindingSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FindingSeverity {
    type Err = IntentError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "critical" => Ok(Self::Critical),
            "high" => Ok(Self::High),
            "medium" | "med" => Ok(Self::Medium),
            "low" => Ok(Self::Low),
            "info" | "note" => Ok(Self::Info),
            other => Err(IntentError::InvalidInput(format!(
                "invalid finding severity '{other}'"
            ))),
        }
    }
}

/// Resolution status for an adversarial finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingStatus {
    Open,
    Resolved,
    WontFix,
}

impl FindingStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
            Self::WontFix => "wont_fix",
        }
    }
}

impl fmt::Display for FindingStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FindingStatus {
    type Err = IntentError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "resolved" => Ok(Self::Resolved),
            "wont_fix" | "wontfix" => Ok(Self::WontFix),
            other => Err(IntentError::InvalidInput(format!(
                "invalid finding status '{other}'"
            ))),
        }
    }
}

/// SARIF-lite finding record persisted in `.anvil/state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub id: String,
    pub task_id: Option<String>,
    pub severity: FindingSeverity,
    pub file: String,
    pub line: Option<u32>,
    pub mechanism: String,
    pub repro_cmd: Option<String>,
    pub reviewer_model: Option<String>,
    pub status: FindingStatus,
    pub resolved_sha: Option<String>,
    pub resolution_note: Option<String>,
    pub created_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

/// Input to open a new adversarial finding.
#[derive(Debug, Clone)]
pub struct OpenFindingInput {
    pub task_id: Option<String>,
    pub severity: FindingSeverity,
    pub file: String,
    pub line: Option<u32>,
    pub mechanism: String,
    pub repro_cmd: Option<String>,
    pub reviewer_model: Option<String>,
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
    pub created_at: DateTime<Utc>,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnvilStats {
    pub total_tasks: i64,
    pub tasks_done: i64,
    pub total_verify_runs: i64,
    pub clean_verify_runs: i64,
    pub total_findings: i64,
    pub open_findings: i64,
    pub resolved_findings: i64,
    pub tasks: Vec<TaskStats>,
}

/// Append-only event written to `.anvil/events.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentEvent {
    pub seq: u64,
    pub ts: DateTime<Utc>,
    pub kind: String,
    pub task_id: Option<String>,
    pub payload: serde_json::Value,
}
