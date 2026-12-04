use std::collections::BTreeMap;
use std::path::Path;

use anvil_intent::{
    CreateLearningInput, FindingCategory, FindingStatus, IntentStore, LearningRule,
};
use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Per-file defect hotspot statistics mined from `.anvil/state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotspotStat {
    pub file: String,
    pub total_findings: usize,
    pub open_findings: usize,
    pub wont_fix_findings: usize,
}

/// Finding count grouped by category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryStat {
    pub category: FindingCategory,
    pub count: usize,
}

/// Aggregated cross-session review insights and candidate learnings/guidelines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InsightsReport {
    pub total_findings: usize,
    pub open_findings: usize,
    pub wont_fix_findings: usize,
    pub total_reviews: usize,
    pub active_learnings: usize,
    pub hotspots: Vec<HotspotStat>,
    pub categories: Vec<CategoryStat>,
    pub candidate_learnings: Vec<CandidateLearning>,
    pub suggested_guidelines: Vec<String>,
}

/// Candidate learning extracted from `wont_fix` findings not yet recorded in `learnings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateLearning {
    pub source_finding_id: String,
    pub path_glob: String,
    pub pattern: String,
    pub rationale: String,
}

/// Mines `.anvil/state.db` findings, rebuttals, and review history for recurring patterns and learnings.
pub fn generate_insights(
    workspace_root: impl AsRef<Path>,
    min_occurrences: usize,
) -> Result<InsightsReport> {
    let store = IntentStore::open_readonly(workspace_root)?;
    let findings = store.list_findings(None, false)?;
    let reviews = store.list_review_jobs(None, None)?;
    let learnings = store.list_learnings(true)?;

    let mut file_map: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    let mut cat_map: BTreeMap<&'static str, (FindingCategory, usize)> = BTreeMap::new();
    let mut open_findings = 0usize;
    let mut wont_fix_findings = 0usize;
    let mut candidate_learnings = Vec::new();

    let linked_sources: std::collections::HashSet<&str> = learnings
        .iter()
        .filter_map(|l| l.source_finding_id.as_deref())
        .collect();

    for f in &findings {
        let entry = file_map.entry(f.file.clone()).or_insert((0, 0, 0));
        entry.0 += 1;
        match f.status {
            FindingStatus::Open => {
                open_findings += 1;
                entry.1 += 1;
            }
            FindingStatus::WontFix => {
                wont_fix_findings += 1;
                entry.2 += 1;
                if !linked_sources.contains(f.id.as_str()) {
                    let rationale = f
                        .resolution_note
                        .clone()
                        .unwrap_or_else(|| "Marked wont_fix during review".to_string());
                    candidate_learnings.push(CandidateLearning {
                        source_finding_id: f.id.clone(),
                        path_glob: f.file.clone(),
                        pattern: f.mechanism.clone(),
                        rationale,
                    });
                }
            }
            FindingStatus::Resolved => {}
        }

        let cat_entry = cat_map
            .entry(f.category.as_str())
            .or_insert((f.category, 0));
        cat_entry.1 += 1;
    }

    let threshold = min_occurrences.max(1);
    let mut hotspots: Vec<HotspotStat> = file_map
        .into_iter()
        .filter(|(_, (tot, _, _))| *tot >= threshold)
        .map(|(file, (total, open, wf))| HotspotStat {
            file,
            total_findings: total,
            open_findings: open,
            wont_fix_findings: wf,
        })
        .collect();
    hotspots.sort_by(|a, b| {
        b.total_findings
            .cmp(&a.total_findings)
            .then_with(|| a.file.cmp(&b.file))
    });

    let mut categories: Vec<CategoryStat> = cat_map
        .into_values()
        .map(|(category, count)| CategoryStat { category, count })
        .collect();
    categories.sort_by_key(|a| std::cmp::Reverse(a.count));

    let mut suggested_guidelines = Vec::new();
    for h in hotspots.iter().take(5) {
        if h.total_findings >= 2 {
            suggested_guidelines.push(format!(
                "Hotspot `{}` accumulated {} finding(s) ({} open, {} wont_fix); consider documenting invariants in REVIEW.md.",
                h.file, h.total_findings, h.open_findings, h.wont_fix_findings
            ));
        }
    }
    for c in categories.iter().take(3) {
        if c.count >= 2 {
            suggested_guidelines.push(format!(
                "Recurring `{}` findings ({}x): add explicit checklist item in REVIEW.md.",
                c.category, c.count
            ));
        }
    }

    Ok(InsightsReport {
        total_findings: findings.len(),
        open_findings,
        wont_fix_findings,
        total_reviews: reviews.len(),
        active_learnings: learnings.len(),
        hotspots,
        categories,
        candidate_learnings,
        suggested_guidelines,
    })
}

/// Promotes a `wont_fix` (or open) finding into an active `LearningRule` to suppress future repeats.
pub fn promote_wontfix_to_learning(
    workspace_root: impl AsRef<Path>,
    finding_id: &str,
    path_glob: Option<&str>,
    rationale: Option<&str>,
) -> Result<LearningRule> {
    let store = IntentStore::open(workspace_root)?;
    let finding = store.get_finding(finding_id)?;
    let note = rationale
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| finding.resolution_note.clone())
        .unwrap_or_else(|| "Suppressed via anvil learning promotion".to_string());

    if finding.status == FindingStatus::Open {
        store.resolve_finding(
            &finding.id,
            FindingStatus::WontFix,
            None,
            Some(note.clone()),
        )?;
    }

    let glob = path_glob
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&finding.file);

    Ok(store.add_learning(CreateLearningInput {
        path_glob: glob.to_string(),
        pattern: finding.mechanism,
        rationale: note,
        source_finding_id: Some(finding.id),
    })?)
}
