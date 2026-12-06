use std::collections::BTreeSet;
use std::path::Path;

use anvil_git::{resolve_task_root, try_head_sha};
use anvil_intent::{
    CompleteReviewJobInput, EnqueueReviewJobInput, Finding, FindingCategory, FindingConfidence,
    FindingSeverity, GlobMatcher, GuidelineCheck, GuidelineCheckStatus, IntentStore, LearningRule,
    OpenFindingInput, ReviewJob, ReviewVerdict, RiskLevel, WalkthroughFile, clean_opt_text,
    validate_rel_path_syntax,
};
use serde::{Deserialize, Serialize};

use crate::config::load_review_config;
use crate::error::{Result, ReviewError};
use crate::findings::open_finding_in_store;

/// Single finding object emitted by an AI code reviewer.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RawFindingOutput {
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub confidence: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub guideline_ref: Option<String>,
    pub file: String,
    #[serde(alias = "line_start")]
    pub line: Option<u32>,
    #[serde(default)]
    pub line_end: Option<u32>,
    pub mechanism: String,
    #[serde(default)]
    pub repro_cmd: Option<String>,
    #[serde(default)]
    pub suggested_patch: Option<String>,
    #[serde(default)]
    pub reviewer_model: Option<String>,
}

#[derive(Deserialize)]
struct RawGuidelineCheck {
    guideline: String,
    status: String,
    #[serde(default)]
    note: String,
}

fn deserialize_guideline_checks<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<GuidelineCheck>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Vec::<RawGuidelineCheck>::deserialize(deserializer)?;
    raw.into_iter()
        .map(|item| {
            let status = item
                .status
                .parse::<GuidelineCheckStatus>()
                .map_err(serde::de::Error::custom)?;
            Ok(GuidelineCheck {
                guideline: item.guideline,
                status,
                note: item.note,
            })
        })
        .collect()
}

/// Structured CodeRabbit-style JSON payload expected from reviewers.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RawReviewOutput {
    #[serde(default)]
    pub effort_score: Option<u8>,
    #[serde(default)]
    pub risk_level: Option<String>,
    #[serde(default)]
    pub summary_md: Option<String>,
    #[serde(default)]
    pub walkthrough_layers: Vec<WalkthroughFile>,
    #[serde(default, deserialize_with = "deserialize_guideline_checks")]
    pub guideline_checks: Vec<GuidelineCheck>,
    #[serde(default)]
    pub mermaid_diagram: Option<String>,
    #[serde(default)]
    pub statechart_mermaid: Option<String>,
    #[serde(default)]
    pub findings: Vec<RawFindingOutput>,
    #[serde(default)]
    pub nitpicks: Vec<String>,
    #[serde(default)]
    pub reviewer_model: Option<String>,
}

/// Input to synthesize and persist one or more reviewer outputs into `.anvil/state.db`.
#[derive(Debug, Clone, Default)]
pub struct IngestReviewInput {
    pub job_id: Option<String>,
    pub task_id: Option<String>,
    pub commit_sha: Option<String>,
    pub base_ref: Option<String>,
    pub review_type: Option<String>,
    pub agent_backend: Option<String>,
    pub prompt_hash: Option<String>,
    pub duration_ms: Option<i64>,
    pub panel_outputs: Vec<String>,
}

/// Result of synthesizing panel outputs, filtering noise/learnings, and recording findings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewIngestReport {
    pub job: ReviewJob,
    pub opened_findings: Vec<Finding>,
    pub suppressed_by_learnings: usize,
    pub filtered_to_nitpicks: usize,
    pub deduplicated_panel_clusters: usize,
}

#[derive(Debug, Clone)]
struct NormalizedCandidate {
    severity: FindingSeverity,
    category: FindingCategory,
    confidence: FindingConfidence,
    title: Option<String>,
    guideline_ref: Option<String>,
    file: String,
    line: Option<u32>,
    line_end: Option<u32>,
    mechanism: String,
    repro_cmd: Option<String>,
    suggested_patch: Option<String>,
    models: BTreeSet<String>,
}

