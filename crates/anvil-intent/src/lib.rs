//! Local SQLite + JSONL intent tracker and task-scale router for `anvil`.

pub mod error;
pub mod glob;
pub mod model;
pub mod policy;
pub mod process;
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
    AgentBackendSpec, BUILTIN_AGENT_PRESET_NAMES, BenchmarkSpec, CommentGuardConfig,
    CompiledMarkdownGuard, CustomVerifyStep, FeatureSpec, MAX_POLICY_BYTES,
    MAX_WORKER_CONFIG_BYTES, MarkdownGuardConfig, RepoPolicy, StopHookConfig, StopHookMode,
    StructuralRule, TrustZonesConfig, VerifyCommandSpec, VerifyProfile, WorkerConfig,
    builtin_agent_preset, is_markdown_path, load_repo_policy, load_worker_config,
    merge_feature_paths, parse_repo_policy_str, read_bounded_bytes, read_bounded_file,
    reject_if_symlink, resolve_feature, save_worker_config, update_repo_policy,
    validate_repo_policy, validate_worker_config,
};
pub use process::{DEFAULT_MAX_OUTPUT_BYTES, ProcessOutput, ProcessRequest, run_command_bounded};
pub use router::{route_task, route_task_with_policy, suggest_tier};
pub use store::{
    IntentStore, clean_opt_text, ensure_dir_no_symlink, lexical_clean, safe_rel_path,
    shell_quote_posix, validate_rel_path_syntax, validate_safe_token, validate_task_id,
    write_atomic, write_safe_under_root,
};
pub use time::Timestamp;
