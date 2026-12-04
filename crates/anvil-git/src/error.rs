use thiserror::Error;

/// Errors returned by `anvil-git` operations.
#[derive(Debug, Error)]
pub enum GitError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("git error: {0}")]
    GitCommand(String),

    #[error("intent store error: {0}")]
    Intent(#[from] anvil_intent::IntentError),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("worktree already exists for task '{0}'")]
    WorktreeExists(String),

    #[error("worktree not found for task '{0}'")]
    WorktreeNotFound(String),

    #[error("invalid path '{0}': {1}")]
    InvalidPath(String, String),

    #[error(
        "path lease violation for task '{task_id}': '{path}' is outside owned_paths {owned_paths:?}"
    )]
    PathLeaseViolation {
        task_id: String,
        path: String,
        owned_paths: Vec<String>,
    },

    #[error("policy violation ({rule}) at '{path}': {detail}")]
    PolicyViolation {
        rule: String,
        path: String,
        detail: String,
    },

    #[error("patch conflict: {0}")]
    PatchConflict(String),
}

pub type Result<T> = std::result::Result<T, GitError>;
