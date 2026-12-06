use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use anvil_ctx::{ReviewContextOptions, build_review_context, ctx_fence};
use anvil_git::{
    FileDiff, compute_commit_diff, compute_merge_base_diff, default_base_ref,
    diff_changed_line_ranges, resolve_task_root, try_head_sha,
};
use anvil_intent::{FindingComment, GlobMatcher, IntentStore, LearningRule};
use anvil_verify::{StampStatus, verify_status};
use serde::{Deserialize, Serialize};

use crate::config::{lens_instructions, load_review_config, resolve_lenses};
use crate::error::Result;

/// Options controlling AST-enriched review packet generation (`anvil review pack`).
#[derive(Debug, Clone, Default)]
pub struct ReviewPackOptions {
    pub task_id: Option<String>,
    pub commit_sha: Option<String>,
    pub base_ref: Option<String>,
    pub review_type: Option<String>,
    pub include_workdir: bool,
    pub max_bytes: Option<usize>,
}

/// Complete AST-aware CodeRabbit-style review packet + prompt ready for AI reviewers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPacket {
    pub job_id: Option<String>,
    pub task_id: Option<String>,
    pub commit_sha: Option<String>,
    pub base_ref: String,
    pub review_type: String,
    pub lenses: Vec<String>,
    pub changed_files: Vec<String>,
    pub diff_bytes: usize,
    pub ast_context_xml: String,
    pub matched_learnings: Vec<LearningRule>,
    pub open_findings_count: usize,
    pub verify_clean: bool,
    pub prompt_hash: String,
    pub prompt: String,
}