/// Parses raw JSON (or fenced ```json ... ``` markdown) emitted by a reviewer.
pub fn extract_json_payload(raw_text: &str) -> Result<RawReviewOutput> {
    let trimmed = raw_text.trim();
    if let Ok(parsed) = serde_json::from_str::<RawReviewOutput>(trimmed) {
        return Ok(parsed);
    }

    // Try all fenced code blocks (preferring ```json blocks).
    let mut json_blocks = Vec::new();
    let mut other_blocks = Vec::new();
    let mut search = trimmed;
    while let Some(start) = search.find("```") {
        let after_fence = &search[start + 3..];
        let Some(nl) = after_fence.find('\n') else {
            break;
        };
        let lang = after_fence[..nl].trim().to_ascii_lowercase();
        let rest = &after_fence[nl + 1..];
        let Some(end) = rest.find("```") else {
            break;
        };
        let block = rest[..end].trim();
        if lang == "json" {
            json_blocks.push(block);
        } else {
            other_blocks.push(block);
        }
        search = &rest[end + 3..];
    }
    for block in json_blocks.into_iter().chain(other_blocks) {
        if let Ok(parsed) = serde_json::from_str::<RawReviewOutput>(block) {
            return Ok(parsed);
        }
    }

    // Fallback: outermost `{ ... }` object slice
    if let (Some(l), Some(r)) = (trimmed.find('{'), trimmed.rfind('}'))
        && r > l
    {
        return Ok(serde_json::from_str::<RawReviewOutput>(&trimmed[l..=r])?);
    }

    Err(ReviewError::InvalidInput(
        "could not parse structured review JSON payload".to_string(),
    ))
}

