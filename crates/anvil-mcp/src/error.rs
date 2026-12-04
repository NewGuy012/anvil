use rmcp::ErrorData;
use thiserror::Error;

/// Typed errors returned by `anvil-mcp` server handlers and transport runner.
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

    #[error("blocking task join error: {0}")]
    Join(#[from] tokio::task::JoinError),

    #[error("MCP transport error: {0}")]
    Transport(String),
}

impl From<McpServerError> for ErrorData {
    fn from(err: McpServerError) -> Self {
        match err {
            McpServerError::Intent(
                anvil_intent::IntentError::InvalidInput(_)
                | anvil_intent::IntentError::TaskNotFound(_)
                | anvil_intent::IntentError::FindingNotFound(_)
                | anvil_intent::IntentError::ReviewJobNotFound(_)
                | anvil_intent::IntentError::LearningNotFound(_),
            )
            | McpServerError::Git(
                anvil_git::GitError::InvalidPath(_, _)
                | anvil_git::GitError::WorktreeNotFound(_)
                | anvil_git::GitError::WorktreeExists(_)
                | anvil_git::GitError::PathLeaseViolation { .. }
                | anvil_git::GitError::PatchConflict(_)
                | anvil_git::GitError::Intent(_),
            )
            | McpServerError::Ctx(
                anvil_ctx::CtxError::InvalidInput(_) | anvil_ctx::CtxError::Glob(_),
            )
            | McpServerError::Verify(
                anvil_verify::VerifyError::Intent(_) | anvil_verify::VerifyError::Command(_),
            )
            | McpServerError::Review(
                anvil_review::ReviewError::InvalidInput(_)
                | anvil_review::ReviewError::Intent(_)
                | anvil_review::ReviewError::Git(_)
                | anvil_review::ReviewError::Ctx(_)
                | anvil_review::ReviewError::Glob(_),
            ) => ErrorData::invalid_params(err.to_string(), None),
            other => ErrorData::internal_error(other.to_string(), None),
        }
    }
}

pub type Result<T> = std::result::Result<T, McpServerError>;
