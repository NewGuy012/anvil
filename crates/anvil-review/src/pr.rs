use std::path::Path;

use anvil_git::{compute_diff, default_base_ref, get_lease};
use anvil_intent::{IntentStore, ListTasksFilter, Task, TaskStatus};
use anvil_verify::{StampStatus, verify_status};
use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Transcript-free 3-section PR summary bundle extracted strictly from Intent, Git diff, Verification, and Findings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrBundle {
    pub task_id: Option<String>,
    pub base_ref: String,
    pub head_sha: Option<String>,
    pub changed_files: Vec<String>,
    pub insertions: usize,
    pub deletions: usize,
    pub clean_verify_stamp: bool,
    pub open_findings: usize,
    pub outcome: String,
    pub verification: String,
    pub risk: String,
    pub markdown: String,
}

/// Builds a transcript-free PR bundle from the Intent card, `git diff <base>...HEAD`, and latest `HEAD`-stamped verification report.
pub fn pr_bundle(
    workspace_root: impl AsRef<Path>,
    task_id: Option<&str>,
    base_ref: Option<&str>,
) -> Result<PrBundle> {
    let root = workspace_root.as_ref();
    let store = IntentStore::open_readonly(root)?;

    let task = resolve_task(&store, task_id)?;
    let target_root = match task.as_ref() {
        Some(t) => match get_lease(root, &t.id) {
            Ok(lease) if lease.worktree_path.exists() => lease.worktree_path,
            _ => root.to_path_buf(),
        },
        None => root.to_path_buf(),
    };

    let resolved_base = match base_ref {
        Some(r) => r.to_string(),
        None => default_base_ref(&target_root)?.unwrap_or_else(|| "HEAD".to_string()),
    };

    let diff = compute_diff(&target_root, Some(&resolved_base), false)?;
    let insertions = diff.insertions;
    let deletions = diff.deletions;

    let verify = verify_status(root, task.as_ref().map(|t| t.id.as_str()))?;
    let all_findings = store.list_findings(task.as_ref().map(|t| t.id.as_str()), false)?;
    let open_findings = all_findings
        .iter()
        .filter(|f| f.status == anvil_intent::FindingStatus::Open)
        .count();
    let resolved_findings = all_findings.len().saturating_sub(open_findings);

    let outcome = build_outcome(task.as_ref(), &diff.changed_files, insertions, deletions);
    let verification = build_verification(&verify, open_findings, resolved_findings);
    let risk = build_risk(&diff.changed_files, &verify, open_findings);

    let markdown = format!(
        "## Outcome\n{outcome}\n\n## Verification\n{verification}\n\n## Risk\n{risk}\n"
    );

    Ok(PrBundle {
        task_id: task.map(|t| t.id),
        base_ref: diff.base_ref,
        head_sha: diff.head_sha,
        changed_files: diff.changed_files,
        insertions,
        deletions,
        clean_verify_stamp: verify.clean_stamp && verify.stamp_status == StampStatus::Clean,
        open_findings,
        outcome,
        verification,
        risk,
        markdown,
    })
}

fn resolve_task(store: &IntentStore, task_id: Option<&str>) -> Result<Option<Task>> {
    if let Some(id) = task_id {
        return Ok(Some(store.get_task(id)?));
    }
    let tasks = store.list_tasks(ListTasksFilter::default())?;
    let active = tasks
        .iter()
        .find(|t| matches!(t.status, TaskStatus::InReview | TaskStatus::InProgress))
        .cloned()
        .or_else(|| tasks.into_iter().next());
    Ok(active)
}

fn strip_robospeak(text: &str) -> String {
    const PHRASES: &[&str] = &[
        "delighted to",
        "comprehensive solution",
        "seamlessly",
        "robustly",
        "leveraging",
        "cutting-edge",
    ];
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut cleaned = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let matched = PHRASES.iter().find(|p| {
            lower[i..].starts_with(**p)
                && (i == 0 || !is_word(bytes[i - 1]))
                && (i + p.len() == bytes.len() || !is_word(bytes[i + p.len()]))
        });
        if let Some(p) = matched {
            i += p.len();
        } else if let Some(ch) = text[i..].chars().next() {
            cleaned.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn build_outcome(
    task: Option<&Task>,
    changed_files: &[String],
    insertions: usize,
    deletions: usize,
) -> String {
    let mut lines = Vec::new();
    if let Some(t) = task {
        let title = strip_robospeak(&t.title);
        lines.push(format!("- Task `{}` ({}, {}): {}", t.id, t.tier, t.status, title));
        if !t.description.trim().is_empty() {
            lines.push(format!("- Scope: {}", strip_robospeak(&t.description)));
        }
    } else {
        lines.push("- Branch changes extracted without an explicit task card.".to_string());
    }

    if changed_files.is_empty() {
        lines.push("- Diff `base...HEAD`: 0 changed files (+0 / -0 lines).".to_string());
    } else {
        lines.push(format!(
            "- Diff `base...HEAD`: {} file(s) changed (+{} / -{} lines): {}",
            changed_files.len(),
            insertions,
            deletions,
            changed_files.join(", ")
        ));
    }
    lines.join("\n")
}

fn build_verification(
    verify: &anvil_verify::VerifyReport,
    open_findings: usize,
    resolved_findings: usize,
) -> String {
    let mut lines = Vec::new();
    let stamp_label = match verify.stamp_status {
        StampStatus::Clean => "clean",
        StampStatus::Failed => "failed",
        StampStatus::StaleModified => "stale (modified after run)",
        StampStatus::StaleHeadMoved => "stale (HEAD moved)",
        StampStatus::Missing => "missing",
    };
    lines.push(format!(
        "- HEAD `{}` stamp: `{}` (`clean_stamp={}`)",
        verify.head_sha, stamp_label, verify.clean_stamp
    ));
    lines.push(format!(
        "- Checks (`{}`): check={}, clippy={}, test={} ({} passed, {} failed), anti-tautology={}",
        verify.checks.scope,
        verify.checks.check_ok,
        verify.checks.clippy_ok,
        verify.checks.test_ok,
        verify.checks.tests_passed,
        verify.checks.tests_failed,
        verify.checks.anti_tautology_ok
    ));
    lines.push(format!(
        "- Adversarial findings ledger: {open_findings} open, {resolved_findings} resolved"
    ));
    lines.join("\n")
}

fn build_risk(
    changed_files: &[String],
    verify: &anvil_verify::VerifyReport,
    open_findings: usize,
) -> String {
    let mut lines = Vec::new();
    if open_findings > 0 {
        lines.push(format!(
            "- High risk: {open_findings} adversarial finding(s) remain open."
        ));
    }
    if let Some(ref blocker) = verify.blocker {
        lines.push(format!(
            "- Verification blocker (`{}`): {}",
            blocker.condition, blocker.evidence
        ));
    }
    for assumption in &verify.unverified_assumptions {
        lines.push(format!("- Unverified assumption: {assumption}"));
    }
    if lines.is_empty() {
        let surface = if changed_files.is_empty() {
            "no committed branch diff".to_string()
        } else {
            format!("{} touched file(s)", changed_files.len())
        };
        lines.push(format!(
            "- Low residual risk: clean HEAD-stamped checks and 0 open findings across {surface}."
        ));
    }
    lines.join("\n")
}
