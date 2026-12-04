//! Tree-sitter AST symbol map, XML context packer, and untrusted data fencer for `anvil`.

pub mod error;
pub mod fence;
pub mod packer;

pub use error::{CtxError, Result};
pub use fence::{FencedData, ctx_fence};
pub use packer::{PackOptions, PackResult, ctx_pack};
