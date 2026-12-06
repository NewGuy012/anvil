use std::fmt::Write as _;
use std::path::Path;

use anvil_git::{LineSnippet, read_lines_slice, resolve_task_root};
use anvil_intent::{
    Finding, FindingComment, FindingSeverity, FindingStatus, GuidelineCheck, GuidelineCheckStatus,
    IntentStore, ReviewJob,
};

use crate::error::Result;

/// Filter criteria for narrowing and sorting findings for human or MCP output.
#[derive(Debug, Clone, Default)]
pub struct FindingFilter {
    pub status: Option<FindingStatus>,
    pub min_severity: Option<FindingSeverity>,
    pub review_job_id: Option<String>,
}

/// Single line inside an inline before/after patch preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    Removed { line: Option<u32>, text: String },
    Added { text: String },
}

/// Hydrated finding view pairing the ledger row with comments, snippet, `-`/`+` diff, and review summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingDetail {
    pub finding: Finding,
    pub comments: Vec<FindingComment>,
    pub snippet: Option<LineSnippet>,
    pub patch_diff: Vec<DiffLine>,
    pub review_summary: Option<String>,
}

/// Filters `findings` by status, minimum severity, and review job ID, then sorts by actionability.
pub fn filter_and_sort_findings(
    mut findings: Vec<Finding>,
    filter: &FindingFilter,
) -> Vec<Finding> {
    findings.retain(|f| {
        if let Some(status) = filter.status
            && f.status != status
        {
            return false;
        }
        if let Some(min_sev) = filter.min_severity
            && f.severity < min_sev
        {
            return false;
        }
        if let Some(ref job_id) = filter.review_job_id
            && f.review_job_id.as_deref() != Some(job_id.as_str())
        {
            return false;
        }
        true
    });
    sort_findings_actionable(&mut findings);
    findings
}

