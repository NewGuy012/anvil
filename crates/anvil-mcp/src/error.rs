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
            McpServerError::Intent(anvil_intent::IntentError::InvalidInput(msg)) => {
                ErrorData::invalid_params(msg, None)
            }
            McpServerError::Intent(anvil_intent::IntentError::TaskNotFound(id)) => {
                ErrorData::invalid_params(format!("task not found: {id}"), None)
            }
            McpServerError::Intent(anvil_intent::IntentError::FindingNotFound(id)) => {
                ErrorData::invalid_params(format!("finding not found: {id}"), None)
            }
            McpServerError::Git(anvil_git::GitError::PathLeaseViolation { .. }) => {
                ErrorData::invalid_params(err.to_string(), None)
            }
            other => ErrorData::internal_error(other.to_string(), None),
        }
    }
}

pub type Result<T> = std::result::Result<T, McpServerError>;
