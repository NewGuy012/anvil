use thiserror::Error;

/// Errors returned by `anvil-intent` operations.
#[derive(Debug, Error)]
pub enum IntentError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("task not found: {0}")]
    TaskNotFound(String),

    #[error("finding not found: {0}")]
    FindingNotFound(String),

    #[error("review job not found: {0}")]
    ReviewJobNotFound(String),

    #[error("learning rule not found: {0}")]
    LearningNotFound(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),
}

pub type Result<T> = std::result::Result<T, IntentError>;
