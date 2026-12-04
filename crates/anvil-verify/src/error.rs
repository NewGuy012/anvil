use thiserror::Error;

/// Errors returned by `anvil-verify` operations.
#[derive(Debug, Error)]
pub enum VerifyError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("git error: {0}")]
    Git(#[from] anvil_git::GitError),

    #[error("intent store error: {0}")]
    Intent(#[from] anvil_intent::IntentError),

    #[error("context error: {0}")]
    Ctx(#[from] anvil_ctx::CtxError),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("tree-sitter error: {0}")]
    TreeSitter(String),

    #[error("command execution error: {0}")]
    Command(String),
}

pub type Result<T> = std::result::Result<T, VerifyError>;
