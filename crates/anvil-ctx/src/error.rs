use thiserror::Error;

/// Errors returned by `anvil-ctx` operations.
#[derive(Debug, Error)]
pub enum CtxError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("ignore walk error: {0}")]
    Ignore(#[from] ignore::Error),

    #[error("glob pattern error: {0}")]
    Glob(#[from] globset::Error),

    #[error("tree-sitter language error: {0}")]
    TreeSitter(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),
}

pub type Result<T> = std::result::Result<T, CtxError>;
