use std::path::Path;

use anvil_git::try_head_sha;
use anvil_intent::{
    Finding, FindingStatus, IntentStore, OpenFindingInput,
};

use crate::error::Result;

/// Opens a new SARIF-lite adversarial finding in `.anvil/state.db` + `.anvil/events.jsonl`.
pub fn finding_open(workspace_root: impl AsRef<Path>, input: OpenFindingInput) -> Result<Finding> {
    let store = IntentStore::open(workspace_root)?;
    Ok(store.open_finding(input)?)
}

/// Lists adversarial findings, optionally filtered by `task_id` and `open_only`.
pub fn finding_list(
    workspace_root: impl AsRef<Path>,
    task_id: Option<&str>,
    open_only: bool,
) -> Result<Vec<Finding>> {
    let store = IntentStore::open_readonly(workspace_root)?;
    Ok(store.list_findings(task_id, open_only)?)
}

/// Resolves (or marks `wont_fix`) an adversarial finding, defaulting `resolved_sha` to `HEAD`.
pub fn finding_resolve(
    workspace_root: impl AsRef<Path>,
    id: &str,
    status: FindingStatus,
    resolved_sha: Option<String>,
    resolution_note: Option<String>,
) -> Result<Finding> {
    let root = workspace_root.as_ref();
    let sha = match resolved_sha {
        Some(s) if !s.trim().is_empty() => Some(s),
        _ => try_head_sha(root)?,
    };
    let store = IntentStore::open(root)?;
    Ok(store.resolve_finding(id, status, sha, resolution_note)?)
}
