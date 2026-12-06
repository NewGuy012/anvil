use std::path::PathBuf;
use std::sync::mpsc;

use anvil_git::{
    GitError, GitHealthMetrics, GitStatusSnapshot, LineSnippet, OverrideToken, WorktreeLease,
    active_override_token, audit_snapshot_against_lease, git_health_metrics, git_status_snapshot,
    issue_override_token, read_lines_slice, resolve_task_root, worktree_close, worktree_list,
    worktree_open,
};
use anvil_intent::{
    AnvilStats, AttentionState, CreateTaskInput, Finding, FindingComment, FindingStatus,
    IntentEvent, IntentStore, ListTasksFilter, ReviewJob, Task, TaskMode, TaskStatus, TaskTier,
    UpdateTaskInput,
};
use anvil_review::{
    DoctorReport, InitOptions, PrBundle, apply_finding_patch, compact_findings, doctor_check,
    finding_comment, finding_resolve, init_workspace_with_options, pr_bundle,
    promote_wontfix_to_learning, sort_findings_actionable, task_close,
};
use anvil_verify::{VerifyOptions, VerifyReport, verify_run, verify_status};
use anyhow::Result;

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

/// Active modal dialog overlay, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalState {
    None,
    Help,
    ConfirmCloseWorktree { task_id: String },
    NewTask(NewTaskForm),
    FindingComment { finding_id: String, body: String },
    RequestChanges { task_id: String, note: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormField {
    Title,
    Tier,
    Mode,
    OwnedPaths,
}

/// Interactive form state for creating a new task inside the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTaskForm {
    pub field: FormField,
    pub title: String,
    pub tier_idx: usize,
    pub mode_idx: usize,
    pub owned_paths: String,
}

impl Default for NewTaskForm {
    fn default() -> Self {
        Self {
            field: FormField::Title,
            title: String::new(),
            tier_idx: 0, // auto, quick, standard, arch
            mode_idx: 0, // implement, read_only
            owned_paths: String::new(),
        }
    }
}

impl NewTaskForm {
    pub fn tier_label(&self) -> &'static str {
        match self.tier_idx {
            0 => "Auto (recommended)",
            1 => "Quick (small edit)",
            2 => "Standard (normal feature)",
            _ => "Architecture (high risk)",
        }
    }

    pub fn mode_label(&self) -> &'static str {
        if self.mode_idx == 0 {
            "AI can edit files"
        } else {
            "Read-only (no edits)"
        }
    }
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
    pub tab: Tab,
    pub modal: ModalState,
    pub should_quit: bool,

    // Snapshot state
    pub tasks: Vec<Task>,
    pub selected_task: usize,
    pub worktrees: Vec<WorktreeRow>,
    pub selected_worktree: usize,
    pub all_findings: Vec<Finding>,
    pub findings: Vec<Finding>,
    pub selected_finding: usize,
    pub findings_open_only: bool,
    pub findings_task_only: bool,
    pub findings_walkthrough_view: bool,
    pub selected_finding_comments: Vec<FindingComment>,
    pub selected_finding_snippet: Option<LineSnippet>,
    pub review_jobs: Vec<ReviewJob>,

    pub needs_init: bool,
    pub repo_git: Option<GitStatusSnapshot>,
    pub active_override: Option<OverrideToken>,
    pub verify_report: Option<VerifyReport>,
    pub doctor_report: Option<DoctorReport>,
    pub pr_preview: Option<PrBundle>,
    pub git_health: Option<GitHealthMetrics>,
    pub anvil_stats: Option<AnvilStats>,
    pub recent_events: Vec<IntentEvent>,

    // Scrolling & UI feedback
    pub detail_scroll: u16,
    pub banner_message: String,
    pub banner_is_error: bool,
    pub tick_count: u64,

    // Async verify runner
    pub verifying: bool,
    verify_tx: mpsc::Sender<std::result::Result<VerifyReport, String>>,
    verify_rx: mpsc::Receiver<std::result::Result<VerifyReport, String>>,
}

