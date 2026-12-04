//! Official Rust MCP SDK (rmcp) stdio server with read-only tool filtering for `anvil`.

pub mod error;
pub mod params;
pub mod server;

pub use error::{McpServerError, Result};
pub use server::{AnvilMcpServer, McpAccessMode};
