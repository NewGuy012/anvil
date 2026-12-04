use std::fs;
use std::path::Path;

use anvil_git::{apply_line_patch, compute_lines_blake3, resolve_task_root, try_head_sha};
use anvil_intent::{Finding, FindingComment, FindingStatus, IntentStore};
use serde::{Deserialize, Serialize};

use crate::error::{Result, ReviewError};
use crate::ingest::{lines_overlap, token_jaccard};

/// Outcome recorded for a single open finding during `anvil finding compact`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactActionKind {
    StillOpen,
    LineReanchored,
    ResolvedMissingFile,
    AlreadyPatched,
    DuplicateMerged,
    NeedsVerifyStaleHunk,
}

/// Per-finding trace emitted by `compact_findings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactEntry {
    pub finding_id: String,
    pub file: String,
    pub action: CompactActionKind,
    pub detail: String,
}

/// Summary report returned by `compact_findings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactReport {
    pub dry_run: bool,
    pub checked: usize,
    pub resolved: usize,
    pub reanchored: usize,
    pub duplicates_merged: usize,
    pub stale_flagged: usize,
    pub actions: Vec<CompactEntry>,
}

/// Appends a discussion or rebuttal comment to an adversarial finding.
pub fn finding_comment(
    workspace_root: impl AsRef<Path>,
    finding_id: &str,
    author: &str,
    body: &str,
) -> Result<FindingComment> {
    let store = IntentStore::open(workspace_root)?;
    Ok(store.add_finding_comment(finding_id, author, body)?)
}

/// Lists chronological comments attached to an adversarial finding.
pub fn finding_comment_list(
    workspace_root: impl AsRef<Path>,
    finding_id: &str,
) -> Result<Vec<FindingComment>> {
    let store = IntentStore::open_readonly(workspace_root)?;
    Ok(store.list_finding_comments(finding_id)?)
}

/// Applies a finding's `suggested_patch` inside the task lease and optionally marks it resolved.
pub fn apply_finding_patch(
    workspace_root: impl AsRef<Path>,
    finding_id: &str,
    resolve_after: bool,
) -> Result<Finding> {
    let root = workspace_root.as_ref();
    let store = IntentStore::open(root)?;
    let finding = store.get_finding(finding_id)?;

    let patch = finding.suggested_patch.as_deref().ok_or_else(|| {
        ReviewError::InvalidInput(format!("finding '{finding_id}' has no suggested_patch"))
    })?;
    let line_start = finding.line.ok_or_else(|| {
        ReviewError::InvalidInput(format!("finding '{finding_id}' has no line anchor"))
    })?;

    let task_id = finding.task_id.as_deref();
    apply_line_patch(
        root,
        task_id,
        &finding.file,
        line_start,
        finding.line_end,
        finding.hunk_hash.as_deref(),
        patch,
    )?;

    if resolve_after {
        let target_root = resolve_task_root(root, task_id);
        let sha = try_head_sha(&target_root)?;
        Ok(store.resolve_finding(
            &finding.id,
            FindingStatus::Resolved,
            sha,
            Some("Applied suggested_patch via anvil".to_string()),
        )?)
    } else {
        Ok(store.get_finding(&finding.id)?)
    }
}

