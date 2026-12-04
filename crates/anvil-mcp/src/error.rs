use thiserror::Error;

/// Typed errors returned by `anvil-mcp` server handlers and stdio JSON-RPC transport.
#[derive(Debug, Error)]
pub enum McpServerError {
    #[error("intent error: {0}")]
    Intent(#[from] anvil_intent::IntentError),

    #[error("git error: {0}")]
    Git(#[from] anvil_git::GitError),

    #[error("context error: {0}")]
    Ctx(#[from] anvil_ctx::CtxError),

    #[error("verify error: {0}")]
    Verify(#[from] anvil_verify::VerifyError),

    #[error("review error: {0}")]
    Review(#[from] anvil_review::ReviewError),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl McpServerError {
    /// Maps typed crate errors into JSON-RPC 2.0 `(code, message)` pairs (`-32602` invalid params vs `-32603` internal).
    pub fn rpc_code(&self) -> i64 {
        match self {
            Self::Intent(
                anvil_intent::IntentError::InvalidInput(_)
                | anvil_intent::IntentError::TaskNotFound(_)
                | anvil_intent::IntentError::FindingNotFound(_)
                | anvil_intent::IntentError::ReviewJobNotFound(_)
                | anvil_intent::IntentError::LearningNotFound(_),
            )
            | Self::Git(
                anvil_git::GitError::InvalidPath(_, _)
                | anvil_git::GitError::WorktreeNotFound(_)
                | anvil_git::GitError::WorktreeExists(_)
                | anvil_git::GitError::PathLeaseViolation { .. }
                | anvil_git::GitError::PatchConflict(_)
                | anvil_git::GitError::Intent(_),
            )
            | Self::Ctx(anvil_ctx::CtxError::InvalidInput(_) | anvil_ctx::CtxError::Intent(_))
            | Self::Verify(
                anvil_verify::VerifyError::Intent(_) | anvil_verify::VerifyError::Command(_),
            )
            | Self::Review(
                anvil_review::ReviewError::InvalidInput(_)
                | anvil_review::ReviewError::Intent(_)
                | anvil_review::ReviewError::Git(_)
                | anvil_review::ReviewError::Ctx(_),
            )
            | Self::Json(_) => -32602,
            _ => -32603,
        }
    }
}

pub type Result<T> = std::result::Result<T, McpServerError>;
