//! Local SQLite + JSONL intent tracker and task-scale router for `anvil`.

pub mod error;
pub mod glob;
pub mod model;
pub mod review_store;
pub mod router;
pub mod store;
pub mod time;

pub use error::{IntentError, Result};
pub use glob::GlobMatcher;
pub use model::{
    AnvilStats, AttentionState, CompleteReviewJobInput, CreateLearningInput, CreateTaskInput,
    EnqueueReviewJobInput, Finding, FindingCategory, FindingComment, FindingConfidence,
    FindingSeverity, FindingStatus, IntentEvent, LearningRule, ListTasksFilter, OpenFindingInput,
    RecordVerifyRunInput, ReviewJob, ReviewJobStatus, ReviewVerdict, RiskLevel, ScaleRoute, Task,
    TaskCard, TaskMode, TaskStats, TaskStatus, TaskTier, UpdateTaskInput, VerifyRunRecord,
    WalkthroughFile,
};
pub use router::{route_task, suggest_tier};
pub use store::{
    IntentStore, lexical_clean, safe_rel_path, validate_rel_path_syntax, validate_task_id,
    write_atomic,
};
pub use time::Timestamp;
