//! Library modules supporting the `anvil` CLI binary and interactive TUI command center.

pub mod statusline;
#[cfg(feature = "tui")]
pub mod tui;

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
