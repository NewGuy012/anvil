//! Library modules supporting the `anvil` CLI binary and interactive TUI command center.

use std::path::{Path, PathBuf};

pub mod hook;
pub mod plugin;
pub mod statusline;
#[cfg(feature = "tui")]
pub mod tui;

/// Resolves the active workspace path from CLI `--workspace` override or Antigravity JSON payload fields.
pub fn resolve_session_workspace(
    cli_workspace: &Path,
    cwd: Option<&str>,
    workspace_paths: &[String],
    workspace_root: Option<&str>,
    workspace: Option<&str>,
) -> PathBuf {
    if cli_workspace != Path::new(".") {
        return cli_workspace.to_path_buf();
    }
    for candidate in [
        cwd,
        workspace_paths.first().map(String::as_str),
        workspace_root,
        workspace,
    ] {
        if let Some(p) = candidate
            && !p.trim().is_empty()
        {
            return PathBuf::from(p);
        }
    }
    std::env::current_dir().unwrap_or_else(|_| cli_workspace.to_path_buf())
}

/// Reads up to `max_bytes` UTF-8 text from stdin, failing if input exceeds the cap.
pub fn read_stdin_bounded(max_bytes: usize, label: &str) -> anyhow::Result<String> {
    use std::io::Read;

    let mut buf = Vec::new();
    let take_limit = (max_bytes as u64).saturating_add(1);
    std::io::stdin().take(take_limit).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        anyhow::bail!("{label} stdin input exceeds {max_bytes} byte limit");
    }
    String::from_utf8(buf).map_err(|e| anyhow::anyhow!("{label} stdin is not valid UTF-8: {e}"))
}
