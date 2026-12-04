//! Lightweight synchronous stdio JSON-RPC 2.0 MCP server with access-mode tool filtering for `anvil`.

pub mod error;
pub mod params;
pub mod server;

pub use error::{McpServerError, Result};
pub use server::{AnvilMcpServer, McpAccessMode};
