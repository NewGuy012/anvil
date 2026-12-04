//! Tree-sitter AST symbol map, XML context packer, and untrusted data fencer for `anvil`.

pub mod error;
pub mod fence;
pub mod packer;
pub mod review_ctx;

pub use error::{CtxError, Result};
pub use fence::{FencedData, ctx_fence};
pub use packer::{FeatureContext, PackOptions, PackResult, ctx_pack};
pub use review_ctx::{
    BlastRadiusFile, EnclosingItem, ReviewContext, ReviewContextOptions, build_review_context,
    new_rust_parser, visit_ast,
};