/// Verifies open findings against current `HEAD`/worktree, prunes resolved or duplicate entries,
/// and re-anchors line numbers when code shifted without invalidating the hunk.
pub fn compact_findings(
    workspace_root: impl AsRef<Path>,
    task_id: Option<&str>,
    dry_run: bool,
) -> Result<CompactReport> {
    let root = workspace_root.as_ref();
    let store = if dry_run {
        IntentStore::open_readonly(root)?
    } else {
        IntentStore::open(root)?
    };
    let open = store.list_findings(task_id, true)?;
    let checked = open.len();

    let mut actions = Vec::with_capacity(checked);
    let mut kept: Vec<Finding> = Vec::new();
    let mut resolved = 0usize;
    let mut reanchored = 0usize;
    let mut duplicates_merged = 0usize;
    let mut stale_flagged = 0usize;

    for f in open {
        let target_root = resolve_task_root(root, f.task_id.as_deref().or(task_id));
        let head_sha = try_head_sha(&target_root)?;

        // 1. Consolidate duplicates against already-kept open findings.
        if let Some(primary) = kept.iter().find(|k| {
            k.file == f.file
                && lines_overlap(k.line, k.line_end, f.line, f.line_end, 3)
                && token_jaccard(&k.mechanism, &f.mechanism) >= 0.65
        }) {
            duplicates_merged += 1;
            resolved += 1;
            if !dry_run {
                store.resolve_finding(
                    &f.id,
                    FindingStatus::Resolved,
                    head_sha,
                    Some(format!("Consolidated duplicate of {}", primary.id)),
                )?;
            }
            actions.push(CompactEntry {
                finding_id: f.id,
                file: f.file,
                action: CompactActionKind::DuplicateMerged,
                detail: format!("Merged duplicate into {}", primary.id),
            });
            continue;
        }

        // 2. Resolve findings targeting removed files.
        let abs = target_root.join(&f.file);
        if !abs.is_file() {
            resolved += 1;
            if !dry_run {
                store.resolve_finding(
                    &f.id,
                    FindingStatus::Resolved,
                    head_sha,
                    Some("Target file no longer exists at HEAD".to_string()),
                )?;
            }
            actions.push(CompactEntry {
                finding_id: f.id,
                file: f.file,
                action: CompactActionKind::ResolvedMissingFile,
                detail: "Target file deleted".to_string(),
            });
            continue;
        }

        let content = fs::read_to_string(&abs)?;

        // 3. Detect if `suggested_patch` is already present in the file.
        if let Some(ref patch) = f.suggested_patch
            && patch_already_present(&content, patch)
        {
            resolved += 1;
            if !dry_run {
                store.resolve_finding(
                    &f.id,
                    FindingStatus::Resolved,
                    head_sha,
                    Some("Suggested fix already present in current file".to_string()),
                )?;
            }
            actions.push(CompactEntry {
                finding_id: f.id,
                file: f.file,
                action: CompactActionKind::AlreadyPatched,
                detail: "Suggested fix already applied".to_string(),
            });
            continue;
        }

        // 4. Verify hunk hash or try sliding re-anchor if lines shifted.
        if let (Some(line), Some(expected_hash)) = (f.line, f.hunk_hash.as_deref()) {
            let end = f.line_end.unwrap_or(line).max(line);
            let current_hash = compute_lines_blake3(&target_root, &f.file, line, Some(end))?;
            if current_hash.as_deref() == Some(expected_hash) {
                actions.push(CompactEntry {
                    finding_id: f.id.clone(),
                    file: f.file.clone(),
                    action: CompactActionKind::StillOpen,
                    detail: format!("Hunk intact at {line}..={end}"),
                });
                kept.push(f);
                continue;
            }

            let span = end - line + 1;
            if let Some((new_start, new_end)) =
                find_shifted_hunk(&target_root, &f.file, line, span, expected_hash)?
            {
                reanchored += 1;
                let updated = if dry_run {
                    f.clone()
                } else {
                    store.reanchor_finding(
                        &f.id,
                        Some(new_start),
                        Some(new_end),
                        Some(expected_hash.to_string()),
                    )?
                };
                actions.push(CompactEntry {
                    finding_id: f.id.clone(),
                    file: f.file.clone(),
                    action: CompactActionKind::LineReanchored,
                    detail: format!("Re-anchored {line}..={end} -> {new_start}..={new_end}"),
                });
                kept.push(updated);
                continue;
            }

            stale_flagged += 1;
            actions.push(CompactEntry {
                finding_id: f.id.clone(),
                file: f.file.clone(),
                action: CompactActionKind::NeedsVerifyStaleHunk,
                detail: format!(
                    "Target lines {line}..={end} changed since review; verify if resolved"
                ),
            });
            kept.push(f);
            continue;
        }

        actions.push(CompactEntry {
            finding_id: f.id.clone(),
            file: f.file.clone(),
            action: CompactActionKind::StillOpen,
            detail: "Open (no hunk hash)".to_string(),
        });
        kept.push(f);
    }

    Ok(CompactReport {
        dry_run,
        checked,
        resolved,
        reanchored,
        duplicates_merged,
        stale_flagged,
        actions,
    })
}

fn patch_already_present(file_content: &str, patch: &str) -> bool {
    let norm_file: Vec<&str> = file_content.lines().map(str::trim).collect();
    let norm_patch: Vec<&str> = patch
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if norm_patch.is_empty() || norm_patch.len() > norm_file.len() {
        return false;
    }
    norm_file
        .windows(norm_patch.len())
        .any(|win| win == norm_patch.as_slice())
}

fn find_shifted_hunk(
    target_root: &Path,
    rel_path: &str,
    orig_start: u32,
    span: u32,
    expected_hash: &str,
) -> Result<Option<(u32, u32)>> {
    let lo = orig_start.saturating_sub(25).max(1);
    let hi = orig_start.saturating_add(25);
    for cand_start in lo..=hi {
        if cand_start == orig_start {
            continue;
        }
        let cand_end = cand_start.saturating_add(span.saturating_sub(1));
        if let Some(h) = compute_lines_blake3(target_root, rel_path, cand_start, Some(cand_end))?
            && h == expected_hash
        {
            return Ok(Some((cand_start, cand_end)));
        }
    }
    Ok(None)
}