/// Synthesizes one or more reviewer outputs, deduplicates panel findings, filters via learnings/thresholds,
/// and records the resulting `ReviewJob` + `Finding` rows in `.anvil/state.db`.
pub fn ingest_review_output(
    workspace_root: impl AsRef<Path>,
    input: IngestReviewInput,
) -> Result<ReviewIngestReport> {
    if input.panel_outputs.is_empty() {
        return Err(ReviewError::InvalidInput(
            "ingest_review_output requires at least one reviewer output".to_string(),
        ));
    }

    let root = workspace_root.as_ref();
    let store = IntentStore::open(root)?;
    if let Some(ref jid) = input.job_id {
        store.get_review_job(jid)?;
    }
    let (config, _) = load_review_config(root)?;

    let mut parsed_panels = Vec::with_capacity(input.panel_outputs.len());
    for raw in &input.panel_outputs {
        parsed_panels.push(extract_json_payload(raw)?);
    }

    let task = store.resolve_active_task(input.task_id.as_deref())?;
    let task_id = input
        .task_id
        .clone()
        .or_else(|| task.as_ref().map(|t| t.id.clone()));
    let target_root = resolve_task_root(root, task_id.as_deref());
    let commit_sha = input
        .commit_sha
        .clone()
        .or_else(|| try_head_sha(&target_root).ok().flatten());
    let review_type = input
        .review_type
        .clone()
        .unwrap_or_else(|| "standard".to_string());
    let exhaustive = review_type == "exhaustive";

    // Merge walkthrough layers, summaries, diagrams, nitpicks, and effort/risk across panel.
    let mut effort_score: Option<u8> = None;
    let mut risk_level: Option<RiskLevel> = None;
    let mut summaries = Vec::new();
    let mut mermaid_diagram: Option<String> = None;
    let mut statechart_mermaid: Option<String> = None;
    let mut seen_layers = BTreeSet::new();
    let mut walkthrough_layers = Vec::new();
    let mut guideline_checks: Vec<GuidelineCheck> = Vec::new();
    let mut nitpicks = Vec::new();
    let mut panel_models = BTreeSet::new();
    let mut raw_candidates = Vec::new();

    for (idx, panel) in parsed_panels.into_iter().enumerate() {
        let default_model = panel
            .reviewer_model
            .clone()
            .unwrap_or_else(|| format!("reviewer-{}", idx + 1));
        panel_models.insert(default_model.clone());

        if let Some(e) = panel.effort_score {
            let clamped = e.clamp(1, 5);
            effort_score = Some(effort_score.map_or(clamped, |prev| prev.max(clamped)));
        }
        if let Some(ref r_str) = panel.risk_level
            && let Ok(r) = r_str.parse::<RiskLevel>()
        {
            risk_level = Some(risk_level.map_or(r, |prev| prev.max(r)));
        }
        if let Some(sum) = panel.summary_md
            && !sum.trim().is_empty()
        {
            summaries.push(sum.trim().to_string());
        }
        if mermaid_diagram.is_none()
            && let Some(m) = panel.mermaid_diagram
            && !m.trim().is_empty()
        {
            mermaid_diagram = Some(m.trim().to_string());
        }
        if statechart_mermaid.is_none()
            && let Some(sc) = panel.statechart_mermaid
            && !sc.trim().is_empty()
        {
            statechart_mermaid = Some(sc.trim().to_string());
        }
        for layer in panel.walkthrough_layers {
            if seen_layers.insert(layer.path.clone()) {
                walkthrough_layers.push(layer);
            }
        }
        merge_guideline_checks(&mut guideline_checks, panel.guideline_checks);
        nitpicks.extend(panel.nitpicks);

        for rf in panel.findings {
            let severity = rf
                .severity
                .as_deref()
                .map(str::parse::<FindingSeverity>)
                .transpose()?
                .unwrap_or_default();
            let category = rf
                .category
                .as_deref()
                .map(str::parse::<FindingCategory>)
                .transpose()?
                .unwrap_or_default();
            let confidence = rf
                .confidence
                .as_deref()
                .map(str::parse::<FindingConfidence>)
                .transpose()?
                .unwrap_or_default();
            let model = rf.reviewer_model.unwrap_or_else(|| default_model.clone());
            panel_models.insert(model.clone());

            let file_trimmed = rf.file.trim();
            let clean_file = if file_trimmed.is_empty() {
                String::new()
            } else {
                validate_rel_path_syntax(file_trimmed)?
                    .to_string_lossy()
                    .replace('\\', "/")
            };

            let mut models = BTreeSet::new();
            models.insert(model);
            raw_candidates.push(NormalizedCandidate {
                severity,
                category,
                confidence,
                title: clean_opt_text(rf.title),
                guideline_ref: clean_opt_text(rf.guideline_ref),
                file: clean_file,
                line: rf.line,
                line_end: rf.line_end.or(rf.line),
                mechanism: rf.mechanism.trim().to_string(),
                repro_cmd: rf.repro_cmd,
                suggested_patch: rf.suggested_patch,
                models,
            });
        }
    }

    let pre_cluster_len = raw_candidates.len();
    let clustered = cluster_panel_findings(raw_candidates);
    let deduplicated_panel_clusters = pre_cluster_len.saturating_sub(clustered.len());

    let active_learnings = store.list_learnings(true)?;
    let compiled_learnings: Vec<(&LearningRule, GlobMatcher, String)> = active_learnings
        .iter()
        .filter(|r| r.active)
        .filter_map(|r| {
            GlobMatcher::compile_one(&r.path_glob)
                .ok()
                .map(|m| (r, m, r.pattern.to_ascii_lowercase()))
        })
        .collect();
    let existing_open = store.list_findings(task_id.as_deref(), true)?;

    let mut accepted = Vec::new();
    let mut suppressed_by_learnings = 0usize;
    let mut filtered_to_nitpicks = 0usize;

    for cand in clustered {
        if cand.file.is_empty() || cand.mechanism.is_empty() {
            continue;
        }
        if let Some(rule) = matching_learning(&compiled_learnings, &cand.file, &cand.mechanism) {
            store.increment_learning_hit(&rule.id)?;
            suppressed_by_learnings += 1;
            nitpicks.push(format!(
                "[suppressed by {}] {}:{} — {}",
                rule.id,
                cand.file,
                cand.line.unwrap_or(0),
                cand.mechanism
            ));
            continue;
        }

        let below_sev = cand.severity < config.min_severity;
        let below_conf = cand.confidence < config.min_confidence;
        if !exhaustive && (below_sev || below_conf || cand.category == FindingCategory::Nitpick) {
            filtered_to_nitpicks += 1;
            nitpicks.push(format!(
                "[{}/{}] {}:{} — {}",
                cand.severity,
                cand.confidence,
                cand.file,
                cand.line.unwrap_or(0),
                cand.mechanism
            ));
            continue;
        }

        // Skip duplicating an already-open identical finding.
        let dup_existing = existing_open.iter().any(|ex| {
            ex.file == cand.file
                && lines_overlap(ex.line, ex.line_end, cand.line, cand.line_end, 3)
                && token_jaccard(&ex.mechanism, &cand.mechanism) >= 0.6
        });
        if dup_existing {
            continue;
        }

        accepted.push(cand);
    }

    let panel_list: Vec<String> = panel_models.into_iter().collect();
    let job_id = match input.job_id {
        Some(id) => id,
        None => {
            store
                .enqueue_review_job(EnqueueReviewJobInput {
                    task_id: task_id.clone(),
                    commit_sha: commit_sha.clone(),
                    base_ref: input.base_ref.clone(),
                    review_type: review_type.clone(),
                    panel_models: panel_list.clone(),
                    agent_backend: input.agent_backend.clone(),
                    prompt_hash: input.prompt_hash.clone(),
                })?
                .id
        }
    };

    let mut opened_findings = Vec::with_capacity(accepted.len());
    for cand in accepted {
        let model_label = if cand.models.is_empty() {
            None
        } else {
            Some(cand.models.into_iter().collect::<Vec<_>>().join("+"))
        };
        let f = open_finding_in_store(
            &store,
            root,
            OpenFindingInput {
                task_id: task_id.clone(),
                severity: cand.severity,
                title: cand.title,
                guideline_ref: cand.guideline_ref,
                file: cand.file,
                line: cand.line,
                line_end: cand.line_end,
                category: Some(cand.category),
                confidence: Some(cand.confidence),
                mechanism: cand.mechanism,
                repro_cmd: cand.repro_cmd,
                reviewer_model: model_label,
                hunk_hash: None,
                suggested_patch: cand.suggested_patch,
                commit_sha: commit_sha.clone(),
                review_job_id: Some(job_id.clone()),
            },
        )?;
        opened_findings.push(f);
    }

    let verdict = if !opened_findings.is_empty() {
        ReviewVerdict::Fail
    } else if !nitpicks.is_empty() {
        ReviewVerdict::PassWithNitpicks
    } else {
        ReviewVerdict::Pass
    };

    let summary_md = if summaries.is_empty() {
        None
    } else if panel_list.len() > 1 {
        Some(format!(
            "[panel: {}] {}",
            panel_list.join(", "),
            summaries.join("\n\n")
        ))
    } else {
        Some(summaries.join("\n\n"))
    };

    let job = store.complete_review_job(CompleteReviewJobInput {
        id: job_id,
        verdict,
        effort_score,
        risk_level,
        summary_md,
        walkthrough_layers,
        guideline_checks,
        mermaid_diagram,
        statechart_mermaid,
        nitpicks,
        panel_models: Some(panel_list),
        agent_backend: input.agent_backend,
        prompt_hash: input.prompt_hash,
        duration_ms: input.duration_ms,
    })?;

    Ok(ReviewIngestReport {
        job,
        opened_findings,
        suppressed_by_learnings,
        filtered_to_nitpicks,
        deduplicated_panel_clusters,
    })
}

