use std::path::Path;

use anvil_git::{
    compute_diff, compute_lines_blake3, default_base_ref, resolve_task_root, try_head_sha,
};
use anvil_intent::{
    Finding, FindingStatus, GlobMatcher, IntentError, IntentStore, OpenFindingInput, Task,
    TaskTier, load_repo_policy,
};
use anvil_verify::{StampStatus, verify_status};

use crate::error::{Result, ReviewError};

/// Opens a new SARIF-lite adversarial finding in `.anvil/state.db`, auto-computing `hunk_hash` when omitted.
pub fn finding_open(workspace_root: impl AsRef<Path>, input: OpenFindingInput) -> Result<Finding> {
    let root = workspace_root.as_ref();
    let store = IntentStore::open(root)?;
    open_finding_in_store(&store, root, input)
}

pub(crate) fn open_finding_in_store(
    store: &IntentStore,
    workspace_root: &Path,
    mut input: OpenFindingInput,
) -> Result<Finding> {
    if input.hunk_hash.is_none()
        && let Some(l) = input.line.filter(|&l| l > 0)
    {
        let target_root = resolve_task_root(workspace_root, input.task_id.as_deref());
        input.hunk_hash = compute_lines_blake3(&target_root, &input.file, l, input.line_end)
            .ok()
            .flatten();
    }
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
    let store = IntentStore::open(root)?;
    if !force {
        let task = store.get_task(id)?;
        let status = verify_status(root, Some(id))?;
        if !status.clean_stamp || status.stamp_status != StampStatus::Clean {
            return Err(ReviewError::Intent(IntentError::InvalidInput(format!(
                "cannot close '{id}': HEAD verification is {:?} (run `anvil verify` or pass --force)",
                status.stamp_status
            ))));
        }
        if task.tier == TaskTier::Arch
            && let Some(policy) = load_repo_policy(&target_root)?
        {
            let required_steps: Vec<_> = policy
                .verify_steps
                .iter()
                .filter(|s| s.kind == "formal" || s.kind == "runtime")
                .collect();
            if !required_steps.is_empty() {
                let mut touched: Vec<String> = task.owned_paths.clone();
                if let Ok(base_ref) = default_base_ref(&target_root)
                    && let Ok(diff) = compute_diff(&target_root, base_ref.as_deref(), false)
                {
                    touched.extend(diff.changed_files);
                }
                for step in required_steps {
                    let triggered = if step.trigger_paths.is_empty() {
                        true
                    } else {
                        let matcher = GlobMatcher::compile(&step.trigger_paths)?;
                        touched.iter().any(|p| matcher.is_match(p))
                    };
                    if triggered
                        && !status
                            .checks
                            .steps
                            .iter()
                            .any(|s| s.label == step.name && s.kind == step.kind && s.passed)
                    {
                        return Err(ReviewError::Intent(IntentError::InvalidInput(format!(
                            "cannot close Arch task '{id}': required {} verify_step `{}` did not pass in current HEAD verify stamp (run `anvil verify --profile release` or pass --force)",
                            step.kind, step.name
                        ))));
                    }
                }
            }
        }
    }
    Ok(store.close_task(id, head_sha, evidence, force)?)
}
