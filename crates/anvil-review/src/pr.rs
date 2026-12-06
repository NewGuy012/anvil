use std::path::Path;

use anvil_git::{compute_diff, default_base_ref, resolve_task_root};
use anvil_intent::{
    FindingStatus, GuidelineCheck, GuidelineCheckStatus, IntentStore, ReviewJob, Task,
    WalkthroughFile,
};
use anvil_verify::{StampStatus, verify_status};
use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Latest review walkthrough metadata attached optionally to `PrBundle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewWalkthroughSummary {
    pub job_id: String,
    pub verdict: Option<String>,
    pub effort_score: Option<u8>,
    pub risk_level: Option<String>,
    pub summary_md: Option<String>,
    pub walkthrough_layers: Vec<WalkthroughFile>,
    #[serde(default)]
    pub guideline_checks: Vec<GuidelineCheck>,
    pub mermaid_diagram: Option<String>,
    pub statechart_mermaid: Option<String>,
}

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
    pub walkthrough: Option<ReviewWalkthroughSummary>,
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
    pr_bundle_with_walkthrough(workspace_root, task_id, base_ref, false)
}

/// Builds a transcript-free 3-section PR bundle, optionally embedding the latest CodeRabbit-style walkthrough inside `Outcome`.
pub fn pr_bundle_with_walkthrough(
    workspace_root: impl AsRef<Path>,
    task_id: Option<&str>,
    base_ref: Option<&str>,
    with_walkthrough: bool,
) -> Result<PrBundle> {
    let root = workspace_root.as_ref();
    let store = IntentStore::open_readonly(root)?;

    let task = store.resolve_active_task(task_id)?;
    let resolved_tid = task.as_ref().map(|t| t.id.as_str());
    let target_root = resolve_task_root(root, resolved_tid);

    let resolved_base = match base_ref {
        Some(r) => r.to_string(),
        None => default_base_ref(&target_root)?.unwrap_or_else(|| "HEAD".to_string()),
    };

    let diff = compute_diff(&target_root, Some(&resolved_base), false)?;
    let insertions = diff.insertions;
    let deletions = diff.deletions;

    let verify = verify_status(root, resolved_tid)?;
    let all_findings = store.list_findings(resolved_tid, false)?;
    let open_findings = all_findings
        .iter()
        .filter(|f| f.status == FindingStatus::Open)
        .count();
    let resolved_findings = all_findings.len().saturating_sub(open_findings);

    let latest_review = if with_walkthrough {
        store
            .latest_completed_review(resolved_tid)?
            .map(walkthrough_from_job)
    } else {
        None
    };

    let outcome = build_outcome(
        task.as_ref(),
        &diff.changed_files,
        insertions,
        deletions,
        latest_review.as_ref(),
    );
    let verification = build_verification(&verify, open_findings, resolved_findings);
    let risk = build_risk(&diff.changed_files, &verify, open_findings);

    let markdown =
        format!("## Outcome\n{outcome}\n\n## Verification\n{verification}\n\n## Risk\n{risk}\n");

    Ok(PrBundle {
        task_id: task.map(|t| t.id),
        base_ref: diff.base_ref,
        head_sha: diff.head_sha,
        changed_files: diff.changed_files,
        insertions,
        deletions,
        clean_verify_stamp: verify.clean_stamp && verify.stamp_status == StampStatus::Clean,
        open_findings,
        walkthrough: latest_review,
        outcome,
        verification,
        risk,
        markdown,
    })
}

fn walkthrough_from_job(job: ReviewJob) -> ReviewWalkthroughSummary {
    ReviewWalkthroughSummary {
        job_id: job.id,
        verdict: job.verdict.map(|v| v.to_string()),
        effort_score: job.effort_score,
        risk_level: job.risk_level.map(|r| r.to_string()),
        summary_md: job.summary_md,
        walkthrough_layers: job.walkthrough_layers,
        guideline_checks: job.guideline_checks,
        mermaid_diagram: job.mermaid_diagram,
        statechart_mermaid: job.statechart_mermaid,
    }
}

fn build_outcome(
    task: Option<&Task>,
    changed_files: &[String],
    insertions: usize,
    deletions: usize,
    walkthrough: Option<&ReviewWalkthroughSummary>,
) -> String {
    let mut lines = Vec::new();
    if let Some(t) = task {
        lines.push(format!(
            "- Task `{}` ({}, {}): {}",
            t.id, t.tier, t.status, t.title
        ));
        if !t.description.trim().is_empty() {
            lines.push(format!("- Scope: {}", t.description));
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

    if let Some(wt) = walkthrough {
        lines.push(format!(
            "- Review `{}`: verdict={}, effort={}/5, risk={}",
            wt.job_id,
            wt.verdict.as_deref().unwrap_or("-"),
            wt.effort_score
                .map_or_else(|| "-".to_string(), |e| e.to_string()),
            wt.risk_level.as_deref().unwrap_or("-")
        ));
        if let Some(ref sum) = wt.summary_md {
            lines.push(format!("- Walkthrough: {sum}"));
        }
        if !wt.guideline_checks.is_empty() {
            let (pass_n, fail_n) = crate::format::guideline_counts(&wt.guideline_checks);
            let na_n = wt
                .guideline_checks
                .iter()
                .filter(|c| c.status == GuidelineCheckStatus::Na)
                .count();
            lines.push(format!(
                "- Guidelines checked: {pass_n} pass, {fail_n} fail, {na_n} n/a"
            ));
            for gc in &wt.guideline_checks {
                let tag = match gc.status {
                    GuidelineCheckStatus::Pass => "PASS",
                    GuidelineCheckStatus::Fail => "FAIL",
                    GuidelineCheckStatus::Na => "N/A",
                };
                if gc.note.trim().is_empty() {
                    lines.push(format!("  - [{tag}] {}", gc.guideline));
                } else {
                    lines.push(format!("  - [{tag}] {}: {}", gc.guideline, gc.note.trim()));
                }
            }
        }
        for wf in &wt.walkthrough_layers {
            lines.push(format!("  - [{}] `{}`: {}", wf.layer, wf.path, wf.summary));
        }
        if let Some(ref diag) = wt.mermaid_diagram {
            lines.push(format!("\n```mermaid\n{diag}\n```"));
        }
        if let Some(ref sc) = wt.statechart_mermaid {
            lines.push(format!(
                "\n### User-POV Statechart\n\n```mermaid\n{sc}\n```"
            ));
        }
    }

    lines.join("\n")
}

pub(crate) fn format_verify_steps(verify: &anvil_verify::VerifyReport, backtick: bool) -> String {
    if verify.checks.steps.is_empty() {
        return String::new();
    }
    let list: Vec<String> = verify
        .checks
        .steps
        .iter()
        .map(|s| {
            if backtick {
                format!("`{}`={}", s.command, s.passed)
            } else {
                format!("{}={}", s.command, s.passed)
            }
        })
        .collect();
    list.join(", ")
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
    lines.push(format!("- Profile: `{}`", verify.profile));
    let formatted_steps = format_verify_steps(verify, true);
    let step_details = if formatted_steps.is_empty() {
        String::new()
    } else {
        format!(" [{formatted_steps}]")
    };
    lines.push(format!(
        "- Checks (`{}`): check={}, lint={}, test={} ({} passed, {} failed), anti-tautology={}{step_details}",
        verify.checks.scope,
        verify.checks.check_ok,
        verify.checks.clippy_ok,
        verify.checks.test_ok,
        verify.checks.tests_passed,
        verify.checks.tests_failed,
        verify.checks.anti_tautology_ok
    ));
    if !verify.artifacts.is_empty() {
        lines.push("- Stamped artifacts:".to_string());
        for art in &verify.artifacts {
            let short_hash = &art.blake3[..12.min(art.blake3.len())];
            lines.push(format!(
                "  - `{}` (`{}`): `blake3:{short_hash}`, {} bytes",
                art.name, art.rel_path, art.size_bytes
            ));
        }
    }
    if !verify.benchmarks.is_empty() {
        lines.push("- Benchmarks:".to_string());
        for b in &verify.benchmarks {
            let delta = b
                .delta_pct
                .map_or_else(String::new, |d| format!(" ({d:+.2}% vs baseline)"));
            let status = if b.passed { "pass" } else { "FAIL" };
            lines.push(format!(
                "  - `{}` (`{}`): {:.3} {}{delta} [{status}]",
                b.step, b.metric_name, b.value, b.unit
            ));
        }
    }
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
    for b in &verify.benchmarks {
        if !b.passed {
            let delta = b
                .delta_pct
                .map_or_else(String::new, |d| format!(" ({d:+.2}%)"));
            lines.push(format!(
                "- Benchmark regression/threshold failure on `{}` ({}): {:.3} {}{delta}.",
                b.step, b.metric_name, b.value, b.unit
            ));
        }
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