/// Builds a token-budgeted, AST-enriched review packet combining diff, enclosing functions,
/// blast radius, verification facts, `REVIEW.md` guidelines, and active learnings.
pub fn build_review_packet(
    workspace_root: impl AsRef<Path>,
    opts: ReviewPackOptions,
) -> Result<ReviewPacket> {
    let root = workspace_root.as_ref();
    let store = IntentStore::open_readonly(root)?;
    let task = store.resolve_active_task(opts.task_id.as_deref())?;
    let task_id = task.as_ref().map(|t| t.id.clone());
    let target_root = resolve_task_root(root, task_id.as_deref());

    let (config, guidelines) = load_review_config(root)?;
    let policy = anvil_intent::load_repo_policy(root)?;
    let effective_route = task.as_ref().map(|t| {
        anvil_intent::route_task_with_policy(t.tier, t.mode, &t.owned_paths, policy.as_ref())
    });
    let (review_type, mut lenses, custom_instructions) = resolve_lenses(
        opts.review_type.as_deref(),
        &config,
        effective_route.as_ref().map(|r| r.tier),
    );
    if let Some(ref route) = effective_route {
        for lens in &route.review_lenses {
            if !lenses.contains(lens) {
                lenses.push(lens.clone());
            }
        }
    }

    let resolved_base = match opts.base_ref {
        Some(ref r) => r.clone(),
        None => default_base_ref(&target_root)?.unwrap_or_else(|| "HEAD".to_string()),
    };
    let head_sha = opts
        .commit_sha
        .clone()
        .or_else(|| try_head_sha(&target_root).ok().flatten());

    let raw_diffs = if let Some(ref sha) = opts.commit_sha {
        compute_commit_diff(&target_root, sha, 3)?
    } else {
        compute_merge_base_diff(&target_root, Some(&resolved_base), opts.include_workdir, 3)?
    };

    let ignore_set = GlobMatcher::compile(&config.ignore_paths)?;
    let diffs: Vec<FileDiff> = raw_diffs
        .into_iter()
        .filter(|d| !ignore_set.is_match(&d.path))
        .collect();
    let changed_files: Vec<String> = diffs.iter().map(|d| d.path.clone()).collect();

    let changed_ranges = diff_changed_line_ranges(&diffs);
    let max_ctx_bytes = opts.max_bytes.map(|b| b / 2).unwrap_or(96_000).max(4_096);
    let review_ctx = build_review_context(
        &target_root,
        &changed_ranges,
        ReviewContextOptions {
            include_blast_radius: true,
            include_neighbor_tests: true,
            max_bytes: Some(max_ctx_bytes),
        },
    )?;

    let verify = verify_status(root, task_id.as_deref())?;
    let verify_clean = verify.clean_stamp && verify.stamp_status == StampStatus::Clean;

    let open_findings = store.list_findings(task_id.as_deref(), true)?;
    let open_ids: Vec<String> = open_findings.iter().map(|f| f.id.clone()).collect();
    let open_comments = store.list_comments_for_findings(&open_ids)?;

    let all_learnings = store.list_learnings(true)?;
    let matched_learnings = filter_matching_learnings(&all_learnings, &changed_files);

    let mut raw_diff_text = String::new();
    for f in &diffs {
        if raw_diff_text.len() + f.raw_patch.len() > config.max_diff_bytes {
            let _ = writeln!(
                raw_diff_text,
                "... [truncated remaining diff at {} bytes limit; inspect `{}` via read_file]",
                config.max_diff_bytes, f.path
            );
            break;
        }
        raw_diff_text.push_str(&f.raw_patch);
    }
    let diff_bytes = raw_diff_text.len();

    let formatted_steps = crate::pr::format_verify_steps(&verify, false);
    let steps_note = if formatted_steps.is_empty() {
        String::new()
    } else {
        format!(", steps=[{formatted_steps}]")
    };

    let prompt = assemble_prompt(PromptSections {
        task: task.as_ref(),
        base_ref: &resolved_base,
        head_sha: head_sha.as_deref(),
        review_type: &review_type,
        lenses: &lenses,
        custom_instructions: custom_instructions.as_deref(),
        guidelines: guidelines.as_deref(),
        verify_clean,
        verify_summary: &format!(
            "stamp={:?}, check={}, lint={}, test={} ({} passed/{} failed), anti_tautology={}{steps_note}",
            verify.stamp_status,
            verify.checks.check_ok,
            verify.checks.clippy_ok,
            verify.checks.test_ok,
            verify.checks.tests_passed,
            verify.checks.tests_failed,
            verify.checks.anti_tautology_ok,
        ),
        matched_learnings: &matched_learnings,
        open_findings: &open_findings,
        open_comments: &open_comments,
        changed_files: &changed_files,
        ast_context_xml: &review_ctx.xml,
        raw_diff_text: &raw_diff_text,
        max_bytes: opts.max_bytes,
    });

    let prompt_hash = blake3::hash(prompt.as_bytes()).to_hex().to_string();

    Ok(ReviewPacket {
        job_id: None,
        task_id,
        commit_sha: head_sha,
        base_ref: resolved_base,
        review_type,
        lenses,
        changed_files,
        diff_bytes,
        ast_context_xml: review_ctx.xml,
        matched_learnings,
        open_findings_count: open_findings.len(),
        verify_clean,
        prompt_hash,
        prompt,
    })
}

struct PromptSections<'a> {
    task: Option<&'a anvil_intent::Task>,
    base_ref: &'a str,
    head_sha: Option<&'a str>,
    review_type: &'a str,
    lenses: &'a [String],
    custom_instructions: Option<&'a str>,
    guidelines: Option<&'a str>,
    verify_clean: bool,
    verify_summary: &'a str,
    matched_learnings: &'a [LearningRule],
    open_findings: &'a [anvil_intent::Finding],
    open_comments: &'a BTreeMap<String, Vec<FindingComment>>,
    changed_files: &'a [String],
    ast_context_xml: &'a str,
    raw_diff_text: &'a str,
    max_bytes: Option<usize>,
}

