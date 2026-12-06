//! Local SQLite + JSONL intent tracker and task-scale router for `anvil`.

pub mod error;
pub mod glob;
pub mod model;
pub mod policy;
pub mod review_store;
pub mod router;
pub mod store;
pub mod time;

pub use error::{IntentError, Result};
pub use glob::GlobMatcher;
pub use model::{
    AnvilStats, AttentionState, CompleteReviewJobInput, CreateLearningInput, CreateTaskInput,
    EnqueueReviewJobInput, Finding, FindingCategory, FindingComment, FindingConfidence,
    FindingSeverity, FindingStatus, GuidelineCheck, GuidelineCheckStatus, IntentEvent,
    LearningRule, ListTasksFilter, OpenFindingInput, RecordVerifyRunInput, ReviewJob,
    ReviewJobStatus, ReviewVerdict, RiskLevel, ScaleRoute, Task, TaskCard, TaskMode, TaskStats,
    TaskStatus, TaskTier, UpdateTaskInput, VerifyRunRecord, WalkthroughFile,
};
pub use policy::{
    AgentBackendSpec, BenchmarkSpec, CommentGuardConfig, CustomVerifyStep, FeatureSpec,
    MAX_POLICY_BYTES, MAX_WORKER_CONFIG_BYTES, MarkdownGuardConfig, RepoPolicy, StructuralRule,
    TrustZonesConfig, VerifyCommandSpec, VerifyProfile, WorkerConfig, load_repo_policy,
    load_worker_config, parse_repo_policy_str, read_bounded_file, reject_if_symlink,
    resolve_feature, validate_repo_policy,
};
pub use router::{route_task, route_task_with_policy, suggest_tier};
pub use store::{
    IntentStore, clean_opt_text, lexical_clean, safe_rel_path, validate_rel_path_syntax,
    validate_task_id, write_atomic,
};
pub use time::Timestamp;
