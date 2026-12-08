use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;

use anvil_ctx::{PackOptions, ctx_pack};
use anvil_git::{
    GitError, GitHealthMetrics, GitStatusSnapshot, HooksStatus, LineSnippet, OverrideToken,
    WorktreeLease, active_override_token, audit_snapshot_against_lease, git_health_metrics,
    git_status_snapshot, hooks_status, issue_override_token, read_lines_slice, resolve_task_root,
    worktree_close, worktree_list, worktree_open, worktree_prune,
};
use anvil_intent::{
    AnvilStats, AttentionState, CreateLearningInput, CreateTaskInput, Finding, FindingComment,
    FindingStatus, IntentEvent, IntentStore, LearningRule, ListTasksFilter, OpenFindingInput,
    RepoPolicy, ReviewJob, StopHookMode, Task, TaskMode, TaskStatus, TaskTier, UpdateTaskInput,
    WorkerConfig, load_repo_policy, load_worker_config, update_repo_policy, write_safe_under_root,
};
use anvil_review::{
    DoctorOptions, DoctorReport, InitOptions, InsightsReport, PrBundle, RefineReport, ReviewConfig,
    RunReviewOptions, WorkerRunResult, apply_finding_patch, compact_findings,
    doctor_check_with_options, enqueue_and_pack_review, finding_comment, finding_open,
    finding_resolve, generate_insights, init_workspace_with_options, load_review_config,
    pr_bundle_with_walkthrough, promote_wontfix_to_learning, refine_task,
    run_review_job_with_options, sort_findings_actionable, task_close,
};
use anvil_verify::{VerifyOptions, VerifyReport, verify_run, verify_status};
use anyhow::Result;

use super::modals::{
    AddLearningForm, ClaimTaskForm, CtxPackForm, EditTaskForm, ModalState, OpenFindingForm,
    PromptPreviewModal, RefineForm, ReviewRunnerChoice, RunReviewForm, VerifyOptionsForm,
};
use super::toggles::{HooksState, TogglesState};

/// Active tab in the `anvil` supervision TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview = 0,
    Worktrees = 1,
    Verify = 2,
    Findings = 3,
    DoctorPr = 4,
}

impl Tab {
    pub const ALL: [Tab; 5] = [
        Tab::Overview,
        Tab::Worktrees,
        Tab::Verify,
        Tab::Findings,
        Tab::DoctorPr,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Overview => "1 Tasks",
            Tab::Worktrees => "2 Workspaces",
            Tab::Verify => "3 Checks",
            Tab::Findings => "4 Review",
            Tab::DoctorPr => "5 Ship & PR",
        }
    }

    pub fn next(self) -> Self {
        let idx = (self as usize + 1) % Self::ALL.len();
        Self::ALL[idx]
    }

    pub fn prev(self) -> Self {
        let idx = (self as usize + Self::ALL.len() - 1) % Self::ALL.len();
        Self::ALL[idx]
    }
}

/// Active sub-view inside Tab 4 (`Review`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewTabView {
    #[default]
    Issues,
    Walkthrough,
    Insights,
}

/// Per-worktree live status + lease audit state.
#[derive(Debug, Clone)]
pub struct WorktreeRow {
    pub lease: WorktreeLease,
    pub status: Option<GitStatusSnapshot>,
    pub lease_violation: Option<String>,
}

/// Central command center application state.
pub struct App {
    pub workspace_root: PathBuf,
    pub plugin_dir_override: Option<PathBuf>,
    pub tab: Tab,
    pub modal: ModalState,
    pub should_quit: bool,

    pub tasks: Vec<Task>,
    pub selected_task: usize,
    pub worktrees: Vec<WorktreeRow>,
    pub selected_worktree: usize,
    pub all_findings: Vec<Finding>,
    pub findings: Vec<Finding>,
    pub selected_finding: usize,
    pub findings_open_only: bool,
    pub findings_task_only: bool,
    pub review_view: ReviewTabView,
    pub selected_finding_comments: Vec<FindingComment>,
    pub selected_finding_snippet: Option<LineSnippet>,
    pub review_jobs: Vec<ReviewJob>,
    pub insights_report: Option<InsightsReport>,
    pub learnings: Vec<LearningRule>,
    pub selected_learning: usize,

    pub needs_init: bool,
    pub repo_policy: Option<RepoPolicy>,
    pub review_config: ReviewConfig,
    pub worker_config: WorkerConfig,
    pub hooks_status: HooksStatus,
    pub repo_git: Option<GitStatusSnapshot>,
    pub active_override: Option<OverrideToken>,
    pub verify_opts: VerifyOptionsForm,
    pub verify_report: Option<VerifyReport>,
    pub doctor_garden: bool,
    pub doctor_report: Option<DoctorReport>,
    pub pr_with_walkthrough: bool,
    pub pr_preview: Option<PrBundle>,
    pub git_health: Option<GitHealthMetrics>,
    pub anvil_stats: Option<AnvilStats>,
    pub recent_events: Vec<IntentEvent>,

    pub detail_scroll: u16,
    pub banner_message: String,
    pub banner_is_error: bool,
    pub tick_count: u64,

    pub verifying: bool,
    verify_tx: mpsc::Sender<std::result::Result<VerifyReport, String>>,
    verify_rx: mpsc::Receiver<std::result::Result<VerifyReport, String>>,

    pub reviewing: bool,
    review_tx: mpsc::Sender<std::result::Result<WorkerRunResult, String>>,
    review_rx: mpsc::Receiver<std::result::Result<WorkerRunResult, String>>,

    pub refining: bool,
    refine_tx: mpsc::Sender<std::result::Result<RefineReport, String>>,
    refine_rx: mpsc::Receiver<std::result::Result<RefineReport, String>>,

    pub auditing_garden: bool,
    doctor_tx: mpsc::Sender<std::result::Result<DoctorReport, String>>,
    doctor_rx: mpsc::Receiver<std::result::Result<DoctorReport, String>>,
}