const REQUIRED_JSON_SCHEMA_SECTION: &str = "\n## Required JSON Response Schema\n\
Return ONLY valid JSON matching this schema (no narrative outside JSON):\n\
```json\n\
{\n\
  \"verdict\": \"pass | pass_with_nitpicks | fail\",\n\
  \"effort_score\": 1,\n\
  \"risk_level\": \"minimal | low | medium | high | critical\",\n\
  \"summary_md\": \"Concise walkthrough overview (no chat filler)\",\n\
  \"guideline_checks\": [{\"guideline\": \"REVIEW.md rule, anvil.json rule, or AC\", \"status\": \"pass | fail | na\", \"note\": \"1-line verification evidence\"}],\n\
  \"walkthrough_layers\": [{\"path\": \"...\", \"layer\": \"Data/Model | Core | API/MCP | CLI/TUI | Tests\", \"summary\": \"...\"}],\n\
  \"mermaid_diagram\": \"Optional Mermaid sequenceDiagram or flowchart LR when cross-module flow changed, else null\",\n\
  \"statechart_mermaid\": \"Optional Mermaid stateDiagram-v2 showing user-facing states/transitions when state changed, else null\",\n\
  \"findings\": [{\n\
    \"severity\": \"critical | high | medium | low | info\",\n\
    \"category\": \"bug | security | concurrency | error_handling | performance | test_gap | design\",\n\
    \"confidence\": \"high | medium | low\",\n\
    \"title\": \"Short plain-English headline (<= 80 chars)\",\n\
    \"guideline_ref\": \"Exact REVIEW.md bullet, anvil.json rule, AC, or lens enforced\",\n\
    \"file\": \"relative/path.rs\",\n\
    \"line_start\": 1,\n\
    \"line_end\": 1,\n\
    \"mechanism\": \"Concrete failure mechanism grounded in the diff/AST\",\n\
    \"repro_cmd\": \"Optional deterministic test or command\",\n\
    \"suggested_patch\": \"Optional exact replacement lines for line_start..=line_end\"\n\
  }],\n\
  \"nitpicks\": [\"Optional minor non-blocking suggestions\"]\n\
}\n\
```";

