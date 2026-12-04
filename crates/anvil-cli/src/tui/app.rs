use std::path::PathBuf;
use std::sync::mpsc;

use anvil_git::{
    GitStatusSnapshot, LineSnippet, OverrideToken, WorktreeLease, active_override_token,
    audit_snapshot_against_lease, git_status_snapshot, issue_override_token, read_lines_slice,
    resolve_task_root, worktree_close, worktree_list, worktree_open,
};
use anvil_intent::{
    AnvilStats, AttentionState, CreateTaskInput, Finding, FindingComment, FindingStatus,
    IntentEvent, IntentStore, LearningRule, ListTasksFilter, ReviewJob, Task, TaskMode, TaskStatus,
    TaskTier, UpdateTaskInput,
};
use anvil_review::{
    DoctorReport, InitOptions, PrBundle, apply_finding_patch, compact_findings, doctor_check,
    finding_comment, finding_resolve, init_workspace_with_options, pr_bundle,
    promote_wontfix_to_learning, task_close,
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
            Tab::Overview => "1 Overview",
            Tab::Worktrees => "2 Worktrees",
            Tab::Verify => "3 Verify",
            Tab::Findings => "4 Findings",
            Tab::DoctorPr => "5 Summary & PR",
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
            0 => "auto",
            1 => "quick",
            2 => "standard",
            _ => "arch",
        }
    }

    pub fn mode_label(&self) -> &'static str {
        if self.mode_idx == 0 {
            "implement"
        } else {
            "read_only"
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
    pub findings: Vec<Finding>,
    pub selected_finding: usize,
    pub findings_open_only: bool,
    pub findings_walkthrough_view: bool,
    pub selected_finding_comments: Vec<FindingComment>,
    pub selected_finding_snippet: Option<LineSnippet>,
    pub review_jobs: Vec<ReviewJob>,
    pub learnings: Vec<LearningRule>,

    pub repo_git: Option<GitStatusSnapshot>,
    pub active_override: Option<OverrideToken>,
    pub verify_report: Option<VerifyReport>,
    pub doctor_report: Option<DoctorReport>,
    pub pr_preview: Option<PrBundle>,
    pub stats: Option<AnvilStats>,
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
            findings: Vec::new(),
            selected_finding: 0,
            findings_open_only: false,
            findings_walkthrough_view: false,
            selected_finding_comments: Vec::new(),
            selected_finding_snippet: None,
            review_jobs: Vec::new(),
            learnings: Vec::new(),
            repo_git: None,
            active_override: None,
            verify_report: None,
            doctor_report: None,
            pr_preview: None,
            stats: None,
            recent_events: Vec::new(),
            detail_scroll: 0,
            banner_message: "Ready · 1-5 switch views · A approve · R request changes · ? help"
                .to_string(),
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
        self.findings
            .iter()
            .filter(|f| f.status == FindingStatus::Open)
            .count()
    }

    pub fn open_findings_for_task(&self, task_id: &str) -> usize {
        self.findings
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
        let store = IntentStore::open_readonly(&self.workspace_root)?;
        self.tasks = store.list_tasks(ListTasksFilter::default())?;
        if self.selected_task >= self.tasks.len() {
            self.selected_task = self.tasks.len().saturating_sub(1);
        }

        self.stats = store.stats().ok();
        let mut events = store.read_events().unwrap_or_default();
        if events.len() > 25 {
            events = events.split_off(events.len() - 25);
        }
        events.reverse();
        self.recent_events = events;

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
                .map(|e| e.to_string());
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

        self.findings = store
            .list_findings(None, self.findings_open_only)
            .unwrap_or_default();
        if self.selected_finding >= self.findings.len() {
            self.selected_finding = self.findings.len().saturating_sub(1);
        }
        self.review_jobs = store.list_review_jobs(None, None).unwrap_or_default();
        self.learnings = store.list_learnings(true).unwrap_or_default();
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
    }

    pub fn poll_background(&mut self) {
        self.tick_count = self.tick_count.wrapping_add(1);
        while let Ok(res) = self.verify_rx.try_recv() {
            self.verifying = false;
            match res {
                Ok(report) => {
                    if report.clean_stamp {
                        self.set_info(format!(
                            "Clean HEAD stamp emitted for {}",
                            report.head_sha.chars().take(7).collect::<String>()
                        ));
                    } else {
                        let reason = report
                            .blocker
                            .as_ref()
                            .map(|b| format!("{}: {}", b.condition, b.evidence))
                            .unwrap_or_else(|| "verification failed".to_string());
                        self.set_error(format!("Verify failed — {reason}"));
                    }
                    let _ = self.refresh();
                }
                Err(err) => {
                    self.set_error(format!("Verify error: {err}"));
                }
            }
        }
    }

    pub fn move_selection_down(&mut self) {
        match self.tab {
            Tab::Overview => {
                if !self.tasks.is_empty() && self.selected_task + 1 < self.tasks.len() {
                    self.selected_task += 1;
                    self.detail_scroll = 0;
                    self.refresh_selected_task_context();
                }
            }
            Tab::Worktrees => {
                if !self.worktrees.is_empty() && self.selected_worktree + 1 < self.worktrees.len() {
                    self.selected_worktree += 1;
                    self.detail_scroll = 0;
                }
            }
            Tab::Findings => {
                if !self.findings.is_empty() && self.selected_finding + 1 < self.findings.len() {
                    self.selected_finding += 1;
                    self.detail_scroll = 0;
                    if let Ok(store) = IntentStore::open_readonly(&self.workspace_root) {
                        self.refresh_selected_finding_context(&store);
                    }
                }
            }
            Tab::Verify | Tab::DoctorPr => {
                self.detail_scroll = self.detail_scroll.saturating_add(2);
            }
        }
    }

    pub fn move_selection_up(&mut self) {
        match self.tab {
            Tab::Overview => {
                if self.selected_task > 0 {
                    self.selected_task -= 1;
                    self.detail_scroll = 0;
                    self.refresh_selected_task_context();
                }
            }
            Tab::Worktrees => {
                if self.selected_worktree > 0 {
                    self.selected_worktree -= 1;
                    self.detail_scroll = 0;
                }
            }
            Tab::Findings => {
                if self.selected_finding > 0 {
                    self.selected_finding -= 1;
                    self.detail_scroll = 0;
                    if let Ok(store) = IntentStore::open_readonly(&self.workspace_root) {
                        self.refresh_selected_finding_context(&store);
                    }
                }
            }
            Tab::Verify | Tab::DoctorPr => {
                self.detail_scroll = self.detail_scroll.saturating_sub(2);
            }
        }
    }

    fn refresh_selected_task_context(&mut self) {
        let tid = self.selected_task_ref().map(|t| t.id.clone());
        self.verify_report = verify_status(&self.workspace_root, tid.as_deref()).ok();
        self.pr_preview = pr_bundle(&self.workspace_root, tid.as_deref(), None).ok();
    }

    pub fn trigger_verify_async(&mut self) {
        if self.verifying {
            self.set_info("Verification is already running...");
            return;
        }
        let ws = self.workspace_root.clone();
        let task_id = self.selected_task_ref().map(|t| t.id.clone());
        let tx = self.verify_tx.clone();
        self.verifying = true;
        self.set_info(match task_id.as_deref() {
            Some(id) => format!("Running HEAD-stamped verification for `{id}`..."),
            None => "Running workspace HEAD-stamped verification...".to_string(),
        });

        std::thread::spawn(move || {
            let res = verify_run(
                &ws,
                VerifyOptions {
                    task_id,
                    package: None,
                    lang: None,
                    base_ref: None,
                    scan_all_tests: false,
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
            TaskStatus::InReview => TaskStatus::Done,
            TaskStatus::Done => TaskStatus::Blocked,
            TaskStatus::Blocked => TaskStatus::Open,
            TaskStatus::Cancelled => TaskStatus::Open,
        };
        match IntentStore::open(&self.workspace_root).and_then(|s| {
            s.update_task(UpdateTaskInput {
                id: task.id.clone(),
                status: Some(next),
                ..Default::default()
            })
        }) {
            Ok(_) => {
                self.set_info(format!("Task `{}` status -> {next}", task.id));
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Failed updating task status: {e}")),
        }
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
        match IntentStore::open(&self.workspace_root).and_then(|s| {
            s.update_task(UpdateTaskInput {
                id: task.id.clone(),
                mode: Some(next),
                ..Default::default()
            })
        }) {
            Ok(_) => {
                self.set_info(format!("Task `{}` mode -> {next}", task.id));
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Failed toggling task mode: {e}")),
        }
    }

    pub fn open_worktree_for_selected_task(&mut self) {
        let Some(task) = self.selected_task_ref().cloned() else {
            self.set_error("Select a task in Overview first.");
            return;
        };
        match worktree_open(
            &self.workspace_root,
            &task.id,
            None,
            task.owned_paths.clone(),
            None,
        ) {
            Ok(lease) => {
                self.set_info(format!(
                    "Opened worktree `{}` on branch `{}`",
                    lease.worktree_path.display(),
                    lease.branch
                ));
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Cannot open worktree: {e}")),
        }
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
            self.set_error("No active worktree selected to close.");
        }
    }

    pub fn confirm_close_worktree(&mut self, task_id: &str) {
        match worktree_close(&self.workspace_root, task_id, false) {
            Ok(()) => {
                self.set_info(format!("Closed worktree for `{task_id}`"));
                self.modal = ModalState::None;
                let _ = self.refresh();
            }
            Err(e) => {
                self.modal = ModalState::None;
                self.set_error(format!("Failed closing worktree `{task_id}`: {e}"));
            }
        }
    }

    pub fn resolve_selected_finding(&mut self, status: FindingStatus) {
        let Some(finding) = self.selected_finding_ref().cloned() else {
            self.set_error("No finding selected.");
            return;
        };
        match finding_resolve(
            &self.workspace_root,
            &finding.id,
            status,
            None,
            Some("Resolved via anvil ui command center".to_string()),
        ) {
            Ok(updated) => {
                let sha = updated
                    .resolved_sha
                    .as_deref()
                    .map(|s| s.chars().take(7).collect::<String>())
                    .unwrap_or_else(|| "none".to_string());
                self.set_info(format!(
                    "Finding `{}` marked {} (sha: {sha})",
                    updated.id, updated.status
                ));
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Failed resolving finding: {e}")),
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
        let _ = self.refresh();
        self.set_info(if self.findings_open_only {
            "Findings filter: open only"
        } else {
            "Findings filter: all findings"
        });
    }

    pub fn toggle_findings_walkthrough_view(&mut self) {
        self.findings_walkthrough_view = !self.findings_walkthrough_view;
        self.set_info(if self.findings_walkthrough_view {
            "Showing latest Review Walkthrough & Mermaid diagram"
        } else {
            "Showing Findings list"
        });
    }

    pub fn apply_selected_finding_patch(&mut self) {
        let Some(finding) = self.selected_finding_ref().cloned() else {
            self.set_error("No finding selected.");
            return;
        };
        match apply_finding_patch(&self.workspace_root, &finding.id, true) {
            Ok(updated) => {
                self.set_info(format!(
                    "Applied suggested_patch & resolved `{}` at `{}`",
                    updated.id, updated.file
                ));
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Failed applying patch: {e}")),
        }
    }

    pub fn open_comment_modal(&mut self) {
        let Some(finding) = self.selected_finding_ref() else {
            self.set_error("No finding selected.");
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
        match finding_comment(&self.workspace_root, &fid, "operator", &text) {
            Ok(_) => {
                self.modal = ModalState::None;
                self.set_info(format!("Added comment to `{fid}`"));
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Failed adding comment: {e}")),
        }
    }

    pub fn promote_selected_finding_to_learning(&mut self) {
        let Some(finding) = self.selected_finding_ref().cloned() else {
            self.set_error("No finding selected.");
            return;
        };
        match promote_wontfix_to_learning(&self.workspace_root, &finding.id, None, None) {
            Ok(rule) => {
                self.set_info(format!(
                    "Marked `{}` wont_fix & saved learning `{}`",
                    finding.id, rule.id
                ));
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Failed promoting learning: {e}")),
        }
    }

    pub fn compact_open_findings(&mut self) {
        let tid = self.selected_task_ref().map(|t| t.id.clone());
        match compact_findings(&self.workspace_root, tid.as_deref(), false) {
            Ok(rep) => {
                self.set_info(format!(
                    "Compact: checked={}, resolved={}, reanchored={}, stale={}",
                    rep.checked, rep.resolved, rep.reanchored, rep.stale_flagged
                ));
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Compact failed: {e}")),
        }
    }

    pub fn issue_git_override(&mut self) {
        match issue_override_token(&self.workspace_root, 120) {
            Ok(tok) => {
                self.set_info(format!(
                    "120s override token issued: export ANVIL_GIT_OVERRIDE_TOKEN={}",
                    tok.token
                ));
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Failed issuing override token: {e}")),
        }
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

        match IntentStore::open(&self.workspace_root).and_then(|s| {
            s.create_task(CreateTaskInput {
                id: None,
                title,
                description: String::new(),
                tier,
                mode,
                acceptance_criteria: Vec::new(),
                owned_paths,
            })
        }) {
            Ok(created) => {
                self.modal = ModalState::None;
                self.selected_task = 0;
                self.set_info(format!(
                    "Created task `{}` ({}, {})",
                    created.id, created.tier, created.mode
                ));
                let _ = self.refresh();
            }
            Err(e) => {
                self.set_error(format!("Failed creating task: {e}"));
            }
        }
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
        match task_close(
            &self.workspace_root,
            &task.id,
            "Approved via anvil ui",
            false,
        ) {
            Ok(updated) => {
                self.set_info(format!("Approved and closed `{}`.", updated.id));
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Cannot approve `{}`: {e}", task.id)),
        }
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
        match res {
            Ok(_) => {
                self.modal = ModalState::None;
                self.set_info(format!(
                    "Requested changes on `{tid}` (handed back to agent)."
                ));
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Failed requesting changes: {e}")),
        }
    }

    /// Returns true when the workspace is missing Anvil onboarding files.
    pub fn needs_workspace_init(&self) -> bool {
        !self.workspace_root.join("AGENTS.md").exists()
            || !self.workspace_root.join(".agents/mcp_config.json").exists()
            || !self.workspace_root.join(".agents/rules").is_dir()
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
                    format!("hooks: {}", report.hooks_installed.join(", "))
                };
                if doc_ok {
                    self.set_info(format!(
                        "Initialized repo ({} created, {}; doctor ok).",
                        report.created.len(),
                        hooks_msg
                    ));
                } else {
                    self.set_error(format!(
                        "Initialized repo ({} created, {}; doctor found issues — check Tab 5).",
                        report.created.len(),
                        hooks_msg
                    ));
                }
                let _ = self.refresh();
            }
            Err(e) => self.set_error(format!("Initialize repo failed: {e}")),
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