fn cluster_panel_findings(candidates: Vec<NormalizedCandidate>) -> Vec<NormalizedCandidate> {
    let mut clusters: Vec<NormalizedCandidate> = Vec::new();
    for cand in candidates {
        if let Some(existing) = clusters.iter_mut().find(|ex| {
            ex.file == cand.file
                && lines_overlap(ex.line, ex.line_end, cand.line, cand.line_end, 3)
                && (ex.category == cand.category
                    || token_jaccard(&ex.mechanism, &cand.mechanism) >= 0.35)
        }) {
            if cand.severity > existing.severity {
                existing.severity = cand.severity;
            }
            // Consensus across multiple distinct models promotes confidence to High.
            for m in cand.models {
                existing.models.insert(m);
            }
            if existing.models.len() > 1 {
                existing.confidence = FindingConfidence::High;
            } else if cand.confidence > existing.confidence {
                existing.confidence = cand.confidence;
            }
            if existing.suggested_patch.is_none() {
                existing.suggested_patch = cand.suggested_patch;
            }
            if existing.repro_cmd.is_none() {
                existing.repro_cmd = cand.repro_cmd;
            }
            match (&existing.title, &cand.title) {
                (None, Some(t)) => existing.title = Some(t.clone()),
                (Some(cur), Some(new_t)) if new_t.len() < cur.len() => {
                    existing.title = Some(new_t.clone());
                }
                _ => {}
            }
            if existing.guideline_ref.is_none() {
                existing.guideline_ref = cand.guideline_ref;
            }
            if cand.mechanism.len() > existing.mechanism.len() {
                existing.mechanism = cand.mechanism;
            }
        } else {
            clusters.push(cand);
        }
    }
    clusters
}

