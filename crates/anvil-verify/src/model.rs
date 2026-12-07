use std::fmt;
use std::str::FromStr;

use anvil_intent::{Timestamp, VerifyProfile};
use serde::{Deserialize, Serialize};

use crate::error::VerifyError;

/// Supported verification toolchain language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyLanguage {
    Rust,
    Python,
    Typescript,
}

impl VerifyLanguage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::Typescript => "typescript",
        }
    }
}

impl fmt::Display for VerifyLanguage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for VerifyLanguage {
    type Err = VerifyError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" | "cargo" => Ok(Self::Rust),
            "python" | "py" => Ok(Self::Python),
            "typescript" | "ts" => Ok(Self::Typescript),
            other => Err(VerifyError::Command(format!(
                "unsupported verify language `{other}` (expected: rust, python, typescript)"
            ))),
        }
    }
}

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

/// Category of deterministic `anvil.json` policy violation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyViolationKind {
    ForbiddenImport,
    ForbiddenPattern,
    LintSuppression,
    SkippedTest,
    InlineComment,
    UnsolicitedMarkdown,
}

/// Single deterministic policy violation emitted with self-teaching remediation guidance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyViolation {
    pub rule_id: String,
    pub file: String,
    pub line: usize,
    pub kind: PolicyViolationKind,
    pub detail: String,
    pub remediation: String,
}

/// Individual check step executed during verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyStep {
    pub language: VerifyLanguage,
    pub kind: String,
    pub label: String,
    pub command: String,
    pub passed: bool,
}

fn default_true() -> bool {
    true
}

/// Aggregated check summary inside a verification report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckSummary {
    pub scope: String,
    #[serde(default)]
    pub languages: Vec<VerifyLanguage>,
    pub check_ok: bool,
    pub clippy_ok: bool,
    pub test_ok: bool,
    pub anti_tautology_ok: bool,
    #[serde(default = "default_true")]
    pub policy_ok: bool,
    pub tests_passed: i64,
    pub tests_failed: i64,
    pub tests_ignored: i64,
    pub failing_tests: Vec<String>,
    pub diagnostics: Vec<String>,
    pub lint_violations: Vec<TestLintViolation>,
    #[serde(default)]
    pub policy_violations: Vec<PolicyViolation>,
    #[serde(default)]
    pub steps: Vec<VerifyStep>,
}

impl Default for CheckSummary {
    fn default() -> Self {
        Self {
            scope: String::new(),
            languages: Vec::new(),
            check_ok: false,
            clippy_ok: false,
            test_ok: false,
            anti_tautology_ok: false,
            policy_ok: true,
            tests_passed: 0,
            tests_failed: 0,
            tests_ignored: 0,
            failing_tests: Vec::new(),
            diagnostics: Vec::new(),
            lint_violations: Vec::new(),
            policy_violations: Vec::new(),
            steps: Vec::new(),
        }
    }
}

/// Stamped verification artifact copied into `.anvil/verify/artifacts/` and hashed with `blake3`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedArtifact {
    pub name: String,
    pub step: String,
    pub rel_path: String,
    pub blake3: String,
    pub size_bytes: u64,
}

/// Measured numeric benchmark metric evaluated against baseline / max bounds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkResult {
    pub step: String,
    pub metric_name: String,
    pub unit: String,
    pub value: f64,
    #[serde(default)]
    pub baseline: Option<f64>,
    #[serde(default)]
    pub delta_pct: Option<f64>,
    pub passed: bool,
}

/// Epistemic verification report stamped with `HEAD` and workspace `blake3` digest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyReport {
    pub task_id: Option<String>,
    pub target_root: String,
    pub head_sha: String,
    pub stamped_head: Option<String>,
    pub tree_blake3: String,
    pub clean_stamp: bool,
    pub stamp_status: StampStatus,
    pub timestamp: Timestamp,
    #[serde(default)]
    pub profile: VerifyProfile,
    pub checks: CheckSummary,
    #[serde(default)]
    pub artifacts: Vec<VerifiedArtifact>,
    #[serde(default)]
    pub benchmarks: Vec<BenchmarkResult>,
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
    pub lang: Option<String>,
    pub base_ref: Option<String>,
    pub scan_all_tests: bool,
    pub scan_all_policy: bool,
    pub profile: VerifyProfile,
    pub update_baselines: bool,
}

/// Result of single-pass diff policy and AST anti-tautology checks (no build/test execution).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FastLintReport {
    pub files_checked: usize,
    pub policy_violations: Vec<PolicyViolation>,
    pub test_lint_violations: Vec<TestLintViolation>,
}

impl FastLintReport {
    pub fn is_clean(&self) -> bool {
        self.policy_violations.is_empty() && self.test_lint_violations.is_empty()
    }
}
