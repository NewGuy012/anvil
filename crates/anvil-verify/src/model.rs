use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Validity state of a `HEAD`-stamped verification report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StampStatus {
    Clean,
    Failed,
    StaleModified,
    StaleHeadMoved,
    Missing,
}

/// Typed blocker returned when verification fails or work cannot proceed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    pub condition: String,
    pub evidence: String,
    pub action_needed: String,
}

/// Kind of anti-tautology lint violation detected in a test function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LintViolationKind {
    SourceFileRead,
    ZeroAssertions,
    MocksSymbolUnderTest,
}

/// Single AST anti-tautology lint finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestLintViolation {
    pub file: String,
    pub test_name: String,
    pub line: usize,
    pub kind: LintViolationKind,
    pub detail: String,
}

/// Aggregated check summary inside a verification report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckSummary {
    pub scope: String,
    pub check_ok: bool,
    pub clippy_ok: bool,
    pub test_ok: bool,
    pub anti_tautology_ok: bool,
    pub tests_passed: i64,
    pub tests_failed: i64,
    pub tests_ignored: i64,
    pub failing_tests: Vec<String>,
    pub diagnostics: Vec<String>,
    pub lint_violations: Vec<TestLintViolation>,
}

/// Epistemic verification report stamped with `HEAD` and workspace `blake3` digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReport {
    pub task_id: Option<String>,
    pub target_root: String,
    pub head_sha: String,
    pub stamped_head: Option<String>,
    pub tree_blake3: String,
    pub clean_stamp: bool,
    pub stamp_status: StampStatus,
    pub timestamp: DateTime<Utc>,
    pub checks: CheckSummary,
    pub verified_facts: Vec<String>,
    pub inferences: Vec<String>,
    pub unverified_assumptions: Vec<String>,
    pub blocker: Option<Blocker>,
}

/// Options controlling `verify_run`.
#[derive(Debug, Clone, Default)]
pub struct VerifyOptions {
    pub task_id: Option<String>,
    pub package: Option<String>,
    pub base_ref: Option<String>,
    pub scan_all_tests: bool,
}