impl App {
    pub fn new(workspace_root: PathBuf) -> Result<Self> {
        let (verify_tx, verify_rx) = mpsc::channel();
        let (review_tx, review_rx) = mpsc::channel();
        let (refine_tx, refine_rx) = mpsc::channel();
        let (doctor_tx, doctor_rx) = mpsc::channel();
        let mut app = Self {
            workspace_root,
            plugin_dir_override: None,
            tab: Tab::Overview,
            modal: ModalState::None,
            should_quit: false,
            tasks: Vec::new(),
            selected_task: 0,
            worktrees: Vec::new(),
            selected_worktree: 0,
            all_findings: Vec::new(),
            findings: Vec::new(),
            selected_finding: 0,
            findings_open_only: true,
            findings_task_only: false,
            review_view: ReviewTabView::Issues,
            selected_finding_comments: Vec::new(),
            selected_finding_snippet: None,
            review_jobs: Vec::new(),
            insights_report: None,
            learnings: Vec::new(),
            selected_learning: 0,
            needs_init: false,
            repo_policy: None,
            review_config: ReviewConfig::default(),
            worker_config: WorkerConfig::default(),
            hooks_status: HooksStatus::default(),
            repo_git: None,
            active_override: None,
            verify_opts: VerifyOptionsForm::default(),
            verify_report: None,
            doctor_garden: false,
            doctor_report: None,
            pr_with_walkthrough: false,
            pr_preview: None,
            git_health: None,
            anvil_stats: None,
            recent_events: Vec::new(),
            detail_scroll: 0,
            banner_message: "Tip: 1-5 tabs · T toggles · v checks · g review · ? help".to_string(),
            banner_is_error: false,
            tick_count: 0,
            verifying: false,
            verify_tx,
            verify_rx,
            reviewing: false,
            review_tx,
            review_rx,
            refining: false,
            refine_tx,
            refine_rx,
            auditing_garden: false,
            doctor_tx,
            doctor_rx,
        };
        app.refresh()?;
        Ok(app)
    }

    pub fn selected_task_ref(&self) -> Option<&Task> {
        self.tasks.get(self.selected_task)
    }

    pub fn selected_worktree_ref(&self) -> Option<&WorktreeRow> {
        self.worktrees.get(self.selected_worktree)
    }

    pub fn selected_finding_ref(&self) -> Option<&Finding> {
        self.findings.get(self.selected_finding)
    }

    pub fn selected_learning_ref(&self) -> Option<&LearningRule> {
        self.learnings.get(self.selected_learning)
    }

    pub fn open_findings_count(&self) -> usize {
        self.all_findings
            .iter()
            .filter(|f| f.status == FindingStatus::Open)
            .count()
    }

    pub fn open_findings_for_task(&self, task_id: &str) -> usize {
        self.all_findings
            .iter()
            .filter(|f| f.status == FindingStatus::Open && f.task_id.as_deref() == Some(task_id))
            .count()
    }

    /// Reloads all state including Doctor and PR preview.
    pub fn refresh(&mut self) -> Result<()> {
        self.refresh_inner(true)
    }

    /// Lightweight periodic reload skipping full Doctor and PR diff regeneration.
    pub fn refresh_fast(&mut self) -> Result<()> {
        self.refresh_inner(self.tab == Tab::DoctorPr)
    }

    fn refresh_inner(&mut self, include_heavy: bool) -> Result<()> {
        self.needs_init = self.compute_needs_workspace_init();
        self.repo_policy = load_repo_policy(&self.workspace_root).ok().flatten();
        self.review_config = load_review_config(&self.workspace_root)
            .map(|(c, _)| c)
            .unwrap_or_default();
        self.worker_config = load_worker_config(&self.workspace_root).unwrap_or_default();
        self.hooks_status = hooks_status(&self.workspace_root).unwrap_or_default();

        let store = IntentStore::open_readonly(&self.workspace_root)?;
        self.tasks = store.list_tasks(ListTasksFilter::default())?;
        if self.selected_task >= self.tasks.len() {
            self.selected_task = self.tasks.len().saturating_sub(1);
        }

        self.recent_events = store.read_recent_events(25).unwrap_or_default();

        let leases = worktree_list(&self.workspace_root).unwrap_or_default();
        let mut rows = Vec::with_capacity(leases.len());
        for lease in leases {
            let status = if lease.worktree_path.exists() {
                git_status_snapshot(&lease.worktree_path).ok()
            } else {
                None
            };
            let lease_violation = status
                .as_ref()
                .and_then(|snap| audit_snapshot_against_lease(&lease, snap).err())
                .map(format_lease_violation);
            rows.push(WorktreeRow {
                lease,
                status,
                lease_violation,
            });
        }
        self.worktrees = rows;
        if self.selected_worktree >= self.worktrees.len() {
            self.selected_worktree = self.worktrees.len().saturating_sub(1);
        }

        self.all_findings = store.list_findings(None, false).unwrap_or_default();
        sort_findings_actionable(&mut self.all_findings);
        self.apply_findings_filters();
        self.review_jobs = store.list_review_jobs(None, None).unwrap_or_default();
        self.refresh_selected_finding_context(&store);

        self.learnings = store.list_learnings(true).unwrap_or_default();
        if self.selected_learning >= self.learnings.len() {
            self.selected_learning = self.learnings.len().saturating_sub(1);
        }
        if self.review_view == ReviewTabView::Insights {
            self.insights_report = generate_insights(&self.workspace_root, 1).ok();
        }

        self.repo_git = git_status_snapshot(&self.workspace_root).ok();
        self.active_override = active_override_token(&self.workspace_root);

        let task_id_opt = self.selected_task_ref().map(|t| t.id.clone());
        self.verify_report = verify_status(&self.workspace_root, task_id_opt.as_deref()).ok();
        if include_heavy {
            self.refresh_heavy(task_id_opt.as_deref());
        }
        Ok(())
    }

    pub fn refresh_heavy(&mut self, task_id: Option<&str>) {
        if !self.auditing_garden && !self.doctor_garden {
            self.doctor_report =
                doctor_check_with_options(&self.workspace_root, DoctorOptions { garden: false })
                    .ok();
        }
        self.pr_preview = pr_bundle_with_walkthrough(
            &self.workspace_root,
            task_id,
            None,
            self.pr_with_walkthrough,
        )
        .ok();
        self.git_health = git_health_metrics(&self.workspace_root, 30).ok();
        self.anvil_stats = IntentStore::open_readonly(&self.workspace_root)
            .ok()
            .and_then(|s| s.stats().ok());
    }