/// Orders findings with open items first, highest severity first, and newest entries first.
pub fn sort_findings_actionable(findings: &mut [Finding]) {
    findings.sort_by(|a, b| {
        status_rank(a.status)
            .cmp(&status_rank(b.status))
            .then_with(|| b.severity.cmp(&a.severity))
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn status_rank(status: FindingStatus) -> u8 {
    match status {
        FindingStatus::Open => 0,
        FindingStatus::Resolved => 1,
        FindingStatus::WontFix => 2,
    }
}

/// Formats `file[:line[-line_end]]` consistently across CLI, TUI, and Markdown outputs.
pub fn format_finding_location(file: &str, line: Option<u32>, line_end: Option<u32>) -> String {
    match (line, line_end) {
        (Some(s), Some(e)) if e > s => format!("{file}:{s}-{e}"),
        (Some(s), _) => format!("{file}:{s}"),
        _ => file.to_string(),
    }
}

/// Builds inline `-` (original lines `line..=line_end`) and `+` (patch) diff lines.
pub fn build_patch_diff_lines(
    snippet: Option<&LineSnippet>,
    line: Option<u32>,
    line_end: Option<u32>,
    patch: &str,
) -> Vec<DiffLine> {
    let mut out = Vec::new();
    if let (Some(snip), Some(start)) = (snippet, line) {
        let end = line_end.unwrap_or(start).max(start);
        for (ln, text) in &snip.lines {
            if *ln >= start && *ln <= end {
                out.push(DiffLine::Removed {
                    line: Some(*ln),
                    text: text.clone(),
                });
            }
        }
    }
    for pline in patch.lines() {
        out.push(DiffLine::Added {
            text: pline.to_string(),
        });
    }
    out
}

/// Loads a finding with surrounding source context, `-`/`+` patch diff, comments, and parent review summary.
pub fn load_finding_detail(workspace_root: impl AsRef<Path>, id: &str) -> Result<FindingDetail> {
    let root = workspace_root.as_ref();
    let store = IntentStore::open_readonly(root)?;
    let finding = store.get_finding(id)?;
    let comments = store.list_finding_comments(&finding.id)?;
    let review_summary = finding
        .review_job_id
        .as_deref()
        .and_then(|jid| store.get_review_job(jid).ok())
        .and_then(|job| job.summary_md);

    let snippet = finding.line.and_then(|line| {
        let target_root = resolve_task_root(root, finding.task_id.as_deref());
        read_lines_slice(&target_root, &finding.file, line, finding.line_end, 4)
            .ok()
            .flatten()
    });
    let patch_diff = finding
        .suggested_patch
        .as_deref()
        .map(|patch| {
            build_patch_diff_lines(snippet.as_ref(), finding.line, finding.line_end, patch)
        })
        .unwrap_or_default();

    Ok(FindingDetail {
        finding,
        comments,
        snippet,
        patch_diff,
        review_summary,
    })
}

/// Formats a list of findings into a scannable, human-readable terminal report grouped by status.
pub fn format_findings_text(findings: &[Finding]) -> String {
    if findings.is_empty() {
        return "No findings match the current filter.\n".to_string();
    }

    let mut ordered = findings.to_vec();
    sort_findings_actionable(&mut ordered);

    let open_n = ordered
        .iter()
        .filter(|f| f.status == FindingStatus::Open)
        .count();
    let resolved_n = ordered
        .iter()
        .filter(|f| f.status == FindingStatus::Resolved)
        .count();
    let skipped_n = ordered
        .iter()
        .filter(|f| f.status == FindingStatus::WontFix)
        .count();

    let mut out = String::new();
    let _ = writeln!(
        out,
        "Findings: {} total ({open_n} open, {resolved_n} resolved, {skipped_n} skipped)",
        ordered.len()
    );

    for (status, heading) in [
        (FindingStatus::Open, "OPEN"),
        (FindingStatus::Resolved, "RESOLVED"),
        (FindingStatus::WontFix, "SKIPPED"),
    ] {
        let group: Vec<&Finding> = ordered.iter().filter(|f| f.status == status).collect();
        if group.is_empty() {
            continue;
        }
        let _ = writeln!(out, "\n{heading} ({})", group.len());
        for f in group {
            let loc = format_finding_location(&f.file, f.line, f.line_end);
            let patch_tag = if f.suggested_patch.is_some() {
                " [patch ready]"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "  [{}] {} · {}{patch_tag}",
                f.severity.as_str().to_uppercase(),
                f.id,
                f.display_title()
            );

            let mut meta = vec![loc];
            if let Some(ref tid) = f.task_id {
                meta.push(format!("task={tid}"));
            }
            if let Some(ref jid) = f.review_job_id {
                meta.push(format!("review={jid}"));
            }
            if let Some(ref model) = f.reviewer_model {
                meta.push(format!("by={model}"));
            }
            let _ = writeln!(out, "    Where:     {}", meta.join("  "));

            if let Some(ref guide) = f.guideline_ref {
                let _ = writeln!(
                    out,
                    "    Guideline: {} ({}, {} confidence)",
                    guide, f.category, f.confidence
                );
            } else {
                let _ = writeln!(
                    out,
                    "    Category:  {} ({} confidence)",
                    f.category, f.confidence
                );
            }

            write_wrapped_prefixed(
                &mut out,
                "    Why:       ",
                "               ",
                &f.mechanism,
                84,
            );

            if let Some(ref note) = f.resolution_note {
                let sha_tag = f
                    .resolved_sha
                    .as_deref()
                    .map(|s| format!(" ({})", short_sha(s)))
                    .unwrap_or_default();
                let _ = writeln!(out, "    Note:      {note}{sha_tag}");
            }

            if f.status == FindingStatus::Open {
                let apply_hint = if f.suggested_patch.is_some() {
                    format!(" or `anvil finding apply {}`", f.id)
                } else {
                    String::new()
                };
                let _ = writeln!(
                    out,
                    "    Next:      `anvil finding show {}`{apply_hint}",
                    f.id
                );
            }
        }
    }

    out
}

/// Formats findings as a compact Markdown digest for MCP clients requesting human presentation.
pub fn format_findings_markdown(findings: &[Finding]) -> String {
    if findings.is_empty() {
        return "No findings match the current filter.\n".to_string();
    }
    let mut ordered = findings.to_vec();
    sort_findings_actionable(&mut ordered);

    let mut out = String::from("### Anvil Findings\n");
    for f in &ordered {
        let loc = format_finding_location(&f.file, f.line, f.line_end);
        let guide = f
            .guideline_ref
            .as_deref()
            .map(|g| format!(" · Guideline: `{g}`"))
            .unwrap_or_default();
        let patch = if f.suggested_patch.is_some() {
            " · *patch ready*"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "- **{}** `[{} | {}]` **{}** — `{loc}`{guide}{patch}",
            f.id,
            f.severity.as_str().to_uppercase(),
            f.status,
            f.display_title()
        );
        for (idx, mline) in f.mechanism.trim().lines().enumerate() {
            if idx == 0 {
                let _ = writeln!(out, "  - {mline}");
            } else {
                let _ = writeln!(out, "    {mline}");
            }
        }
    }
    out
}

/// Formats a single hydrated finding with full explanation, `-`/`+` diff, source lines, and discussion.
pub fn format_finding_detail_text(detail: &FindingDetail) -> String {
    let f = &detail.finding;
    let loc = format_finding_location(&f.file, f.line, f.line_end);
    let mut out = String::new();

    let _ = writeln!(
        out,
        "{} [{} | {}] — {}",
        f.id,
        f.severity.as_str().to_uppercase(),
        f.status,
        f.display_title()
    );
    let _ = writeln!(out, "Where:     {loc}");
    if let Some(ref guide) = f.guideline_ref {
        let _ = writeln!(out, "Guideline: {guide}");
    }
    let _ = writeln!(
        out,
        "Class:     {} ({} confidence)",
        f.category, f.confidence
    );
    if let Some(ref tid) = f.task_id {
        let _ = writeln!(out, "Task:      {tid}");
    }
    if let Some(ref jid) = f.review_job_id {
        if let Some(sum) = detail
            .review_summary
            .as_deref()
            .map(first_line)
            .filter(|s| !s.is_empty())
        {
            let _ = writeln!(out, "Review:    {jid} — {}", clamp_line(sum, 100));
        } else {
            let _ = writeln!(out, "Review:    {jid}");
        }
    }
    if let Some(ref model) = f.reviewer_model {
        let _ = writeln!(out, "Reviewer:  {model}");
    }
    if let Some(ref cmd) = f.repro_cmd {
        let _ = writeln!(out, "Repro:     {cmd}");
    }

    let _ = writeln!(out, "\nWhy:");
    write_wrapped_prefixed(&mut out, "  ", "  ", &f.mechanism, 92);

    if !detail.patch_diff.is_empty() {
        let _ = writeln!(out, "\nSuggested Fix (`anvil finding apply {}`):", f.id);
        for dline in &detail.patch_diff {
            match dline {
                DiffLine::Removed { line, text } => {
                    if let Some(ln) = line {
                        let _ = writeln!(out, "  -{ln:>4} │ {text}");
                    } else {
                        let _ = writeln!(out, "  -     │ {text}");
                    }
                }
                DiffLine::Added { text } => {
                    let _ = writeln!(out, "  +     │ {text}");
                }
            }
        }
    }

    if let Some(ref snip) = detail.snippet {
        let hl_start = f.line.unwrap_or(0);
        let hl_end = f.line_end.unwrap_or(hl_start).max(hl_start);
        let _ = writeln!(out, "\nSource Context:");
        for (ln, text) in &snip.lines {
            let marker = if *ln >= hl_start && *ln <= hl_end {
                ">"
            } else {
                " "
            };
            let _ = writeln!(out, "  {marker}{ln:>4} │ {text}");
        }
    }

    if f.resolved_sha.is_some() || f.resolution_note.is_some() {
        let _ = writeln!(out, "\nResolution:");
        if let Some(ref sha) = f.resolved_sha {
            let _ = writeln!(out, "  SHA:  {}", short_sha(sha));
        }
        if let Some(ref note) = f.resolution_note {
            let _ = writeln!(out, "  Note: {note}");
        }
    }

    if !detail.comments.is_empty() {
        let _ = writeln!(out, "\nDiscussion ({}):", detail.comments.len());
        for c in &detail.comments {
            let _ = writeln!(out, "  [{} @ {}] {}", c.author, c.created_at, c.body);
        }
    }

    out
}

/// Formats queued and completed review jobs as a concise human-readable list.
pub fn format_review_jobs_text(jobs: &[ReviewJob]) -> String {
    if jobs.is_empty() {
        return "No review jobs recorded.\n".to_string();
    }
    let mut out = String::new();
    let _ = writeln!(out, "Review Jobs: {}", jobs.len());
    for job in jobs {
        let verdict = job.verdict.map(|v| v.as_str()).unwrap_or("-");
        let task = job.task_id.as_deref().unwrap_or("-");
        let sha = job.commit_sha.as_deref().map(short_sha).unwrap_or("-");
        let risk = job.risk_level.map(|r| r.as_str()).unwrap_or("-");
        let effort = job
            .effort_score
            .map_or_else(|| "-".to_string(), |e| format!("{e}/5"));
        let (pass_n, fail_n) = guideline_counts(&job.guideline_checks);
        let guide_tag = if job.guideline_checks.is_empty() {
            String::new()
        } else {
            format!("  guidelines={pass_n} pass/{fail_n} fail")
        };
        let _ = writeln!(
            out,
            "\n  {} [{} | verdict={verdict}] task={task} commit={sha} risk={risk} effort={effort}{guide_tag}",
            job.id, job.status
        );
        if let Some(ref sum) = job.summary_md {
            write_wrapped_prefixed(&mut out, "    Summary: ", "             ", sum, 86);
        }
        if let Some(ref err) = job.error_msg {
            let _ = writeln!(out, "    Error:   {err}");
        }
    }
    out
}

/// Formats a single review job with guideline compliance, walkthrough layers, and linked findings.
pub fn format_review_job_text(job: &ReviewJob, linked_findings: &[Finding]) -> String {
    let mut out = String::new();
    let verdict = job.verdict.map(|v| v.as_str()).unwrap_or("-");
    let risk = job.risk_level.map(|r| r.as_str()).unwrap_or("-");
    let effort = job
        .effort_score
        .map_or_else(|| "-".to_string(), |e| format!("{e}/5"));
    let _ = writeln!(
        out,
        "{} [{} | verdict={verdict} | effort={effort} | risk={risk}]",
        job.id, job.status
    );
    let _ = writeln!(
        out,
        "Type:    {}  Task: {}  Commit: {}  Base: {}",
        job.review_type,
        job.task_id.as_deref().unwrap_or("-"),
        job.commit_sha.as_deref().map(short_sha).unwrap_or("-"),
        job.base_ref.as_deref().unwrap_or("-")
    );
    if !job.panel_models.is_empty() {
        let _ = writeln!(out, "Panel:   {}", job.panel_models.join(", "));
    }

    if let Some(ref sum) = job.summary_md {
        let _ = writeln!(out, "\nSummary:");
        write_wrapped_prefixed(&mut out, "  ", "  ", sum, 92);
    }

    if !job.guideline_checks.is_empty() {
        let _ = writeln!(out, "\nGuideline Compliance:");
        for gc in &job.guideline_checks {
            let badge = match gc.status {
                GuidelineCheckStatus::Pass => "PASS",
                GuidelineCheckStatus::Fail => "FAIL",
                GuidelineCheckStatus::Na => "N/A ",
            };
            if gc.note.trim().is_empty() {
                let _ = writeln!(out, "  [{badge}] {}", gc.guideline);
            } else {
                let _ = writeln!(out, "  [{badge}] {} — {}", gc.guideline, gc.note.trim());
            }
        }
    }

    if !job.walkthrough_layers.is_empty() {
        let _ = writeln!(out, "\nWalkthrough by Layer:");
        for wf in &job.walkthrough_layers {
            let _ = writeln!(out, "  [{}] {} — {}", wf.layer, wf.path, wf.summary);
        }
    }

    let mut ordered_findings = linked_findings.to_vec();
    sort_findings_actionable(&mut ordered_findings);
    let _ = writeln!(out, "\nFindings ({}):", ordered_findings.len());
    if ordered_findings.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for f in &ordered_findings {
            let loc = format_finding_location(&f.file, f.line, f.line_end);
            let guide = f
                .guideline_ref
                .as_deref()
                .map(|g| format!(" [{g}]"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  [{} | {}] {} · {} ({loc}){guide}",
                f.severity.as_str().to_uppercase(),
                f.status,
                f.id,
                f.display_title()
            );
        }
    }

    if !job.nitpicks.is_empty() {
        let _ = writeln!(out, "\nNitpicks & Suppressed ({}):", job.nitpicks.len());
        for nit in &job.nitpicks {
            let _ = writeln!(out, "  - {nit}");
        }
    }

    if let Some(ref diag) = job.mermaid_diagram {
        let _ = writeln!(out, "\nFlow Diagram:\n```mermaid\n{diag}\n```");
    }
    if let Some(ref sc) = job.statechart_mermaid {
        let _ = writeln!(out, "\nUser-POV Statechart:\n```mermaid\n{sc}\n```");
    }
    if let Some(ref err) = job.error_msg {
        let _ = writeln!(out, "\nError: {err}");
    }

    out
}

/// Counts passing and failing entries inside `guideline_checks`.
pub fn guideline_counts(checks: &[GuidelineCheck]) -> (usize, usize) {
    let pass = checks
        .iter()
        .filter(|c| c.status == GuidelineCheckStatus::Pass)
        .count();
    let fail = checks
        .iter()
        .filter(|c| c.status == GuidelineCheckStatus::Fail)
        .count();
    (pass, fail)
}

/// Returns up to 7 UTF-8 characters of a commit SHA for compact display.
pub fn short_sha(sha: &str) -> &str {
    let end = sha.char_indices().nth(7).map_or(sha.len(), |(idx, _)| idx);
    &sha[..end]
}

fn clamp_line(text: &str, max_chars: usize) -> String {
    if max_chars <= 1 || text.chars().count() <= max_chars {
        return text.to_string();
    }
    let cut = text
        .char_indices()
        .nth(max_chars - 1)
        .map_or(text.len(), |(idx, _)| idx);
    format!("{}…", text[..cut].trim_end())
}

fn first_line(text: &str) -> &str {
    text.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
}

fn write_wrapped_prefixed(
    out: &mut String,
    first_prefix: &str,
    cont_prefix: &str,
    text: &str,
    max_width: usize,
) {
    let mut is_first = true;
    for raw_line in text.lines() {
        let words: Vec<&str> = raw_line.split_whitespace().collect();
        if words.is_empty() {
            if is_first {
                let _ = writeln!(out, "{first_prefix}");
                is_first = false;
            } else {
                let _ = writeln!(out);
            }
            continue;
        }
        let mut line = String::new();
        for word in words {
            if line.is_empty() {
                line.push_str(word);
            } else if line.chars().count() + 1 + word.chars().count() <= max_width {
                line.push(' ');
                line.push_str(word);
            } else {
                let prefix = if is_first { first_prefix } else { cont_prefix };
                let _ = writeln!(out, "{prefix}{line}");
                is_first = false;
                line.clear();
                line.push_str(word);
            }
        }
        if !line.is_empty() {
            let prefix = if is_first { first_prefix } else { cont_prefix };
            let _ = writeln!(out, "{prefix}{line}");
            is_first = false;
        }
    }
    if is_first {
        let _ = writeln!(out, "{first_prefix}");
    }
}
