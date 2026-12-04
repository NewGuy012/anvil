use std::path::Path;

use anvil_git::{resolve_task_root, try_head_sha};
use anvil_intent::{
    Finding, FindingStatus, IntentError, IntentStore, OpenFindingInput, Task,
};
use anvil_verify::{StampStatus, verify_status};

use crate::error::{Result, ReviewError};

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

/// Closes a task after checking live HEAD-stamped verification and zero open findings (unless `force`).
pub fn task_close(
    workspace_root: impl AsRef<Path>,
    id: &str,
    evidence: &str,
    force: bool,
) -> Result<Task> {
    let root = workspace_root.as_ref();
    let target_root = resolve_task_root(root, Some(id));
    let head_sha = try_head_sha(&target_root)?;
    if !force {
        let status = verify_status(root, Some(id))?;
        if !status.clean_stamp || status.stamp_status != StampStatus::Clean {
            return Err(ReviewError::Intent(IntentError::InvalidInput(format!(
                "cannot close '{id}': HEAD verification is {:?} (run `anvil verify` or pass --force)",
                status.stamp_status
            ))));
        }
    }
    let store = IntentStore::open(root)?;
    Ok(store.close_task(id, head_sha, evidence, force)?)
}
