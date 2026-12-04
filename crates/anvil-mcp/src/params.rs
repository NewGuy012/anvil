use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
pub struct IntentListParams {
    /// Optional status filter: open, in_progress, blocked, in_review, done, cancelled.
    pub status: Option<String>,
    /// Optional tier filter: quick, standard, arch.
    pub tier: Option<String>,
    /// Optional mode filter: read_only, implement.
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct IntentGetCardParams {
    /// Task ID (e.g. ANV-1).
    pub id: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct IntentCreateParams {
    /// Optional custom slug ID.
    pub id: Option<String>,
    /// Concise task title.
    pub title: String,
    /// Task description and scope.
    pub description: Option<String>,
    /// Task scale tier: quick, standard, or arch (auto-routed if omitted).
    pub tier: Option<String>,
    /// Execution mode: read_only or implement (defaults to implement).
    pub mode: Option<String>,
    /// Measurable acceptance criteria.
    pub acceptance_criteria: Option<Vec<String>>,
    /// Optional owned path globs for parallel isolation.
    pub owned_paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct IntentUpdateParams {
    /// Task ID to update.
    pub id: String,
    /// Optional optimistic concurrency revision check.
    pub expected_revision: Option<i64>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub tier: Option<String>,
    pub mode: Option<String>,
    pub status: Option<String>,
    pub acceptance_criteria: Option<Vec<String>>,
    pub owned_paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct IntentClaimParams {
    pub id: String,
    /// Worker or agent claiming the task.
    pub actor: String,
    /// Lease duration in seconds (default 1800).
    pub ttl_secs: Option<u64>,
    pub if_unowned: Option<bool>,
    pub force: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct IntentHandoffParams {
    pub id: String,
    /// Structured summary for the next human or agent.
    pub note: String,
    /// Attention state: needs_human (default), needs_agent, or none.
    pub attention: Option<String>,
    pub attention_msg: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct IntentCloseParams {
    pub id: String,
    /// Verification proof summary.
    pub evidence: String,
    pub force: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct WorktreeOpenParams {
    /// Task ID to bind this isolated Git worktree to.
    pub task_id: String,
    /// Optional branch name (defaults to `anvil/<task_id>`).
    pub branch: Option<String>,
    /// Optional owned path globs restricting edits in this worktree.
    pub owned_paths: Option<Vec<String>>,
    /// Optional base Git ref (defaults to HEAD).
    pub base_ref: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct WorktreeCloseParams {
    pub task_id: String,
    pub delete_branch: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
pub struct CtxPackParams {
    /// Scoped subdirectories or globs relative to workspace root.
    pub scope_paths: Option<Vec<String>>,
    /// Targeted files whose full source should be included alongside the AST symbol map.
    pub target_files: Option<Vec<String>>,
    /// Include non-pub items in the symbol map (default false).
    pub include_private: Option<bool>,
    /// Optional byte budget cap on packed XML.
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct CtxFenceParams {
    /// Origin label (e.g. github_issue, ci_log, user_paste).
    pub source: String,
    /// Optional item label or identifier.
    pub label: Option<String>,
    /// Untrusted raw text to wrap in `<quoted_data>`.
    pub text: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
pub struct VerifyParams {
    /// Optional task ID (verifies the task's worktree if open and records per-task stats).
    pub task_id: Option<String>,
    /// Optional Cargo package scope (`-p <package>`).
    pub package: Option<String>,
    /// Optional toolchain language override (`rust`, `python`, `typescript`); auto-detected if omitted.
    pub lang: Option<String>,
    /// Base ref for AST anti-tautology diff scanning.
    pub base_ref: Option<String>,
    /// Scan all tests in the repository instead of only diff-modified tests.
    pub scan_all_tests: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
pub struct VerifyStatusParams {
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct FindingOpenParams {
    pub task_id: Option<String>,
    /// Severity: critical, high, medium, low, info.
    pub severity: String,
    /// Relative file path where the issue exists.
    pub file: String,
    /// Optional 1-based start line number.
    pub line: Option<u32>,
    /// Optional 1-based inclusive end line number.
    pub line_end: Option<u32>,
    /// Category: bug, security, concurrency, error_handling, performance, test_gap, design, nitpick.
    pub category: Option<String>,
    /// Confidence: high, medium, low.
    pub confidence: Option<String>,
    /// Failure mechanism / bug description.
    pub mechanism: String,
    /// Optional deterministic reproduction command.
    pub repro_cmd: Option<String>,
    /// Optional replacement snippet for line..=line_end.
    pub suggested_patch: Option<String>,
    /// Optional commit SHA reviewed.
    pub commit_sha: Option<String>,
    /// Optional parent review job ID.
    pub review_job_id: Option<String>,
    /// Reviewer model family that identified the issue (e.g. claude, gemini, gpt-oss).
    pub reviewer_model: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
pub struct FindingListParams {
    pub task_id: Option<String>,
    pub open_only: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct FindingResolveParams {
    pub id: String,
    /// Resolution status: resolved (default) or wont_fix.
    pub status: Option<String>,
    /// Commit SHA resolving the finding (defaults to current HEAD).
    pub resolved_sha: Option<String>,
    pub resolution_note: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct FindingCommentParams {
    pub finding_id: String,
    /// Author label (e.g. reviewer, developer, agent).
    pub author: String,
    pub body: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct FindingCommentListParams {
    pub finding_id: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
pub struct FindingCompactParams {
    pub task_id: Option<String>,
    pub dry_run: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct FindingApplyParams {
    pub finding_id: String,
    /// Resolve the finding immediately after applying its suggested_patch (default true).
    pub resolve_after: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
pub struct ReviewPackParams {
    pub task_id: Option<String>,
    pub commit_sha: Option<String>,
    pub base_ref: Option<String>,
    /// Review type or lens: standard, security, design, tests, duplication, complexity, exhaustive, panel, or custom type.
    pub review_type: Option<String>,
    pub include_workdir: Option<bool>,
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ReviewIngestParams {
    pub job_id: Option<String>,
    pub task_id: Option<String>,
    pub commit_sha: Option<String>,
    pub base_ref: Option<String>,
    pub review_type: Option<String>,
    pub agent_backend: Option<String>,
    pub prompt_hash: Option<String>,
    /// One or more JSON payloads emitted by single or panel reviewers.
    pub panel_outputs: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
pub struct ReviewStatusParams {
    pub task_id: Option<String>,
    /// Filter by status: pending, running, completed, failed, superseded.
    pub status: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
pub struct ReviewInsightsParams {
    pub min_occurrences: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
pub struct LearningListParams {
    pub active_only: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct LearningAddParams {
    /// Glob pattern targeting files (e.g. `crates/anvil-cli/**`).
    pub path_glob: String,
    /// Substring or mechanism pattern to match/suppress.
    pub pattern: String,
    pub rationale: String,
    pub source_finding_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct LearningRemoveParams {
    pub id: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, Default)]
pub struct PrBundleParams {
    pub task_id: Option<String>,
    pub base_ref: Option<String>,
    pub with_walkthrough: Option<bool>,
}
