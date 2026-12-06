use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

use anvil_git::{git_status_snapshot, resolve_task_root};
use anvil_intent::{AttentionState, IntentStore, ReviewJobStatus};
use anvil_verify::{StampStatus, verify_status};
use anyhow::Result;
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
struct SessionInput {
    #[serde(default)]
    workspace_root: Option<String>,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
}

/// Renders `[task-id | tier | worktree | HEAD: verified/dirty | open findings]` from stdin session JSON.
pub fn render_statusline(cli_workspace: &Path, explicit_task: Option<&str>) -> Result<String> {
    let raw = if !io::stdin().is_terminal() {
        crate::read_stdin_bounded(64 * 1024, "statusline").unwrap_or_default()
    } else {
        String::new()
    };
    render_statusline_from_str(cli_workspace, explicit_task, &raw)
}

/// Core statusline formatter separated for deterministic testing without stdin pipes.
fn render_statusline_from_str(
    cli_workspace: &Path,
    explicit_task: Option<&str>,
    stdin_json: &str,
) -> Result<String> {
    let session: SessionInput = if stdin_json.trim().is_empty() {
        SessionInput::default()
    } else {
        serde_json::from_str(stdin_json).unwrap_or_default()
    };

    let workspace = resolve_workspace(cli_workspace, &session);
    let store = IntentStore::open_readonly(&workspace)?;

    let target_task_id = explicit_task.map(str::to_string).or(session.task_id);
    let active_task = store
        .resolve_active_task(target_task_id.as_deref())
        .ok()
        .flatten();

    let (task_label, tier_label, worktree_label, task_id_opt, att_badge) = match active_task {
        Some(t) => {
            let wt = t
                .worktree_path
                .clone()
                .or(t.branch.clone())
                .unwrap_or_else(|| "main-wt".to_string());
            let att = match t.attention {
                AttentionState::NeedsHuman => " | !HUMAN",
                AttentionState::NeedsAgent => " | !AGENT",
                AttentionState::None => "",
            };
            (t.id.clone(), t.tier.to_string(), wt, Some(t.id), att)
        }
        None => (
            "no-task".to_string(),
            "-".to_string(),
            "main-wt".to_string(),
            None,
            "",
        ),
    };

    let target_root = resolve_task_root(&workspace, task_id_opt.as_deref());
    let git_snap = git_status_snapshot(&target_root).ok();
    let branch_or_wt = if worktree_label == "main-wt" {
        git_snap
            .as_ref()
            .and_then(|g| g.branch.clone())
            .unwrap_or(worktree_label)
    } else {
        worktree_label
    };

    let verify = verify_status(&workspace, task_id_opt.as_deref()).ok();
    let is_git_clean = git_snap.as_ref().map(|g| g.clean).unwrap_or(false);
    let head_short = verify
        .as_ref()
        .map(|v| v.head_sha.chars().take(7).collect::<String>())
        .or_else(|| {
            git_snap
                .as_ref()
                .and_then(|g| g.head_sha.as_ref().map(|s| s.chars().take(7).collect()))
        })
        .unwrap_or_else(|| "unborn".to_string());

    let head_state = match verify.as_ref() {
        Some(v) if v.clean_stamp && v.stamp_status == StampStatus::Clean && is_git_clean => {
            format!("verified ({head_short})")
        }
        Some(v) if v.clean_stamp && v.stamp_status == StampStatus::Clean => {
            format!("verified-wt ({head_short})")
        }
        _ => format!("dirty ({head_short})"),
    };

    let open_findings = store
        .list_findings(task_id_opt.as_deref(), true)
        .map(|f| f.len())
        .unwrap_or(0);

    let rev_badge = match store.list_review_jobs(task_id_opt.as_deref(), None) {
        Ok(jobs) if !jobs.is_empty() => {
            let pending = jobs
                .iter()
                .filter(|j| {
                    matches!(
                        j.status,
                        ReviewJobStatus::Pending | ReviewJobStatus::Running
                    )
                })
                .count();
            if pending > 0 {
                format!(" | rev: {pending} pending")
            } else if let Some(latest) =
                jobs.iter().find(|j| j.status == ReviewJobStatus::Completed)
                && let Some(verdict) = latest.verdict
            {
                format!(" | rev: {verdict}")
            } else {
                String::new()
            }
        }
        _ => String::new(),
    };

    Ok(format!(
        "[{task_label} | {tier_label} | {branch_or_wt} | HEAD: {head_state} | {open_findings} open findings{rev_badge}{att_badge}]"
    ))
}

fn resolve_workspace(cli_workspace: &Path, session: &SessionInput) -> PathBuf {
    if cli_workspace != Path::new(".") {
        return cli_workspace.to_path_buf();
    }
    for candidate in [&session.workspace_root, &session.workspace, &session.cwd] {
        if let Some(p) = candidate
            && !p.trim().is_empty()
        {
            return PathBuf::from(p);
        }
    }
    cli_workspace.to_path_buf()
}