pub(crate) fn lines_overlap(
    a_start: Option<u32>,
    a_end: Option<u32>,
    b_start: Option<u32>,
    b_end: Option<u32>,
    tolerance: u32,
) -> bool {
    match (a_start, b_start) {
        (Some(as1), Some(bs1)) => {
            let ae1 = a_end.unwrap_or(as1).max(as1);
            let be1 = b_end.unwrap_or(bs1).max(bs1);
            as1 <= be1.saturating_add(tolerance) && bs1 <= ae1.saturating_add(tolerance)
        }
        _ => true,
    }
}

pub(crate) fn token_jaccard(a: &str, b: &str) -> f64 {
    let tok_a = word_tokens(a);
    let tok_b = word_tokens(b);
    if tok_a.is_empty() && tok_b.is_empty() {
        return 1.0;
    }
    let inter = tok_a.intersection(&tok_b).count();
    let union = tok_a.union(&tok_b).count();
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

fn word_tokens(s: &str) -> BTreeSet<String> {
    s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| w.len() >= 3)
        .map(|w| w.to_ascii_lowercase())
        .collect()
}

fn matching_learning<'a>(
    learnings: &[(&'a LearningRule, GlobMatcher, String)],
    file: &str,
    mechanism: &str,
) -> Option<&'a LearningRule> {
    let mech_lower = mechanism.to_ascii_lowercase();
    for (rule, matcher, pat_lower) in learnings {
        if !matcher.is_match(file) {
            continue;
        }
        if !pat_lower.is_empty()
            && (mech_lower.contains(pat_lower) || token_jaccard(&mech_lower, pat_lower) >= 0.5)
        {
            return Some(rule);
        }
    }
    None
}

fn check_severity_rank(status: GuidelineCheckStatus) -> u8 {
    match status {
        GuidelineCheckStatus::Fail => 2,
        GuidelineCheckStatus::Pass => 1,
        GuidelineCheckStatus::Na => 0,
    }
}

fn merge_guideline_checks(acc: &mut Vec<GuidelineCheck>, incoming: Vec<GuidelineCheck>) {
    for gc in incoming {
        let guideline = gc.guideline.trim().to_string();
        if guideline.is_empty() {
            continue;
        }
        let note = gc.note.trim().to_string();
        let key = guideline.to_ascii_lowercase();
        if let Some(existing) = acc
            .iter_mut()
            .find(|e| e.guideline.to_ascii_lowercase() == key)
        {
            let incoming_rank = check_severity_rank(gc.status);
            let existing_rank = check_severity_rank(existing.status);
            if incoming_rank > existing_rank {
                existing.status = gc.status;
                existing.note = note;
            } else if incoming_rank == existing_rank && existing.note.is_empty() && !note.is_empty()
            {
                existing.note = note;
            }
        } else {
            acc.push(GuidelineCheck {
                guideline,
                status: gc.status,
                note,
            });
        }
    }
}
