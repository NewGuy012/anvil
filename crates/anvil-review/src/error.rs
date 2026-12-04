use thiserror::Error;

/// Errors returned by `anvil-review` operations.
#[derive(Debug, Error)]
pub enum ReviewError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("intent store error: {0}")]
    Intent(#[from] anvil_intent::IntentError),

    #[error("git error: {0}")]
    Git(#[from] anvil_git::GitError),

    #[error("verify error: {0}")]
    Verify(#[from] anvil_verify::VerifyError),

    #[error("context error: {0}")]
    Ctx(#[from] anvil_ctx::CtxError),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("glob pattern error: {0}")]
    Glob(#[from] globset::Error),

    #[error("invalid review input: {0}")]
    InvalidInput(String),

    #[error("review worker failed: {0}")]
    WorkerFailed(String),
}

pub type Result<T> = std::result::Result<T, ReviewError>;
