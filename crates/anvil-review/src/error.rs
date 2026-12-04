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
}

pub type Result<T> = std::result::Result<T, ReviewError>;
