//! SARIF-lite findings store, AST-enriched AI code review engine, transcript-free PR distiller, and repo doctor for `anvil`.

pub mod compact;
pub mod config;
pub mod doctor;
pub mod error;
pub mod findings;
pub mod format;
pub mod ingest;
pub mod init;
pub mod insights;
pub mod packet;
pub mod pr;
pub mod worker;

pub use compact::{
    CompactActionKind, CompactEntry, CompactReport, apply_finding_patch, compact_findings,
    finding_comment, finding_comment_list,
};
pub use config::{
    AgentBackendSpec, CustomReviewType, ReviewConfig, WorkerConfig, lens_instructions,
    load_review_config, load_worker_config, parse_review_md, resolve_lenses,
    set_review_auto_enqueue,
};
pub use doctor::{
    DoctorIssue, DoctorOptions, DoctorReport, GardenAudit, GardenViolation, IssueLevel,
    doctor_check, doctor_check_with_options,
};
pub use error::{Result, ReviewError};
pub use findings::{finding_list, finding_open, finding_resolve, task_close};
pub use format::{
    DiffLine, FindingDetail, FindingFilter, build_patch_diff_lines, filter_and_sort_findings,
    format_finding_detail_text, format_finding_location, format_findings_markdown,
    format_findings_text, format_review_job_text, format_review_jobs_text, guideline_counts,
    load_finding_detail, short_sha, sort_findings_actionable,
};
pub use ingest::{
    IngestReviewInput, RawFindingOutput, RawReviewOutput, ReviewIngestReport, extract_json_payload,
    ingest_review_output,
};
pub use init::{CORE_SKILLS, InitOptions, InitReport, init_workspace, init_workspace_with_options};
pub use insights::{
    CandidateLearning, CategoryStat, GraduationCandidate, GraduationKind, HotspotStat,
    InsightsReport, generate_insights, promote_wontfix_to_learning,
};
pub use packet::{ReviewPackOptions, ReviewPacket, build_review_packet};
pub use pr::{PrBundle, ReviewWalkthroughSummary, pr_bundle, pr_bundle_with_walkthrough};
pub use worker::{
    QueuedReviewPacket, RefineReport, RunReviewOptions, WorkerRunResult, enqueue_and_pack_review,
    enqueue_commit_review, refine_task, run_review_job, run_review_job_with_options,
};