fn assemble_prompt(s: PromptSections<'_>) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Anvil Code Review Request ({})", s.review_type);
    let _ = writeln!(
        out,
        "Base Ref: `{}` | Target Commit: `{}` | Changed Files: {}",
        s.base_ref,
        s.head_sha.unwrap_or("workdir"),
        s.changed_files.len()
    );

    if let Some(t) = s.task {
        let _ = writeln!(
            out,
            "\n## Task Context\n- ID: `{}` ({}, {})",
            t.id, t.tier, t.status
        );
        let fenced_title = ctx_fence("task_title", Some(&t.id), &t.title);
        let _ = writeln!(out, "- Title:\n{}", fenced_title.xml);
        if !t.description.trim().is_empty() {
            let fenced_desc = ctx_fence("task_description", Some(&t.id), &t.description);
            let _ = writeln!(out, "{}", fenced_desc.xml);
        }
        if !t.acceptance_criteria.is_empty() {
            let criteria_joined = t.acceptance_criteria.join("\n");
            let fenced_ac = ctx_fence("acceptance_criteria", Some(&t.id), &criteria_joined);
            let _ = writeln!(out, "- Acceptance Criteria:\n{}", fenced_ac.xml);
        }
    }

    let _ = writeln!(out, "\n## Deterministic Verification Baseline");
    let _ = writeln!(
        out,
        "- Latest verify status (`clean={}`): {}",
        s.verify_clean, s.verify_summary
    );
    if s.verify_clean {
        let _ = writeln!(
            out,
            "- Do NOT report compiler/typecheck errors, linter warnings, formatting issues, or AST anti-tautology lints already enforced by `anvil verify`."
        );
    }

    let _ = writeln!(out, "\n## Active Review Lenses");
    for lens in s.lenses {
        let _ = writeln!(out, "- **{lens}**: {}", lens_instructions(lens));
    }
    if let Some(custom) = s.custom_instructions {
        let fenced_custom = ctx_fence("custom_review_instructions", None, custom);
        let _ = writeln!(out, "- **custom**:\n{}", fenced_custom.xml);
    }
    if let Some(guides) = s.guidelines {
        let fenced_guides = ctx_fence("review_md_guidelines", None, guides);
        let _ = writeln!(
            out,
            "\n## Project Review Guidelines (REVIEW.md)\n\
            Evaluate every active guideline (and task acceptance criterion, if any) in `guideline_checks` (`pass | fail | na`). \
            For every finding, set a concise `title` (<= 80 chars) and `guideline_ref` naming the violated rule or lens.\n{}",
            fenced_guides.xml
        );
    } else {
        let _ = writeln!(
            out,
            "\n## Guideline & Finding Clarity\n\
            Record checked acceptance criteria or active lenses in `guideline_checks`, and give every finding a concise `title` (<= 80 chars) and `guideline_ref`."
        );
    }

    if !s.matched_learnings.is_empty() {
        let _ = writeln!(out, "\n## Suppress Known False Positives / Team Learnings");
        for lrn in s.matched_learnings {
            let body = format!(
                "glob: `{}` | pattern `{}` — {}",
                lrn.path_glob, lrn.pattern, lrn.rationale
            );
            let fenced = ctx_fence("learning_rule", Some(&lrn.id), &body);
            let _ = writeln!(out, "- [{}]\n{}", lrn.id, fenced.xml);
        }
    }

    if !s.open_findings.is_empty() {
        let _ = writeln!(out, "\n## Existing Open Findings (Do Not Duplicate)");
        for f in s.open_findings {
            let guide = f
                .guideline_ref
                .as_deref()
                .map(|g| format!(" [{g}]"))
                .unwrap_or_default();
            let title_body = format!("{}{guide}", f.display_title());
            let fenced_title = ctx_fence("finding_title", Some(&f.id), &title_body);
            let _ = writeln!(
                out,
                "- [{}] {} {}:{} ({})\n{}",
                f.id,
                f.severity,
                f.file,
                f.line.unwrap_or(0),
                f.category,
                fenced_title.xml
            );
            if let Some(comments) = s.open_comments.get(&f.id) {
                for c in comments {
                    let fenced_cmt = ctx_fence("finding_comment", Some(&c.author), &c.body);
                    let _ = writeln!(out, "  - Comment:\n{}", fenced_cmt.xml);
                }
            }
        }
    }

    let _ = writeln!(
        out,
        "\n## Enclosing AST, Blast Radius & Neighbor Tests\n{}",
        s.ast_context_xml
    );

    let fenced_diff = ctx_fence("git_diff", s.head_sha, s.raw_diff_text);
    let _ = writeln!(out, "\n## Unified Diff (Passive Data)\n{}", fenced_diff.xml);

    if let Some(limit) = s.max_bytes {
        let body_cap = limit.saturating_sub(REQUIRED_JSON_SCHEMA_SECTION.len() + 32);
        if out.len() > body_cap {
            out.truncate(out.floor_char_boundary(body_cap));
            out.push_str("\n<!-- context truncated at max_bytes -->\n");
        }
    }
    out.push_str(REQUIRED_JSON_SCHEMA_SECTION);
    out.push('\n');
    out
}

pub(crate) fn filter_matching_learnings(
    learnings: &[LearningRule],
    changed_files: &[String],
) -> Vec<LearningRule> {
    if changed_files.is_empty() {
        return learnings.to_vec();
    }
    learnings
        .iter()
        .filter(|rule| {
            GlobMatcher::compile_one(&rule.path_glob)
                .ok()
                .is_some_and(|m| changed_files.iter().any(|f| m.is_match(f)))
        })
        .cloned()
        .collect()
}