    pub fn poll_background(&mut self) {
        self.tick_count = self.tick_count.wrapping_add(1);
        while let Ok(res) = self.verify_rx.try_recv() {
            self.verifying = false;
            match res {
                Ok(report) => {
                    if report.clean_stamp {
                        self.set_info(format!(
                            "All checks passed on commit {}",
                            report.head_sha.chars().take(7).collect::<String>()
                        ));
                    } else {
                        let reason = report
                            .blocker
                            .as_ref()
                            .map(|b| format!("{}: {}", b.condition, b.evidence))
                            .unwrap_or_else(|| "checks failed".to_string());
                        self.set_error(format!("Checks failed — {reason}"));
                    }
                    let _ = self.refresh();
                }
                Err(err) => self.set_error(format!("Check error: {err}")),
            }
        }
        while let Ok(res) = self.review_rx.try_recv() {
            self.reviewing = false;
            match res {
                Ok(run) => {
                    let opened = run.ingest.opened_findings.len();
                    let verdict = run
                        .job
                        .verdict
                        .map(|v| format!("{v:?}"))
                        .unwrap_or_else(|| "completed".to_string());
                    self.set_info(format!(
                        "Review `{}` finished ({verdict}, {opened} finding(s))",
                        run.job.id
                    ));
                    let _ = self.refresh();
                }
                Err(err) => {
                    self.set_error(format!("Review failed: {err}"));
                    let _ = self.refresh();
                }
            }
        }
        while let Ok(res) = self.refine_rx.try_recv() {
            self.refining = false;
            match res {
                Ok(rep) => {
                    let status = if rep.clean {
                        format!(
                            "Refine `{}` passed in {} iter(s)",
                            rep.task_id, rep.iterations
                        )
                    } else if let Some(ref reason) = rep.breaker_reason {
                        reason.clone()
                    } else {
                        format!(
                            "Refine `{}` stopped after {} iter(s) ({} open finding(s))",
                            rep.task_id, rep.iterations, rep.remaining_open_findings
                        )
                    };
                    if rep.clean {
                        self.set_info(status.clone());
                    } else {
                        self.set_error(status.clone());
                    }
                    self.modal = ModalState::PromptPreview(PromptPreviewModal {
                        title: format!("Refine Report: {}", rep.task_id),
                        subtitle: status,
                        saved_path: None,
                        content: rep.history.join("\n"),
                        scroll: 0,
                    });
                    let _ = self.refresh();
                }
                Err(err) => {
                    self.set_error(format!("Refine error: {err}"));
                    let _ = self.refresh();
                }
            }
        }
        while let Ok(res) = self.doctor_rx.try_recv() {
            self.auditing_garden = false;
            match res {
                Ok(report) => {
                    if report.ok {
                        self.set_info(format!(
                            "Garden audit passed ({} checks)",
                            report.checks_passed
                        ));
                    } else {
                        self.set_error(format!(
                            "Garden audit found {} error(s), {} warning(s)",
                            report.errors.len(),
                            report.warnings.len()
                        ));
                    }
                    self.doctor_report = Some(report);
                }
                Err(err) => self.set_error(format!("Garden audit failed: {err}")),
            }
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        match self.tab {
            Tab::Overview => {
                if step_index(&mut self.selected_task, self.tasks.len(), delta) {
                    self.detail_scroll = 0;
                    self.refresh_selected_task_context();
                }
            }
            Tab::Worktrees => {
                if step_index(&mut self.selected_worktree, self.worktrees.len(), delta) {
                    self.detail_scroll = 0;
                }
            }
            Tab::Findings if self.review_view == ReviewTabView::Issues => {
                if step_index(&mut self.selected_finding, self.findings.len(), delta) {
                    self.detail_scroll = 0;
                    self.reload_selected_finding_context();
                }
            }
            Tab::Findings if self.review_view == ReviewTabView::Insights => {
                if step_index(&mut self.selected_learning, self.learnings.len(), delta) {
                    self.detail_scroll = 0;
                }
            }
            Tab::Findings | Tab::Verify | Tab::DoctorPr => {
                scroll_by(&mut self.detail_scroll, delta);
            }
        }
    }

    fn refresh_selected_task_context(&mut self) {
        let tid = self.selected_task_ref().map(|t| t.id.clone());
        self.verify_report = verify_status(&self.workspace_root, tid.as_deref()).ok();
        if self.findings_task_only {
            self.apply_findings_filters();
            self.reload_selected_finding_context();
        }
        if self.tab == Tab::DoctorPr {
            self.pr_preview = pr_bundle_with_walkthrough(
                &self.workspace_root,
                tid.as_deref(),
                None,
                self.pr_with_walkthrough,
            )
            .ok();
        }
    }

    fn apply_findings_filters(&mut self) {
        let active_tid = self.selected_task_ref().map(|t| t.id.as_str());
        self.findings = self
            .all_findings
            .iter()
            .filter(|f| !self.findings_open_only || f.status == FindingStatus::Open)
            .filter(|f| {
                !self.findings_task_only
                    || active_tid.is_none()
                    || f.task_id.as_deref() == active_tid
            })
            .cloned()
            .collect();
        if self.selected_finding >= self.findings.len() {
            self.selected_finding = self.findings.len().saturating_sub(1);
        }
    }

    fn run_action<T, E: std::fmt::Display>(
        &mut self,
        res: std::result::Result<T, E>,
        err_prefix: &str,
        on_ok: impl FnOnce(T) -> String,
    ) -> bool {
        match res {
            Ok(val) => {
                self.set_info(on_ok(val));
                let _ = self.refresh();
                true
            }
            Err(e) => {
                self.set_error(format!("{err_prefix}: {e}"));
                false
            }
        }
    }

    pub fn trigger_verify_async(&mut self) {
        if self.verifying {
            self.set_info("Checks are already running...");
            return;
        }
        let ws = self.workspace_root.clone();
        let task_id = self.selected_task_ref().map(|t| t.id.clone());
        let opts = self.verify_opts.clone();
        let tx = self.verify_tx.clone();
        self.verifying = true;
        self.set_info(match task_id.as_deref() {
            Some(id) => format!("Running {} checks for `{id}`...", opts.profile),
            None => format!("Running {} checks on workspace...", opts.profile),
        });

        std::thread::spawn(move || {
            let pkg = opts.package.trim();
            let res = verify_run(
                &ws,
                VerifyOptions {
                    task_id,
                    package: (!pkg.is_empty()).then(|| pkg.to_string()),
                    lang: opts.lang_override(),
                    base_ref: None,
                    profile: opts.profile,
                    update_baselines: opts.update_baselines,
                    scan_all_tests: opts.scan_all_tests,
                    scan_all_policy: opts.scan_all_policy,
                },
            )
            .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });
    }

    pub fn cycle_verify_profile(&mut self) {
        self.verify_opts.cycle_profile(true);
        self.set_info(format!("Verify profile -> {}", self.verify_opts.profile));
    }

    pub fn open_verify_options_modal(&mut self) {
        self.modal = ModalState::VerifyOptions(self.verify_opts.clone());
    }

    pub fn submit_verify_options_form(&mut self) {
        let ModalState::VerifyOptions(form) = &self.modal else {
            return;
        };
        self.verify_opts = form.clone();
        self.modal = ModalState::None;
        self.trigger_verify_async();
    }

    pub fn cycle_stop_hook_mode(&mut self) {
        let res = update_repo_policy(&self.workspace_root, |pol| {
            pol.stop_hook.mode = match pol.stop_hook.mode {
                StopHookMode::Off => StopHookMode::Policy,
                StopHookMode::Policy => StopHookMode::Verify,
                StopHookMode::Verify => StopHookMode::Off,
            };
            Ok(())
        });
        self.run_action(res, "Cannot update stop_hook", |pol| {
            format!(
                "Stop hook mode -> {} (profile: {})",
                pol.stop_hook.mode, pol.stop_hook.profile
            )
        });
    }

    pub fn cycle_selected_task_status(&mut self) {
        let Some(task) = self.selected_task_ref().cloned() else {
            self.set_error("No task selected.");
            return;
        };
        let next = match task.status {
            TaskStatus::Open => TaskStatus::InProgress,
            TaskStatus::InProgress => TaskStatus::InReview,
            TaskStatus::InReview | TaskStatus::Done => TaskStatus::Blocked,
            TaskStatus::Blocked | TaskStatus::Cancelled => TaskStatus::Open,
        };
        let res = IntentStore::open(&self.workspace_root).and_then(|s| {
            s.update_task(UpdateTaskInput {
                id: task.id.clone(),
                status: Some(next),
                ..Default::default()
            })
        });
        self.run_action(res, "Failed updating task status", |_| {
            format!("Task `{}` marked {}", task.id, task_status_label(next))
        });
    }

    pub fn toggle_selected_task_mode(&mut self) {
        let Some(task) = self.selected_task_ref().cloned() else {
            self.set_error("No task selected.");
            return;
        };
        let next = match task.mode {
            TaskMode::Implement => TaskMode::ReadOnly,
            TaskMode::ReadOnly => TaskMode::Implement,
        };
        let res = IntentStore::open(&self.workspace_root).and_then(|s| {
            s.update_task(UpdateTaskInput {
                id: task.id.clone(),
                mode: Some(next),
                ..Default::default()
            })
        });
        self.run_action(res, "Failed updating edit access", |_| {
            format!(
                "Task `{}` edit access -> {}",
                task.id,
                task_mode_label(next)
            )
        });
    }

    pub fn open_edit_task_modal(&mut self) {
        let Some(task) = self.selected_task_ref() else {
            self.set_error("No task selected.");
            return;
        };
        self.modal = ModalState::EditTask(EditTaskForm::from_task(task));
    }

    pub fn submit_edit_task_form(&mut self) {
        let ModalState::EditTask(form) = &self.modal else {
            return;
        };
        let title = form.title.trim().to_string();
        if title.is_empty() {
            self.set_error("Task title cannot be empty.");
            return;
        }
        let task_id = form.task_id.clone();
        let tier = form.selected_tier();
        let mode = form.selected_mode();
        let owned_paths = split_csv_globs(&form.owned_paths);
        let res = IntentStore::open(&self.workspace_root).and_then(|s| {
            s.update_task(UpdateTaskInput {
                id: task_id.clone(),
                title: Some(title),
                tier: Some(tier),
                mode: Some(mode),
                owned_paths: Some(owned_paths),
                ..Default::default()
            })
        });
        if self.run_action(res, "Failed updating task", |updated| {
            format!(
                "Updated `{}` ({}, {})",
                updated.id,
                task_tier_label(updated.tier),
                task_mode_label(updated.mode)
            )
        }) {
            self.modal = ModalState::None;
        }
    }

    pub fn open_claim_task_modal(&mut self) {
        let tid = self.selected_task_ref().map(|t| t.id.clone());
        self.modal = ModalState::ClaimTask(ClaimTaskForm::new(tid));
    }

    pub fn submit_claim_task_form(&mut self) {
        let ModalState::ClaimTask(form) = &self.modal else {
            return;
        };
        if form.sweep_only || form.task_id.is_none() {
            let res =
                IntentStore::open(&self.workspace_root).and_then(|s| s.sweep_expired_claims());
            if self.run_action(res, "Failed sweeping claims", |swept| {
                format!("Swept {} expired claim(s)", swept.len())
            }) {
                self.modal = ModalState::None;
            }
            return;
        }
        let tid = form.task_id.clone().unwrap_or_default();
        let actor = form.actor.trim().to_string();
        let ttl = form.ttl_secs();
        let res = IntentStore::open(&self.workspace_root)
            .and_then(|s| s.claim_task(&tid, &actor, ttl, false, true));
        if self.run_action(res, "Failed claiming task", |claimed| {
            format!("Claimed `{}` as `{actor}` ({ttl}s)", claimed.id)
        }) {
            self.modal = ModalState::None;
        }
    }

    pub fn open_ctx_pack_modal(&mut self) {
        let task = self.selected_task_ref();
        let policy = self.repo_policy.as_ref();
        self.modal = ModalState::CtxPack(CtxPackForm::new(task, policy));
    }

    pub fn submit_ctx_pack_form(&mut self) {
        let ModalState::CtxPack(form) = &self.modal else {
            return;
        };
        let label = form.scope_label().to_string();
        let mut feature = None;
        let mut scope_paths = Vec::new();
        if let Some(feat) = label.strip_prefix("Feature: ") {
            feature = Some(feat.to_string());
        } else if label.starts_with("Task: ") || label == "Custom globs" {
            scope_paths = split_csv_globs(&form.custom_scope);
        }
        let include_private = form.include_private;
        match ctx_pack(
            &self.workspace_root,
            PackOptions {
                scope_paths,
                target_files: Vec::new(),
                include_private,
                max_bytes: None,
                feature,
            },
        ) {
            Ok(packed) => {
                let rel = ".anvil/ctx-pack-latest.xml";
                let _ = write_safe_under_root(
                    &self.workspace_root,
                    Path::new(rel),
                    packed.xml.as_bytes(),
                    true,
                );
                let subtitle = format!(
                    "{} · {} file(s), {} B (saved {rel})",
                    label, packed.files_scanned, packed.packed_bytes
                );
                self.set_info(subtitle.clone());
                self.modal = ModalState::PromptPreview(PromptPreviewModal {
                    title: "AST Context Pack (ctx pack)".to_string(),
                    subtitle,
                    saved_path: Some(rel.to_string()),
                    content: packed.xml,
                    scroll: 0,
                });
            }
            Err(e) => self.set_error(format!("ctx pack failed: {e}")),
        }
    }

    pub fn open_worktree_for_selected_task(&mut self) {
        let Some(task) = self.selected_task_ref().cloned() else {
            self.set_error("Select a task in Tab 1 (Tasks) first.");
            return;
        };
        let res = worktree_open(
            &self.workspace_root,
            &task.id,
            None,
            task.owned_paths.clone(),
            None,
        );
        self.run_action(res, "Cannot open workspace", |lease| {
            format!(
                "Opened isolated workspace `{}` on branch `{}`",
                lease.worktree_path.display(),
                lease.branch
            )
        });
    }

    pub fn prompt_close_selected_worktree(&mut self) {
        let task_id = match self.tab {
            Tab::Worktrees => self
                .selected_worktree_ref()
                .map(|w| w.lease.task_id.clone()),
            _ => self
                .selected_task_ref()
                .filter(|t| t.worktree_path.is_some())
                .map(|t| t.id.clone()),
        };
        if let Some(tid) = task_id {
            self.modal = ModalState::ConfirmCloseWorktree { task_id: tid };
        } else {
            self.set_error("No active workspace selected to remove.");
        }
    }

    pub fn confirm_close_worktree(&mut self, task_id: &str) {
        let res = worktree_close(&self.workspace_root, task_id, false);
        self.modal = ModalState::None;
        self.run_action(
            res,
            &format!("Failed removing workspace `{task_id}`"),
            |()| format!("Removed workspace for `{task_id}`"),
        );
    }

    pub fn prompt_prune_worktrees(&mut self) {
        match worktree_prune(&self.workspace_root, true) {
            Ok(items) if items.is_empty() => {
                self.set_info("No stale worktrees or orphaned leases to prune.");
            }
            Ok(items) => {
                self.modal = ModalState::ConfirmPrune { items };
            }
            Err(e) => self.set_error(format!("Prune check failed: {e}")),
        }
    }

    pub fn confirm_prune_worktrees(&mut self) {
        let res = worktree_prune(&self.workspace_root, false);
        self.modal = ModalState::None;
        self.run_action(res, "Prune failed", |pruned| {
            format!("Pruned {} stale item(s)", pruned.len())
        });
    }

    pub fn open_hooks_modal(&mut self) {
        self.modal = ModalState::Hooks(HooksState::load(&self.workspace_root));
    }

    pub fn toggle_selected_hook(&mut self) {
        let ModalState::Hooks(state) = &mut self.modal else {
            return;
        };
        match state.toggle_selected(&self.workspace_root) {
            Ok(msg) => {
                self.hooks_status = state.status;
                self.set_info(msg);
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Git hook update failed: {e}")),
        }
    }

    pub fn open_toggles_modal(&mut self) {
        self.modal = ModalState::Toggles(TogglesState::load(
            &self.workspace_root,
            self.plugin_dir_override.as_deref(),
        ));
    }

    pub fn toggle_selected_setting(&mut self) {
        let ModalState::Toggles(state) = &mut self.modal else {
            return;
        };
        match state.toggle_selected(&self.workspace_root, self.plugin_dir_override.as_deref()) {
            Ok(msg) => {
                self.set_info(msg);
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Toggle failed: {e}")),
        }
    }

    pub fn open_run_review_modal(&mut self) {
        self.modal =
            ModalState::RunReview(RunReviewForm::new(&self.worker_config, &self.review_config));
    }

    pub fn submit_run_review_form(&mut self) {
        let ModalState::RunReview(form) = &self.modal else {
            return;
        };
        let runner = form.runner().clone();
        let include_workdir = form.include_workdir;
        let review_type = form.review_type().to_string();
        let task_id = self.selected_task_ref().map(|t| t.id.clone());

        match runner {
            ReviewRunnerChoice::QueueAndPack => {
                match enqueue_and_pack_review(
                    &self.workspace_root,
                    task_id.as_deref(),
                    Some(&review_type),
                    include_workdir,
                ) {
                    Ok(queued) => {
                        let rel = ".anvil/review-pack-latest.md";
                        let _ = write_safe_under_root(
                            &self.workspace_root,
                            Path::new(rel),
                            queued.packet.prompt.as_bytes(),
                            true,
                        );
                        let subtitle = format!(
                            "Queued {} ({}) · saved {rel} · run /code-review in Antigravity",
                            queued.job.id, queued.job.review_type
                        );
                        self.set_info(subtitle.clone());
                        self.modal = ModalState::PromptPreview(PromptPreviewModal {
                            title: format!("Review Pack Ready ({})", queued.job.id),
                            subtitle,
                            saved_path: Some(rel.to_string()),
                            content: queued.packet.prompt,
                            scroll: 0,
                        });
                        let _ = self.refresh();
                    }
                    Err(e) => self.set_error(format!("Review pack failed: {e}")),
                }
            }
            ReviewRunnerChoice::ConfiguredPanel | ReviewRunnerChoice::Preset(_) => {
                if self.reviewing {
                    self.set_info("A code review is already running...");
                    return;
                }
                let backend_override = match runner {
                    ReviewRunnerChoice::Preset(name) => Some(name),
                    _ => None,
                };
                let ws = self.workspace_root.clone();
                let tx = self.review_tx.clone();
                self.reviewing = true;
                self.modal = ModalState::None;
                self.set_info(format!("Running {review_type} code review..."));
                std::thread::spawn(move || {
                    let res = run_review_job_with_options(
                        &ws,
                        RunReviewOptions {
                            job_id: None,
                            task_id,
                            backend_override,
                            review_type: Some(review_type),
                            include_workdir,
                        },
                    )
                    .map_err(|e| e.to_string());
                    let _ = tx.send(res);
                });
            }
        }
    }

    pub fn open_refine_modal(&mut self) {
        let Some(task) = self.selected_task_ref() else {
            self.set_error("Select a task in Tab 1 first to run refine.");
            return;
        };
        self.modal = ModalState::Refine(RefineForm::new(task.id.clone(), &self.worker_config));
    }

    pub fn submit_refine_form(&mut self) {
        let ModalState::Refine(form) = &self.modal else {
            return;
        };
        if self.refining {
            self.set_info("Refine loop is already running...");
            return;
        }
        let fixer_cmd: Vec<String> = form
            .fixer_cmd
            .split_whitespace()
            .map(str::to_string)
            .collect();
        if fixer_cmd.is_empty() {
            self.set_error("Fixer command is required for refine loop.");
            return;
        }
        let task_id = form.task_id.clone();
        let max_iters = form.max_iters;
        let backend = form.backend_override();
        let ws = self.workspace_root.clone();
        let tx = self.refine_tx.clone();
        self.refining = true;
        self.modal = ModalState::None;
        self.set_info(format!(
            "Running refine loop on `{task_id}` (max {max_iters})..."
        ));

        std::thread::spawn(move || {
            let res = refine_task(&ws, &task_id, max_iters, &fixer_cmd, backend.as_deref())
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });
    }

    pub fn open_finding_modal(&mut self) {
        self.modal = ModalState::OpenFinding(OpenFindingForm::default());
    }

    pub fn submit_open_finding_form(&mut self) {
        let ModalState::OpenFinding(form) = &self.modal else {
            return;
        };
        let file = form.file.trim().to_string();
        let mechanism = form.mechanism.trim().to_string();
        if file.is_empty() || mechanism.is_empty() {
            self.set_error("Finding file and mechanism are required.");
            return;
        }
        let line_trim = form.line.trim();
        let line = if line_trim.is_empty() {
            None
        } else {
            match line_trim.parse::<u32>() {
                Ok(n) if n > 0 => Some(n),
                _ => {
                    self.set_error("Line must be a positive integer.");
                    return;
                }
            }
        };
        let title = (!form.title.trim().is_empty()).then(|| form.title.trim().to_string());
        let patch = (!form.patch.trim().is_empty()).then(|| form.patch.trim().to_string());
        let task_id = self.selected_task_ref().map(|t| t.id.clone());
        let res = finding_open(
            &self.workspace_root,
            OpenFindingInput {
                task_id,
                severity: form.severity(),
                title,
                file,
                line,
                mechanism,
                category: Some(form.category()),
                reviewer_model: Some("operator".to_string()),
                suggested_patch: patch,
                ..Default::default()
            },
        );
        if self.run_action(res, "Failed opening finding", |f| {
            format!("Opened finding `{}`", f.id)
        }) {
            self.modal = ModalState::None;
        }
    }

    pub fn resolve_selected_finding(&mut self, status: FindingStatus) {
        let Some(finding) = self.selected_finding_ref().cloned() else {
            self.set_error("No review issue selected.");
            return;
        };
        let res = finding_resolve(
            &self.workspace_root,
            &finding.id,
            status,
            None,
            Some("Resolved via anvil ui command center".to_string()),
        );
        self.run_action(res, "Failed updating review issue", |updated| {
            let sha = updated
                .resolved_sha
                .as_deref()
                .map(|s| s.chars().take(7).collect::<String>())
                .unwrap_or_else(|| "none".to_string());
            let status_label = match updated.status {
                FindingStatus::Open => "open",
                FindingStatus::Resolved => "fixed",
                FindingStatus::WontFix => "ignored",
            };
            format!(
                "Issue `{}` marked {status_label} (commit: {sha})",
                updated.id
            )
        });
    }

    fn reload_selected_finding_context(&mut self) {
        if let Ok(store) = IntentStore::open_readonly(&self.workspace_root) {
            self.refresh_selected_finding_context(&store);
        }
    }

    fn refresh_selected_finding_context(&mut self, store: &IntentStore) {
        let Some(f) = self.selected_finding_ref().cloned() else {
            self.selected_finding_comments.clear();
            self.selected_finding_snippet = None;
            return;
        };
        self.selected_finding_comments = store.list_finding_comments(&f.id).unwrap_or_default();
        self.selected_finding_snippet = f.line.and_then(|line| {
            let root = resolve_task_root(&self.workspace_root, f.task_id.as_deref());
            read_lines_slice(&root, &f.file, line, f.line_end, 4)
                .ok()
                .flatten()
        });
    }

    pub fn toggle_findings_filter(&mut self) {
        self.findings_open_only = !self.findings_open_only;
        self.detail_scroll = 0;
        self.apply_findings_filters();
        self.reload_selected_finding_context();
        self.set_info(if self.findings_open_only {
            "Showing open issues only"
        } else {
            "Showing all issues (including history)"
        });
    }

    pub fn toggle_findings_task_scope(&mut self) {
        self.findings_task_only = !self.findings_task_only;
        self.detail_scroll = 0;
        self.apply_findings_filters();
        self.reload_selected_finding_context();
        self.set_info(match (self.findings_task_only, self.selected_task_ref()) {
            (true, Some(t)) => format!("Showing issues for `{}` only", t.id),
            (true, None) => "Showing issues for active task (none selected)".to_string(),
            (false, _) => "Showing issues across all tasks".to_string(),
        });
    }

    pub fn toggle_findings_walkthrough_view(&mut self) {
        self.review_view = if self.review_view == ReviewTabView::Walkthrough {
            ReviewTabView::Issues
        } else {
            ReviewTabView::Walkthrough
        };
        self.detail_scroll = 0;
        self.set_info(match self.review_view {
            ReviewTabView::Walkthrough => "Showing Review Summary & Flow Diagram",
            _ => "Showing Review Issues",
        });
    }

    pub fn toggle_findings_insights_view(&mut self) {
        self.review_view = if self.review_view == ReviewTabView::Insights {
            ReviewTabView::Issues
        } else {
            ReviewTabView::Insights
        };
        self.detail_scroll = 0;
        if self.review_view == ReviewTabView::Insights {
            self.insights_report = generate_insights(&self.workspace_root, 1).ok();
            if let Ok(store) = IntentStore::open_readonly(&self.workspace_root) {
                self.learnings = store.list_learnings(true).unwrap_or_default();
            }
            self.set_info("Showing Review Insights & Active Learnings");
        } else {
            self.set_info("Showing Review Issues");
        }
    }

    pub fn open_add_learning_modal(&mut self) {
        self.modal = ModalState::AddLearning(AddLearningForm::default());
    }

    pub fn submit_add_learning_form(&mut self) {
        let ModalState::AddLearning(form) = &self.modal else {
            return;
        };
        let pattern = form.pattern.trim().to_string();
        let rationale = form.rationale.trim().to_string();
        let path_glob = form.path_glob.trim().to_string();
        let res = IntentStore::open(&self.workspace_root).and_then(|s| {
            s.add_learning(CreateLearningInput {
                path_glob,
                pattern,
                rationale,
                source_finding_id: None,
            })
        });
        if self.run_action(res, "Failed adding learning", |rule| {
            format!("Saved mute rule `{}`", rule.id)
        }) {
            self.modal = ModalState::None;
        }
    }

    pub fn deactivate_selected_learning(&mut self) {
        let Some(rule) = self.selected_learning_ref().cloned() else {
            self.set_error("No active learning rule selected.");
            return;
        };
        let res =
            IntentStore::open(&self.workspace_root).and_then(|s| s.deactivate_learning(&rule.id));
        self.run_action(res, "Failed removing learning", |r| {
            format!("Removed mute rule `{}`", r.id)
        });
    }

    pub fn apply_selected_finding_patch(&mut self) {
        let Some(finding) = self.selected_finding_ref().cloned() else {
            self.set_error("No review issue selected.");
            return;
        };
        let res = apply_finding_patch(&self.workspace_root, &finding.id, true);
        self.run_action(res, "Failed applying fix", |updated| {
            format!(
                "Applied fix and marked `{}` as fixed (`{}`)",
                updated.id, updated.file
            )
        });
    }

    pub fn open_comment_modal(&mut self) {
        let Some(finding) = self.selected_finding_ref() else {
            self.set_error("No review issue selected.");
            return;
        };
        self.modal = ModalState::FindingComment {
            finding_id: finding.id.clone(),
            body: String::new(),
        };
    }

    pub fn submit_finding_comment(&mut self) {
        let ModalState::FindingComment { finding_id, body } = &self.modal else {
            return;
        };
        let fid = finding_id.clone();
        let text = body.trim().to_string();
        if text.is_empty() {
            self.set_error("Comment body cannot be empty.");
            return;
        }
        let res = finding_comment(&self.workspace_root, &fid, "operator", &text);
        if self.run_action(res, "Failed adding comment", |_| {
            format!("Added comment to `{fid}`")
        }) {
            self.modal = ModalState::None;
        }
    }

    pub fn promote_selected_finding_to_learning(&mut self) {
        let Some(finding) = self.selected_finding_ref().cloned() else {
            self.set_error("No review issue selected.");
            return;
        };
        let res = promote_wontfix_to_learning(&self.workspace_root, &finding.id, None, None);
        self.run_action(res, "Failed saving mute rule", |rule| {
            format!(
                "Ignored `{}` and saved mute rule `{}` so future reviews skip this pattern",
                finding.id, rule.id
            )
        });
    }

    pub fn compact_open_findings(&mut self) {
        let tid = self.selected_task_ref().map(|t| t.id.clone());
        let res = compact_findings(&self.workspace_root, tid.as_deref(), false);
        self.run_action(res, "Cleanup failed", |rep| {
            format!(
                "Cleaned up issues: {} auto-resolved, {} updated ({} checked)",
                rep.resolved, rep.reanchored, rep.checked
            )
        });
    }

    pub fn toggle_doctor_garden(&mut self) {
        if self.auditing_garden {
            self.set_info("Garden audit is already running...");
            return;
        }
        self.doctor_garden = !self.doctor_garden;
        self.spawn_doctor_audit(self.doctor_garden);
    }

    pub fn refresh_doctor_async(&mut self) {
        if !self.auditing_garden {
            self.spawn_doctor_audit(self.doctor_garden);
        }
    }

    fn spawn_doctor_audit(&mut self, garden: bool) {
        let ws = self.workspace_root.clone();
        let tx = self.doctor_tx.clone();
        self.auditing_garden = true;
        self.set_info(if garden {
            "Running deep doctor --garden audit..."
        } else {
            "Running standard doctor hygiene audit..."
        });
        std::thread::spawn(move || {
            let res =
                doctor_check_with_options(&ws, DoctorOptions { garden }).map_err(|e| e.to_string());
            let _ = tx.send(res);
        });
    }

    pub fn toggle_pr_walkthrough(&mut self) {
        self.pr_with_walkthrough = !self.pr_with_walkthrough;
        let tid = self.selected_task_ref().map(|t| t.id.clone());
        self.pr_preview = pr_bundle_with_walkthrough(
            &self.workspace_root,
            tid.as_deref(),
            None,
            self.pr_with_walkthrough,
        )
        .ok();
        self.detail_scroll = 0;
        self.set_info(if self.pr_with_walkthrough {
            "PR summary includes code review walkthrough"
        } else {
            "PR summary uses concise Outcome/Verification/Risk only"
        });
    }

    pub fn export_pr_bundle(&mut self) {
        let tid = self.selected_task_ref().map(|t| t.id.clone());
        match pr_bundle_with_walkthrough(
            &self.workspace_root,
            tid.as_deref(),
            None,
            self.pr_with_walkthrough,
        ) {
            Ok(bundle) => {
                let rel = ".anvil/pr-bundle-latest.md";
                if let Err(e) = write_safe_under_root(
                    &self.workspace_root,
                    Path::new(rel),
                    bundle.markdown.as_bytes(),
                    true,
                ) {
                    self.set_error(format!("Failed saving PR bundle: {e}"));
                    return;
                }
                let copied = try_copy_to_clipboard(&bundle.markdown);
                self.pr_preview = Some(bundle);
                self.set_info(if copied {
                    format!("Saved PR summary to {rel} and copied to clipboard")
                } else {
                    format!("Saved PR summary to {rel}")
                });
            }
            Err(e) => self.set_error(format!("PR bundle failed: {e}")),
        }
    }

    pub fn copy_preview_to_clipboard(&mut self) {
        let ModalState::PromptPreview(prev) = &self.modal else {
            return;
        };
        if try_copy_to_clipboard(&prev.content) {
            self.set_info("Copied preview content to clipboard");
        } else if let Some(ref p) = prev.saved_path {
            self.set_info(format!("Clipboard unavailable; read saved file at {p}"));
        } else {
            self.set_info("Clipboard copy unavailable in this environment");
        }
    }

    pub fn issue_git_override(&mut self) {
        let res = issue_override_token(&self.workspace_root, 120);
        self.run_action(res, "Failed unlocking Git safety", |tok| {
            format!(
                "Git safety unlocked for 2m — run: export ANVIL_GIT_OVERRIDE_TOKEN={}",
                tok.token
            )
        });
    }

    pub fn submit_new_task_form(&mut self) {
        let ModalState::NewTask(form) = &self.modal else {
            return;
        };
        let title = form.title.trim().to_string();
        if title.is_empty() {
            self.set_error("Task title cannot be empty.");
            return;
        }
        let tier = match form.tier_idx {
            1 => Some(TaskTier::Quick),
            2 => Some(TaskTier::Standard),
            3 => Some(TaskTier::Arch),
            _ => None,
        };
        let mode = if form.mode_idx == 0 {
            Some(TaskMode::Implement)
        } else {
            Some(TaskMode::ReadOnly)
        };
        let owned_paths = split_csv_globs(&form.owned_paths);

        let res = IntentStore::open(&self.workspace_root).and_then(|s| {
            s.create_task(CreateTaskInput {
                id: None,
                title,
                description: String::new(),
                tier,
                mode,
                acceptance_criteria: Vec::new(),
                owned_paths,
            })
        });
        if res.is_ok() {
            self.modal = ModalState::None;
            self.selected_task = 0;
        }
        self.run_action(res, "Failed creating task", |created| {
            format!(
                "Created task `{}` ({}, {})",
                created.id,
                task_tier_label(created.tier),
                task_mode_label(created.mode)
            )
        });
    }

    /// Approves and closes the selected task if HEAD verification is clean and no findings remain open.
    pub fn approve_selected_task(&mut self) {
        let Some(task) = self.selected_task_ref().cloned() else {
            self.set_error("No task selected.");
            return;
        };
        if task.status == TaskStatus::Done {
            self.set_info(format!("Task `{}` is already approved.", task.id));
            return;
        }
        let res = task_close(
            &self.workspace_root,
            &task.id,
            "Approved via anvil ui",
            false,
        );
        self.run_action(res, &format!("Cannot approve `{}`", task.id), |updated| {
            format!("Approved and closed `{}`.", updated.id)
        });
    }

    pub fn open_request_changes_modal(&mut self) {
        let Some(task) = self.selected_task_ref() else {
            self.set_error("No task selected.");
            return;
        };
        self.modal = ModalState::RequestChanges {
            task_id: task.id.clone(),
            note: String::new(),
        };
    }

    pub fn submit_request_changes(&mut self) {
        let ModalState::RequestChanges { task_id, note } = &self.modal else {
            return;
        };
        let tid = task_id.clone();
        let text = note.trim().to_string();
        if text.is_empty() {
            self.set_error("Feedback note cannot be empty.");
            return;
        }
        let res = IntentStore::open(&self.workspace_root).and_then(|store| {
            let current = store.get_task(&tid)?;
            if current.status != TaskStatus::InProgress {
                store.update_task(UpdateTaskInput {
                    id: tid.clone(),
                    status: Some(TaskStatus::InProgress),
                    ..Default::default()
                })?;
            }
            store.handoff_task(&tid, &text, AttentionState::NeedsAgent, Some(text.clone()))
        });
        if self.run_action(res, "Failed requesting changes", |_| {
            format!("Sent change request on `{tid}` back to the AI.")
        }) {
            self.modal = ModalState::None;
        }
    }

    fn compute_needs_workspace_init(&self) -> bool {
        let has_policy = self.workspace_root.join("anvil.json").exists();
        let has_legacy = self.workspace_root.join("AGENTS.md").exists()
            && self.workspace_root.join(".agents/mcp_config.json").exists()
            && self.workspace_root.join(".agents/rules").is_dir();
        !has_policy && !has_legacy
    }

    pub fn init_workspace_in_tui(&mut self) {
        let exe = std::env::current_exe().ok();
        match init_workspace_with_options(
            &self.workspace_root,
            InitOptions {
                force: false,
                install_hooks: true,
                pre_push: false,
                scaffold_agents: false,
                anvil_bin: exe,
            },
        ) {
            Ok(report) => {
                let doc_ok = report.doctor.as_ref().is_some_and(|d| d.ok);
                let hooks_msg = if report.hooks_installed.is_empty() {
                    "no Git repo".to_string()
                } else {
                    format!("Git hooks active ({})", report.hooks_installed.join(", "))
                };
                if doc_ok {
                    self.set_info(format!(
                        "Repo set up ({} files added, {}; health checks passed).",
                        report.created.len(),
                        hooks_msg
                    ));
                } else {
                    self.set_error(format!(
                        "Repo set up ({} files added, {}; setup issues found — check Tab 5).",
                        report.created.len(),
                        hooks_msg
                    ));
                }
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Repo setup failed: {e}")),
        }
    }

    pub fn set_info(&mut self, msg: impl Into<String>) {
        self.banner_message = msg.into();
        self.banner_is_error = false;
    }

    pub fn set_error(&mut self, msg: impl Into<String>) {
        self.banner_message = msg.into();
        self.banner_is_error = true;
    }
}

fn step_index(idx: &mut usize, len: usize, delta: isize) -> bool {
    let next = idx.saturating_add_signed(delta);
    if delta < 0 && *idx > 0 || delta > 0 && next < len {
        *idx = next;
        true
    } else {
        false
    }
}

pub(crate) fn scroll_by(scroll: &mut u16, delta: isize) {
    if delta >= 0 {
        *scroll = scroll.saturating_add(delta as u16);
    } else {
        *scroll = scroll.saturating_sub(delta.unsigned_abs() as u16);
    }
}

fn split_csv_globs(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn try_copy_to_clipboard(text: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        if let Ok(mut child) = Command::new("pbcopy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            return child.wait().is_ok_and(|s| s.success());
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = text;
    false
}

pub(crate) fn plural<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

pub(crate) fn task_status_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Open => "open",
        TaskStatus::InProgress => "in progress",
        TaskStatus::InReview => "in review",
        TaskStatus::Done => "approved",
        TaskStatus::Blocked => "blocked",
        TaskStatus::Cancelled => "cancelled",
    }
}

pub(crate) fn task_tier_label(tier: TaskTier) -> &'static str {
    match tier {
        TaskTier::Quick => "Quick",
        TaskTier::Standard => "Standard",
        TaskTier::Arch => "Architecture",
    }
}

pub(crate) fn task_mode_label(mode: TaskMode) -> &'static str {
    match mode {
        TaskMode::Implement => "AI can edit files",
        TaskMode::ReadOnly => "Read-only (no edits)",
    }
}

fn format_lease_violation(err: GitError) -> String {
    match err {
        GitError::PathLeaseViolation {
            path, owned_paths, ..
        } => {
            if owned_paths.is_empty() {
                format!("Edited `{path}`, which is outside allowed files.")
            } else {
                format!(
                    "Edited `{path}`, which is outside allowed files ({}).",
                    owned_paths.join(", ")
                )
            }
        }
        GitError::PolicyViolation { rule, path, detail } => {
            format!("Blocked by rule ({rule}) on `{path}`: {detail}")
        }
        other => other.to_string(),
    }
}