impl App {
    pub fn new(workspace_root: PathBuf) -> Result<Self> {
        let (verify_tx, verify_rx) = mpsc::channel();
        let mut app = Self {
            workspace_root,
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
            findings_walkthrough_view: false,
            selected_finding_comments: Vec::new(),
            selected_finding_snippet: None,
            review_jobs: Vec::new(),
            needs_init: false,
            repo_git: None,
            active_override: None,
            verify_report: None,
            doctor_report: None,
            pr_preview: None,
            git_health: None,
            anvil_stats: None,
            recent_events: Vec::new(),
            detail_scroll: 0,
            banner_message: "Tip: 1-5 switch tabs · j/k move · A approve · ? shortcuts".to_string(),
            banner_is_error: false,
            tick_count: 0,
            verifying: false,
            verify_tx,
            verify_rx,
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

    pub fn selected_finding_review_job(&self) -> Option<&ReviewJob> {
        let jid = self.selected_finding_ref()?.review_job_id.as_deref()?;
        self.review_jobs.iter().find(|j| j.id == jid)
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
        self.doctor_report = doctor_check(&self.workspace_root).ok();
        self.pr_preview = pr_bundle(&self.workspace_root, task_id, None).ok();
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
                Err(err) => {
                    self.set_error(format!("Check error: {err}"));
                }
            }
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        let step_index = |idx: &mut usize, len: usize| -> bool {
            let next = idx.saturating_add_signed(delta);
            if delta < 0 && *idx > 0 || delta > 0 && next < len {
                *idx = next;
                true
            } else {
                false
            }
        };
        match self.tab {
            Tab::Overview => {
                if step_index(&mut self.selected_task, self.tasks.len()) {
                    self.detail_scroll = 0;
                    self.refresh_selected_task_context();
                }
            }
            Tab::Worktrees => {
                if step_index(&mut self.selected_worktree, self.worktrees.len()) {
                    self.detail_scroll = 0;
                }
            }
            Tab::Findings if !self.findings_walkthrough_view => {
                if step_index(&mut self.selected_finding, self.findings.len()) {
                    self.detail_scroll = 0;
                    if let Ok(store) = IntentStore::open_readonly(&self.workspace_root) {
                        self.refresh_selected_finding_context(&store);
                    }
                }
            }
            Tab::Findings | Tab::Verify | Tab::DoctorPr => {
                if delta >= 0 {
                    self.detail_scroll = self.detail_scroll.saturating_add(2);
                } else {
                    self.detail_scroll = self.detail_scroll.saturating_sub(2);
                }
            }
        }
    }

    fn refresh_selected_task_context(&mut self) {
        let tid = self.selected_task_ref().map(|t| t.id.clone());
        self.verify_report = verify_status(&self.workspace_root, tid.as_deref()).ok();
        if self.findings_task_only {
            self.apply_findings_filters();
            if let Ok(store) = IntentStore::open_readonly(&self.workspace_root) {
                self.refresh_selected_finding_context(&store);
            }
        }
        if self.tab == Tab::DoctorPr {
            self.pr_preview = pr_bundle(&self.workspace_root, tid.as_deref(), None).ok();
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
        let tx = self.verify_tx.clone();
        self.verifying = true;
        self.set_info(match task_id.as_deref() {
            Some(id) => format!("Running checks for `{id}`..."),
            None => "Running checks on workspace...".to_string(),
        });

        std::thread::spawn(move || {
            let res = verify_run(
                &ws,
                VerifyOptions {
                    task_id,
                    ..Default::default()
                },
            )
            .map_err(|e| e.to_string());
            let _ = tx.send(res);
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
            let label = match next {
                TaskStatus::Open => "open",
                TaskStatus::InProgress => "in progress",
                TaskStatus::InReview => "in review",
                TaskStatus::Done => "approved",
                TaskStatus::Blocked => "blocked",
                TaskStatus::Cancelled => "cancelled",
            };
            format!("Task `{}` marked {label}", task.id)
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
            let label = match next {
                TaskMode::Implement => "AI can edit files",
                TaskMode::ReadOnly => "Read-only (no edits)",
            };
            format!("Task `{}` edit access -> {label}", task.id)
        });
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
        if let Ok(store) = IntentStore::open_readonly(&self.workspace_root) {
            self.refresh_selected_finding_context(&store);
        }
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
        if let Ok(store) = IntentStore::open_readonly(&self.workspace_root) {
            self.refresh_selected_finding_context(&store);
        }
        self.set_info(match (self.findings_task_only, self.selected_task_ref()) {
            (true, Some(t)) => format!("Showing issues for `{}` only", t.id),
            (true, None) => "Showing issues for active task (none selected)".to_string(),
            (false, _) => "Showing issues across all tasks".to_string(),
        });
    }

    pub fn toggle_findings_walkthrough_view(&mut self) {
        self.findings_walkthrough_view = !self.findings_walkthrough_view;
        self.detail_scroll = 0;
        self.set_info(if self.findings_walkthrough_view {
            "Showing Review Summary & Flow Diagram"
        } else {
            "Showing Review Issues"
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
        let owned_paths: Vec<String> = form
            .owned_paths
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();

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
            let tier_txt = match created.tier {
                TaskTier::Quick => "Quick",
                TaskTier::Standard => "Standard",
                TaskTier::Arch => "Architecture",
            };
            let mode_txt = match created.mode {
                TaskMode::Implement => "AI can edit",
                TaskMode::ReadOnly => "Read-only",
            };
            format!("Created task `{}` ({tier_txt}, {mode_txt})", created.id)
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

    /// Opens the request-changes modal for the selected task.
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

    /// Submits human feedback and hands the task back to the agent (`NeedsAgent`).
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
        !self.workspace_root.join("AGENTS.md").exists()
            || !self.workspace_root.join(".agents/mcp_config.json").exists()
            || !self.workspace_root.join(".agents/rules").is_dir()
    }

    /// Returns cached status of whether the workspace is missing Anvil onboarding files.
    pub fn needs_workspace_init(&self) -> bool {
        self.needs_init
    }

    /// Scaffolds `.agents/`, `AGENTS.md`, `CLAUDE.md`, `.gitignore`, installs Git hooks, and refreshes.
    pub fn init_workspace_in_tui(&mut self) {
        let exe = std::env::current_exe().ok();
        match init_workspace_with_options(
            &self.workspace_root,
            InitOptions {
                force: false,
                install_hooks: true,
                pre_push: false,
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

/// Converts low-level `GitError` scope/policy failures into plain-English UI alerts.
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
