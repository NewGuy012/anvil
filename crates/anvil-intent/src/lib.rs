//! Local SQLite + JSONL intent tracker and task-scale router for `anvil`.

pub mod error;
pub mod model;
pub mod router;
pub mod store;

pub use error::{IntentError, Result};
pub use model::{
    AnvilStats, AttentionState, CreateTaskInput, Finding, FindingSeverity, FindingStatus,
    IntentEvent, ListTasksFilter, OpenFindingInput, RecordVerifyRunInput, ScaleRoute, Task,
    TaskCard, TaskMode, TaskStats, TaskStatus, TaskTier, UpdateTaskInput, VerifyRunRecord,
};
pub use router::{route_task, suggest_tier};
pub use store::{IntentStore, validate_task_id, write_atomic};
