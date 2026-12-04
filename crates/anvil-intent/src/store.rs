use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

use crate::error::{IntentError, Result};
use crate::model::{
    AnvilStats, AttentionState, CreateTaskInput, Finding, FindingCategory, FindingConfidence,
    FindingStatus, IntentEvent, ListTasksFilter, OpenFindingInput, RecordVerifyRunInput, Task,
    TaskCard, TaskMode, TaskStats, TaskStatus, UpdateTaskInput, VerifyRunRecord,
};
use crate::router::{route_task, suggest_tier};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS counters (
    name TEXT PRIMARY KEY,
    value INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    tier TEXT NOT NULL,
    mode TEXT NOT NULL,
    status TEXT NOT NULL,
    acceptance_criteria_json TEXT NOT NULL,
    worktree_path TEXT,
    branch TEXT,
    owned_paths_json TEXT NOT NULL,
    last_verified_sha TEXT,
    last_verify_passed INTEGER,
    verify_runs INTEGER NOT NULL DEFAULT 0,
    findings_opened INTEGER NOT NULL DEFAULT 0,
    findings_resolved INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 1,
    claimed_by TEXT,
    claim_expires_at TEXT,
    attention TEXT NOT NULL DEFAULT 'none',
    attention_msg TEXT,
    handoff_note TEXT,
    closed_sha TEXT,
    close_evidence TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS verify_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT,
    head_sha TEXT NOT NULL,
    tree_blake3 TEXT NOT NULL,
    clean_stamp INTEGER NOT NULL,
    check_ok INTEGER NOT NULL,
    clippy_ok INTEGER NOT NULL,
    test_ok INTEGER NOT NULL,
    anti_tautology_ok INTEGER NOT NULL,
    tests_passed INTEGER NOT NULL,
    tests_failed INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY(task_id) REFERENCES tasks(id) ON DELETE SET NULL
);

CREATE TABLE IF NOT EXISTS findings (
    id TEXT PRIMARY KEY,
    task_id TEXT,
    severity TEXT NOT NULL,
    category TEXT NOT NULL DEFAULT 'bug',
    confidence TEXT NOT NULL DEFAULT 'high',
    file TEXT NOT NULL,
    line INTEGER,
    line_end INTEGER,
    mechanism TEXT NOT NULL,
    repro_cmd TEXT,
    reviewer_model TEXT,
    hunk_hash TEXT,
    suggested_patch TEXT,
    commit_sha TEXT,
    review_job_id TEXT,
    status TEXT NOT NULL,
    resolved_sha TEXT,
    resolution_note TEXT,
    created_at TEXT NOT NULL,
    resolved_at TEXT,
    FOREIGN KEY(task_id) REFERENCES tasks(id) ON DELETE SET NULL
);

CREATE TABLE IF NOT EXISTS finding_comments (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    finding_id TEXT NOT NULL,
    author TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY(finding_id) REFERENCES findings(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS review_jobs (
    id TEXT PRIMARY KEY,
    task_id TEXT,
    commit_sha TEXT,
    base_ref TEXT,
    review_type TEXT NOT NULL,
    panel_models_json TEXT NOT NULL DEFAULT '[]',
    agent_backend TEXT,
    status TEXT NOT NULL,
    verdict TEXT,
    effort_score INTEGER,
    risk_level TEXT,
    summary_md TEXT,
    walkthrough_layers_json TEXT NOT NULL DEFAULT '[]',
    mermaid_diagram TEXT,
    nitpicks_json TEXT NOT NULL DEFAULT '[]',
    prompt_hash TEXT,
    error_msg TEXT,
    duration_ms INTEGER,
    created_at TEXT NOT NULL,
    finished_at TEXT,
    FOREIGN KEY(task_id) REFERENCES tasks(id) ON DELETE SET NULL
);

CREATE TABLE IF NOT EXISTS learnings (
    id TEXT PRIMARY KEY,
    path_glob TEXT NOT NULL,
    pattern TEXT NOT NULL,
    rationale TEXT NOT NULL,
    source_finding_id TEXT,
    hit_count INTEGER NOT NULL DEFAULT 0,
    active INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    FOREIGN KEY(source_finding_id) REFERENCES findings(id) ON DELETE SET NULL
);

CREATE INDEX IF NOT EXISTS idx_findings_task_status ON findings(task_id, status);
CREATE INDEX IF NOT EXISTS idx_verify_runs_task ON verify_runs(task_id);
CREATE INDEX IF NOT EXISTS idx_review_jobs_task_status ON review_jobs(task_id, status);
CREATE INDEX IF NOT EXISTS idx_finding_comments_finding ON finding_comments(finding_id);
"#;

const TASK_COLS: &str = "id, title, description, tier, mode, status, \
    acceptance_criteria_json, worktree_path, branch, owned_paths_json, \
    last_verified_sha, last_verify_passed, verify_runs, \
    findings_opened, findings_resolved, \
    revision, claimed_by, claim_expires_at, attention, attention_msg, handoff_note, closed_sha, close_evidence, \
    created_at, updated_at";

const LEGACY_TASK_COLS: &str = "id, title, description, tier, mode, status, \
    acceptance_criteria_json, worktree_path, branch, owned_paths_json, \
    last_verified_sha, last_verify_passed, verify_runs, \
    findings_opened, findings_resolved, \
    1, NULL, NULL, 'none', NULL, NULL, NULL, NULL, \
    created_at, updated_at";

const FINDING_COLS: &str = "id, task_id, severity, file, line, mechanism, repro_cmd, \
    reviewer_model, status, resolved_sha, resolution_note, created_at, resolved_at, \
    line_end, category, confidence, hunk_hash, suggested_patch, commit_sha, review_job_id";

const LEGACY_FINDING_COLS: &str = "id, task_id, severity, file, line, mechanism, repro_cmd, \
    reviewer_model, status, resolved_sha, resolution_note, created_at, resolved_at, \
    NULL, 'bug', 'high', NULL, NULL, NULL, NULL";

/// Local-first system of record backed by `.anvil/state.db` and `.anvil/events.jsonl`.
#[derive(Debug, Clone)]
pub struct IntentStore {
    db_path: PathBuf,
    events_path: PathBuf,
    read_only: bool,
}

impl IntentStore {
    /// Opens or initializes `.anvil/state.db` and `.anvil/events.jsonl` under `workspace_root`.
    pub fn open(workspace_root: impl AsRef<Path>) -> Result<Self> {
        let anvil_dir = workspace_root.as_ref().join(".anvil");
        fs::create_dir_all(&anvil_dir)?;
        let store = Self {
            db_path: anvil_dir.join("state.db"),
            events_path: anvil_dir.join("events.jsonl"),
            read_only: false,
        };
        let conn = store.connect()?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(SCHEMA_SQL)?;
        migrate_schema(&conn)?;
        if !store.events_path.exists() {
            File::create(&store.events_path)?;
        }
        Ok(store)
    }

    /// Opens `.anvil/state.db` in read-only mode without creating files or directories.
    pub fn open_readonly(workspace_root: impl AsRef<Path>) -> Result<Self> {
        let anvil_dir = workspace_root.as_ref().join(".anvil");
        Ok(Self {
            db_path: anvil_dir.join("state.db"),
            events_path: anvil_dir.join("events.jsonl"),
            read_only: true,
        })
    }

    /// Runs `PRAGMA quick_check` on `.anvil/state.db` to detect corruption or unreadable databases.
    pub fn quick_check(&self) -> Result<()> {
        if !self.db_path.exists() {
            return Err(IntentError::InvalidInput(format!(
                "missing SQLite database at {}",
                self.db_path.display()
            )));
        }
        let conn = self.connect()?;
        let status: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        if status.eq_ignore_ascii_case("ok") {
            Ok(())
        } else {
            Err(IntentError::InvalidInput(format!(
                "SQLite quick_check failed: {status}"
            )))
        }
    }

    pub(crate) fn has_readable_db(&self) -> bool {
        !(self.read_only && !self.db_path.exists())
    }

    pub(crate) fn connect(&self) -> Result<Connection> {
        if self.read_only {
            let conn = Connection::open_with_flags(
                &self.db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.pragma_update(None, "busy_timeout", 5000)?;
            return Ok(conn);
        }
        let conn = Connection::open(&self.db_path)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        Ok(conn)
    }

    pub(crate) fn begin_immediate(conn: &mut Connection) -> Result<rusqlite::Transaction<'_>> {
        Ok(conn.transaction_with_behavior(TransactionBehavior::Immediate)?)
    }

    pub(crate) fn ensure_writable(&self) -> Result<()> {
        if self.read_only {
            return Err(IntentError::InvalidInput(
                "cannot mutate read-only IntentStore".to_string(),
            ));
        }
        Ok(())
    }

    pub(crate) fn next_counter(tx: &rusqlite::Transaction<'_>, name: &str) -> Result<u64> {
        tx.execute(
            "INSERT INTO counters (name, value) VALUES (?1, 1)
             ON CONFLICT(name) DO UPDATE SET value = value + 1",
            params![name],
        )?;
        let val: i64 = tx.query_row(
            "SELECT value FROM counters WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )?;
        Ok(val as u64)
    }

    pub(crate) fn ensure_task_exists(tx: &rusqlite::Transaction<'_>, tid: &str) -> Result<()> {
        let exists: Option<String> = tx
            .query_row("SELECT id FROM tasks WHERE id = ?1", params![tid], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_none() {
            return Err(IntentError::TaskNotFound(tid.to_string()));
        }
        Ok(())
    }

    pub(crate) fn prepare_event(
        tx: &rusqlite::Transaction<'_>,
        kind: &str,
        task_id: Option<&str>,
        payload: serde_json::Value,
    ) -> Result<IntentEvent> {
        Ok(IntentEvent {
            seq: Self::next_counter(tx, "event_seq")?,
            ts: Utc::now(),
            kind: kind.to_string(),
            task_id: task_id.map(str::to_string),
            payload,
        })
    }

    pub(crate) fn write_event(&self, event: &IntentEvent) -> Result<()> {
        let mut line = serde_json::to_string(event)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.events_path)?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        Ok(())
    }

    /// Appends a commit record event from Git post-commit hooks into `.anvil/events.jsonl`.
    pub fn record_commit_event(
        &self,
        sha: &str,
        branch: Option<&str>,
        subject: &str,
    ) -> Result<()> {
        self.ensure_writable()?;
        let mut conn = self.connect()?;
        let tx = Self::begin_immediate(&mut conn)?;
        let active_id = list_tasks_with_conn(&tx, &ListTasksFilter::default())?
            .into_iter()
            .find(|t| t.status == TaskStatus::InProgress || t.branch.as_deref() == branch)
            .map(|t| t.id);
        let event = Self::prepare_event(
            &tx,
            "commit_recorded",
            active_id.as_deref(),
            serde_json::json!({ "sha": sha, "branch": branch, "subject": subject }),
        )?;
        tx.commit()?;
        self.write_event(&event)
    }

    /// Creates a task, writes it to SQLite, and appends an event to `.anvil/events.jsonl`.
    pub fn create_task(&self, input: CreateTaskInput) -> Result<Task> {
        self.ensure_writable()?;
        if input.title.trim().is_empty() {
            return Err(IntentError::InvalidInput(
                "task title cannot be empty".to_string(),
            ));
        }

        let mut conn = self.connect()?;
        let tx = Self::begin_immediate(&mut conn)?;

        let id = match input.id {
            Some(custom) => {
                validate_task_id(&custom)?;
                custom
            }
            None => format!("ANV-{}", Self::next_counter(&tx, "task_seq")?),
        };

        let exists: Option<String> = tx
            .query_row("SELECT id FROM tasks WHERE id = ?1", params![&id], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_some() {
            return Err(IntentError::InvalidInput(format!(
                "task already exists with id '{id}'"
            )));
        }

        let tier = input.tier.unwrap_or_else(|| {
            suggest_tier(&input.title, &input.description, input.owned_paths.len())
        });
        let mode = input.mode.unwrap_or(TaskMode::Implement);
        let status = TaskStatus::Open;
        let now = Utc::now();

        tx.execute(
            "INSERT INTO tasks (
                id, title, description, tier, mode, status,
                acceptance_criteria_json, worktree_path, branch, owned_paths_json,
                last_verified_sha, last_verify_passed, verify_runs,
                findings_opened, findings_resolved, revision, attention,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, NULL, NULL, 0, 0, 0, 1, 'none', ?9, ?10)",
            params![
                &id,
                &input.title,
                &input.description,
                tier.as_str(),
                mode.as_str(),
                status.as_str(),
                serde_json::to_string(&input.acceptance_criteria)?,
                serde_json::to_string(&input.owned_paths)?,
                now.to_rfc3339(),
                now.to_rfc3339(),
            ],
        )?;

        let task = Task {
            id: id.clone(),
            title: input.title,
            description: input.description,
            tier,
            mode,
            status,
            acceptance_criteria: input.acceptance_criteria,
            worktree_path: None,
            branch: None,
            owned_paths: input.owned_paths,
            last_verified_sha: None,
            last_verify_passed: None,
            verify_runs: 0,
            findings_opened: 0,
            findings_resolved: 0,
            revision: 1,
            claimed_by: None,
            claim_expires_at: None,
            attention: AttentionState::None,
            attention_msg: None,
            handoff_note: None,
            closed_sha: None,
            close_evidence: None,
            created_at: now,
            updated_at: now,
        };

        let event =
            Self::prepare_event(&tx, "task_created", Some(&id), serde_json::to_value(&task)?)?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(task)
    }

    /// Retrieves a single task by ID.
    pub fn get_task(&self, id: &str) -> Result<Task> {
        if !self.has_readable_db() {
            return Err(IntentError::TaskNotFound(id.to_string()));
        }
        let conn = self.connect()?;
        get_task_with_conn(&conn, id)
    }

    /// Lists tasks filtered optionally by status, tier, and mode.
    pub fn list_tasks(&self, filter: ListTasksFilter) -> Result<Vec<Task>> {
        if !self.has_readable_db() {
            return Ok(Vec::new());
        }
        let conn = self.connect()?;
        list_tasks_with_conn(&conn, &filter)
    }

    /// Resolves `task_id` explicitly, or picks the active in-review/in-progress/latest task.
    pub fn resolve_active_task(&self, task_id: Option<&str>) -> Result<Option<Task>> {
        if let Some(id) = task_id {
            return Ok(Some(self.get_task(id)?));
        }
        let tasks = self.list_tasks(ListTasksFilter::default())?;
        Ok(tasks
            .iter()
            .find(|t| matches!(t.status, TaskStatus::InReview | TaskStatus::InProgress))
            .cloned()
            .or_else(|| tasks.into_iter().next()))
    }

    fn with_task_tx(
        &self,
        id: &str,
        event_kind: &str,
        mutate: impl FnOnce(&rusqlite::Transaction<'_>, &mut Task) -> Result<()>,
    ) -> Result<Task> {
        self.ensure_writable()?;
        let mut conn = self.connect()?;
        let tx = Self::begin_immediate(&mut conn)?;
        let mut task = get_task_with_conn(&tx, id)?;
        mutate(&tx, &mut task)?;
        task.revision += 1;
        task.updated_at = Utc::now();

        tx.execute(
            "UPDATE tasks SET
                title = ?2, description = ?3, tier = ?4, mode = ?5, status = ?6,
                acceptance_criteria_json = ?7, worktree_path = ?8, branch = ?9,
                owned_paths_json = ?10, revision = ?11, claimed_by = ?12,
                claim_expires_at = ?13, attention = ?14, attention_msg = ?15,
                handoff_note = ?16, closed_sha = ?17, close_evidence = ?18, updated_at = ?19
             WHERE id = ?1",
            params![
                &task.id,
                &task.title,
                &task.description,
                task.tier.as_str(),
                task.mode.as_str(),
                task.status.as_str(),
                serde_json::to_string(&task.acceptance_criteria)?,
                &task.worktree_path,
                &task.branch,
                serde_json::to_string(&task.owned_paths)?,
                task.revision,
                &task.claimed_by,
                task.claim_expires_at.map(|t| t.to_rfc3339()),
                task.attention.as_str(),
                &task.attention_msg,
                &task.handoff_note,
                &task.closed_sha,
                &task.close_evidence,
                task.updated_at.to_rfc3339(),
            ],
        )?;

        let event = Self::prepare_event(
            &tx,
            event_kind,
            Some(&task.id),
            serde_json::to_value(&task)?,
        )?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(task)
    }

    /// Updates mutable task attributes (enforcing optional `expected_revision`).
    pub fn update_task(&self, input: UpdateTaskInput) -> Result<Task> {
        self.with_task_tx(&input.id, "task_updated", |_, task| {
            if let Some(exp) = input.expected_revision
                && task.revision != exp
            {
                return Err(IntentError::InvalidInput(format!(
                    "revision mismatch for '{}': expected {}, found {}",
                    task.id, exp, task.revision
                )));
            }
            if let Some(title) = input.title {
                if title.trim().is_empty() {
                    return Err(IntentError::InvalidInput(
                        "task title cannot be empty".into(),
                    ));
                }
                task.title = title;
            }
            if let Some(desc) = input.description {
                task.description = desc;
            }
            if let Some(tier) = input.tier {
                task.tier = tier;
            }
            if let Some(mode) = input.mode {
                task.mode = mode;
            }
            if let Some(status) = input.status {
                task.status = status;
            }
            if let Some(criteria) = input.acceptance_criteria {
                task.acceptance_criteria = criteria;
            }
            if let Some(worktree) = input.worktree_path {
                task.worktree_path = worktree;
            }
            if let Some(branch) = input.branch {
                task.branch = branch;
            }
            if let Some(owned) = input.owned_paths {
                task.owned_paths = owned;
            }
            Ok(())
        })
    }

    /// Acquires or renews a timed claim lease on a task.
    pub fn claim_task(
        &self,
        id: &str,
        actor: &str,
        ttl_secs: u64,
        if_unowned: bool,
        force: bool,
    ) -> Result<Task> {
        let actor = actor.trim();
        if actor.is_empty() {
            return Err(IntentError::InvalidInput(
                "claim actor cannot be empty".into(),
            ));
        }
        self.with_task_tx(id, "task_claimed", |_, task| {
            let now = Utc::now();
            let active_holder = task
                .claimed_by
                .as_deref()
                .filter(|_| task.claim_expires_at.is_none_or(|exp| exp > now));
            if let Some(holder) = active_holder
                && holder != actor
                && (if_unowned || !force)
            {
                return Err(IntentError::InvalidInput(format!(
                    "task '{}' is currently claimed by '{holder}'",
                    task.id
                )));
            }
            task.claimed_by = Some(actor.to_string());
            task.claim_expires_at =
                Some(now + Duration::seconds(ttl_secs.clamp(30, 86_400) as i64));
            if task.status == TaskStatus::Open {
                task.status = TaskStatus::InProgress;
            }
            task.attention = AttentionState::None;
            task.attention_msg = None;
            Ok(())
        })
    }

    /// Expires stale claims across all tasks and flags `attention = needs_human`.
    pub fn sweep_expired_claims(&self) -> Result<Vec<Task>> {
        self.ensure_writable()?;
        let mut conn = self.connect()?;
        let tx = Self::begin_immediate(&mut conn)?;
        let now = Utc::now();
        let mut swept = Vec::new();
        let mut events = Vec::new();

        for mut task in list_tasks_with_conn(&tx, &ListTasksFilter::default())? {
            if task.claimed_by.is_some() && task.claim_expires_at.is_some_and(|exp| exp <= now) {
                let prev = task.claimed_by.take().unwrap_or_default();
                task.claim_expires_at = None;
                task.attention = AttentionState::NeedsHuman;
                task.attention_msg = Some(format!("claim by '{prev}' expired without handoff"));
                task.revision += 1;
                task.updated_at = now;
                tx.execute(
                    "UPDATE tasks SET claimed_by = NULL, claim_expires_at = NULL,
                        attention = ?2, attention_msg = ?3, revision = ?4, updated_at = ?5
                     WHERE id = ?1",
                    params![
                        &task.id,
                        task.attention.as_str(),
                        &task.attention_msg,
                        task.revision,
                        now.to_rfc3339(),
                    ],
                )?;
                events.push(Self::prepare_event(
                    &tx,
                    "claim_expired",
                    Some(&task.id),
                    serde_json::to_value(&task)?,
                )?);
                swept.push(task);
            }
        }
        tx.commit()?;
        for ev in &events {
            self.write_event(ev)?;
        }
        Ok(swept)
    }

    /// Releases any active claim, records handoff context, and sets attention state.
    pub fn handoff_task(
        &self,
        id: &str,
        note: &str,
        attention: AttentionState,
        attention_msg: Option<String>,
    ) -> Result<Task> {
        let note = note.trim();
        if note.is_empty() {
            return Err(IntentError::InvalidInput(
                "handoff note cannot be empty".into(),
            ));
        }
        self.with_task_tx(id, "task_handoff", |_, task| {
            task.claimed_by = None;
            task.claim_expires_at = None;
            task.handoff_note = Some(note.to_string());
            task.attention = attention;
            task.attention_msg = attention_msg;
            Ok(())
        })
    }

    /// Closes a task with explicit verification proof (`closed_sha` + `evidence`).
    pub fn close_task(
        &self,
        id: &str,
        closed_sha: Option<String>,
        evidence: &str,
        force: bool,
    ) -> Result<Task> {
        let evidence = evidence.trim();
        if evidence.is_empty() {
            return Err(IntentError::InvalidInput(
                "close_task requires non-empty verification evidence".into(),
            ));
        }
        self.with_task_tx(id, "task_closed", |tx, task| {
            if !force {
                let open_findings: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM findings WHERE task_id = ?1 AND status = 'open'",
                    params![&task.id],
                    |r| r.get(0),
                )?;
                if open_findings > 0 {
                    return Err(IntentError::InvalidInput(format!(
                        "cannot close '{}': {open_findings} open finding(s) remain",
                        task.id
                    )));
                }
                let verified_clean = task.last_verify_passed == Some(true)
                    && closed_sha
                        .as_deref()
                        .is_none_or(|sha| task.last_verified_sha.as_deref() == Some(sha));
                if !verified_clean {
                    return Err(IntentError::InvalidInput(format!(
                        "cannot close '{}': clean HEAD verification is required (or pass --force)",
                        task.id
                    )));
                }
            }
            task.status = TaskStatus::Done;
            task.claimed_by = None;
            task.claim_expires_at = None;
            task.attention = AttentionState::None;
            task.attention_msg = None;
            task.closed_sha = closed_sha.or_else(|| task.last_verified_sha.clone());
            task.close_evidence = Some(evidence.to_string());
            Ok(())
        })
    }

    /// Builds a structured `TaskCard` containing live findings counts and scale routing.
    pub fn get_card(&self, id: &str) -> Result<TaskCard> {
        if !self.has_readable_db() {
            return Err(IntentError::TaskNotFound(id.to_string()));
        }
        let conn = self.connect()?;
        let task = get_task_with_conn(&conn, id)?;
        let open_findings: i64 = conn.query_row(
            "SELECT COUNT(*) FROM findings WHERE task_id = ?1 AND status = 'open'",
            params![id],
            |r| r.get(0),
        )?;
        let scale_route = route_task(task.tier, task.mode);

        Ok(TaskCard {
            id: task.id,
            title: task.title,
            status: task.status,
            tier: task.tier,
            mode: task.mode,
            scale_route,
            description: task.description,
            acceptance_criteria: task.acceptance_criteria,
            worktree_path: task.worktree_path,
            branch: task.branch,
            owned_paths: task.owned_paths,
            last_verified_sha: task.last_verified_sha,
            last_verify_passed: task.last_verify_passed,
            verify_runs: task.verify_runs,
            open_findings,
            resolved_findings: task.findings_resolved,
            revision: task.revision,
            claimed_by: task.claimed_by,
            claim_expires_at: task.claim_expires_at,
            attention: task.attention,
            attention_msg: task.attention_msg,
            handoff_note: task.handoff_note,
            closed_sha: task.closed_sha,
            close_evidence: task.close_evidence,
            updated_at: task.updated_at,
        })
    }

    /// Serializes a task card as compact YAML for `intent_get_card`.
    pub fn get_card_yaml(&self, id: &str) -> Result<String> {
        Ok(self.get_card(id)?.to_yaml())
    }

    /// Records a verification run in SQLite and `.anvil/events.jsonl`.
    pub fn record_verify_run(&self, input: RecordVerifyRunInput) -> Result<VerifyRunRecord> {
        self.ensure_writable()?;
        let mut conn = self.connect()?;
        let tx = Self::begin_immediate(&mut conn)?;

        if let Some(ref tid) = input.task_id {
            Self::ensure_task_exists(&tx, tid)?;
        }

        let now = Utc::now();
        tx.execute(
            "INSERT INTO verify_runs (
                task_id, head_sha, tree_blake3, clean_stamp,
                check_ok, clippy_ok, test_ok, anti_tautology_ok,
                tests_passed, tests_failed, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                &input.task_id,
                &input.head_sha,
                &input.tree_blake3,
                i64::from(input.clean_stamp),
                i64::from(input.check_ok),
                i64::from(input.clippy_ok),
                i64::from(input.test_ok),
                i64::from(input.anti_tautology_ok),
                input.tests_passed,
                input.tests_failed,
                now.to_rfc3339(),
            ],
        )?;
        let run_id = tx.last_insert_rowid();

        if let Some(ref tid) = input.task_id {
            tx.execute(
                "UPDATE tasks SET
                    last_verified_sha = ?2,
                    last_verify_passed = ?3,
                    verify_runs = verify_runs + 1,
                    updated_at = ?4
                 WHERE id = ?1",
                params![
                    tid,
                    &input.head_sha,
                    i64::from(input.clean_stamp),
                    now.to_rfc3339()
                ],
            )?;
        }

        let record = VerifyRunRecord {
            id: run_id,
            task_id: input.task_id.clone(),
            head_sha: input.head_sha,
            tree_blake3: input.tree_blake3,
            clean_stamp: input.clean_stamp,
            check_ok: input.check_ok,
            clippy_ok: input.clippy_ok,
            test_ok: input.test_ok,
            anti_tautology_ok: input.anti_tautology_ok,
            tests_passed: input.tests_passed,
            tests_failed: input.tests_failed,
            created_at: now,
        };

        let event = Self::prepare_event(
            &tx,
            "verify_recorded",
            input.task_id.as_deref(),
            serde_json::to_value(&record)?,
        )?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(record)
    }

    /// Opens an adversarial review finding in the SARIF-lite ledger.
    pub fn open_finding(&self, input: OpenFindingInput) -> Result<Finding> {
        self.ensure_writable()?;
        if input.file.trim().is_empty() || input.mechanism.trim().is_empty() {
            return Err(IntentError::InvalidInput(
                "finding file and mechanism cannot be empty".to_string(),
            ));
        }
        let clean_file = validate_rel_path_syntax(&input.file)?
            .to_string_lossy()
            .replace('\\', "/");

        let mut conn = self.connect()?;
        let tx = Self::begin_immediate(&mut conn)?;

        if let Some(ref tid) = input.task_id {
            Self::ensure_task_exists(&tx, tid)?;
        }

        let id = format!("F-{}", Self::next_counter(&tx, "finding_seq")?);
        let now = Utc::now();
        let category = input.category.unwrap_or_default();
        let confidence = input.confidence.unwrap_or_default();

        tx.execute(
            "INSERT INTO findings (
                id, task_id, severity, category, confidence, file, line, line_end, mechanism,
                repro_cmd, reviewer_model, hunk_hash, suggested_patch, commit_sha, review_job_id,
                status, resolved_sha, resolution_note, created_at, resolved_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 'open', NULL, NULL, ?16, NULL)",
            params![
                &id,
                &input.task_id,
                input.severity.as_str(),
                category.as_str(),
                confidence.as_str(),
                &clean_file,
                input.line.map(i64::from),
                input.line_end.map(i64::from),
                &input.mechanism,
                &input.repro_cmd,
                &input.reviewer_model,
                &input.hunk_hash,
                &input.suggested_patch,
                &input.commit_sha,
                &input.review_job_id,
                now.to_rfc3339(),
            ],
        )?;

        if let Some(ref tid) = input.task_id {
            tx.execute(
                "UPDATE tasks SET findings_opened = findings_opened + 1, updated_at = ?2 WHERE id = ?1",
                params![tid, now.to_rfc3339()],
            )?;
        }

        let finding = Finding {
            id: id.clone(),
            task_id: input.task_id.clone(),
            severity: input.severity,
            category,
            confidence,
            file: clean_file,
            line: input.line,
            line_end: input.line_end,
            mechanism: input.mechanism,
            repro_cmd: input.repro_cmd,
            reviewer_model: input.reviewer_model,
            hunk_hash: input.hunk_hash,
            suggested_patch: input.suggested_patch,
            commit_sha: input.commit_sha,
            review_job_id: input.review_job_id,
            status: FindingStatus::Open,
            resolved_sha: None,
            resolution_note: None,
            created_at: now,
            resolved_at: None,
        };

        let event = Self::prepare_event(
            &tx,
            "finding_opened",
            input.task_id.as_deref(),
            serde_json::to_value(&finding)?,
        )?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(finding)
    }

    /// Retrieves a single adversarial finding by ID.
    pub fn get_finding(&self, id: &str) -> Result<Finding> {
        if !self.has_readable_db() {
            return Err(IntentError::FindingNotFound(id.to_string()));
        }
        let conn = self.connect()?;
        let cols = finding_columns(&conn)?;
        let sql = format!("SELECT {cols} FROM findings WHERE id = ?1");
        conn.query_row(&sql, params![id], row_to_finding)
            .optional()?
            .ok_or_else(|| IntentError::FindingNotFound(id.to_string()))
    }

    /// Lists findings optionally filtered by task ID and open-only status.
    pub fn list_findings(&self, task_id: Option<&str>, open_only: bool) -> Result<Vec<Finding>> {
        if !self.has_readable_db() {
            return Ok(Vec::new());
        }
        let conn = self.connect()?;
        let cols = finding_columns(&conn)?;
        let sql = format!("SELECT {cols} FROM findings ORDER BY created_at ASC, id ASC");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_finding)?;
        let mut out = Vec::new();
        for row in rows {
            let f = row?;
            if task_id.is_some_and(|tid| f.task_id.as_deref() != Some(tid)) {
                continue;
            }
            if open_only && f.status != FindingStatus::Open {
                continue;
            }
            out.push(f);
        }
        Ok(out)
    }

    /// Updates a finding's line anchor and hunk digest after branch movement or compaction.
    pub fn reanchor_finding(
        &self,
        id: &str,
        line: Option<u32>,
        line_end: Option<u32>,
        hunk_hash: Option<String>,
    ) -> Result<Finding> {
        self.ensure_writable()?;
        let mut conn = self.connect()?;
        let tx = Self::begin_immediate(&mut conn)?;
        let cols = finding_columns(&tx)?;
        let sql = format!("SELECT {cols} FROM findings WHERE id = ?1");
        let mut finding = tx
            .query_row(&sql, params![id], row_to_finding)
            .optional()?
            .ok_or_else(|| IntentError::FindingNotFound(id.to_string()))?;

        finding.line = line;
        finding.line_end = line_end;
        finding.hunk_hash = hunk_hash;
        tx.execute(
            "UPDATE findings SET line = ?2, line_end = ?3, hunk_hash = ?4 WHERE id = ?1",
            params![
                &finding.id,
                finding.line.map(i64::from),
                finding.line_end.map(i64::from),
                &finding.hunk_hash,
            ],
        )?;
        let event = Self::prepare_event(
            &tx,
            "finding_reanchored",
            finding.task_id.as_deref(),
            serde_json::to_value(&finding)?,
        )?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(finding)
    }

    /// Resolves (or marks `wont_fix`) an adversarial finding with a resolved commit SHA.
    pub fn resolve_finding(
        &self,
        id: &str,
        status: FindingStatus,
        resolved_sha: Option<String>,
        resolution_note: Option<String>,
    ) -> Result<Finding> {
        self.ensure_writable()?;
        if status == FindingStatus::Open {
            return Err(IntentError::InvalidInput(
                "resolve_finding requires status 'resolved' or 'wont_fix'".to_string(),
            ));
        }

        let mut conn = self.connect()?;
        let tx = Self::begin_immediate(&mut conn)?;

        let cols = finding_columns(&tx)?;
        let sql = format!("SELECT {cols} FROM findings WHERE id = ?1");
        let mut finding = tx
            .query_row(&sql, params![id], row_to_finding)
            .optional()?
            .ok_or_else(|| IntentError::FindingNotFound(id.to_string()))?;

        let was_open = finding.status == FindingStatus::Open;
        let now = Utc::now();
        finding.status = status;
        finding.resolved_sha = resolved_sha;
        finding.resolution_note = resolution_note;
        finding.resolved_at = Some(now);

        tx.execute(
            "UPDATE findings SET
                status = ?2, resolved_sha = ?3, resolution_note = ?4, resolved_at = ?5
             WHERE id = ?1",
            params![
                &finding.id,
                finding.status.as_str(),
                &finding.resolved_sha,
                &finding.resolution_note,
                now.to_rfc3339(),
            ],
        )?;

        if was_open && let Some(ref tid) = finding.task_id {
            tx.execute(
                "UPDATE tasks SET findings_resolved = findings_resolved + 1, updated_at = ?2 WHERE id = ?1",
                params![tid, now.to_rfc3339()],
            )?;
        }

        let event = Self::prepare_event(
            &tx,
            "finding_resolved",
            finding.task_id.as_deref(),
            serde_json::to_value(&finding)?,
        )?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(finding)
    }

    /// Computes aggregate and per-task quality metrics for `anvil stats`.
    pub fn stats(&self) -> Result<AnvilStats> {
        if !self.has_readable_db() {
            return Ok(AnvilStats::default());
        }
        let conn = self.connect()?;
        let tasks = list_tasks_with_conn(&conn, &ListTasksFilter::default())?;
        let total_tasks = tasks.len() as i64;
        let tasks_done = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Done)
            .count() as i64;

        let (total_verify_runs, clean_verify_runs): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(clean_stamp), 0) FROM verify_runs",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (total_findings, open_findings): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN status = 'open' THEN 1 ELSE 0 END), 0) FROM findings",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let resolved_findings = total_findings - open_findings;

        let mut clean_by_task: HashMap<String, i64> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT task_id, COUNT(*) FROM verify_runs WHERE task_id IS NOT NULL AND clean_stamp = 1 GROUP BY task_id",
            )?;
            for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (tid, cnt) = row?;
                clean_by_task.insert(tid, cnt);
            }
        }

        let mut open_by_task: HashMap<String, i64> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT task_id, COUNT(*) FROM findings WHERE task_id IS NOT NULL AND status = 'open' GROUP BY task_id",
            )?;
            for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (tid, cnt) = row?;
                open_by_task.insert(tid, cnt);
            }
        }

        let task_stats = tasks
            .into_iter()
            .map(|t| {
                let clean_verify_runs = clean_by_task.get(&t.id).copied().unwrap_or(0);
                let open_f = open_by_task.get(&t.id).copied().unwrap_or(0);
                TaskStats {
                    task_id: t.id,
                    title: t.title,
                    tier: t.tier,
                    status: t.status,
                    verify_runs: t.verify_runs,
                    clean_verify_runs,
                    findings_opened: t.findings_opened,
                    findings_resolved: t.findings_resolved,
                    open_findings: open_f,
                }
            })
            .collect();

        let (pending_reviews, completed_reviews): (i64, i64) =
            if table_exists(&conn, "review_jobs")? {
                conn.query_row(
                    "SELECT
                    COALESCE(SUM(CASE WHEN status IN ('pending', 'running') THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0)
                 FROM review_jobs",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?
            } else {
                (0, 0)
            };

        let active_learnings: i64 = if table_exists(&conn, "learnings")? {
            conn.query_row("SELECT COUNT(*) FROM learnings WHERE active = 1", [], |r| {
                r.get(0)
            })?
        } else {
            0
        };

        Ok(AnvilStats {
            total_tasks,
            tasks_done,
            total_verify_runs,
            clean_verify_runs,
            total_findings,
            open_findings,
            resolved_findings,
            pending_reviews,
            completed_reviews,
            active_learnings,
            tasks: task_stats,
        })
    }

    /// Reads all events currently persisted in `.anvil/events.jsonl`.
    pub fn read_events(&self) -> Result<Vec<IntentEvent>> {
        if !self.events_path.exists() {
            return Ok(Vec::new());
        }
        let file = File::open(&self.events_path)?;
        let reader = BufReader::new(file);
        let mut events = Vec::new();
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            events.push(serde_json::from_str::<IntentEvent>(&line)?);
        }
        Ok(events)
    }
}

fn task_columns(conn: &Connection) -> Result<&'static str> {
    let mut stmt = conn.prepare("PRAGMA table_info(tasks)")?;
    let cols: HashSet<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(if cols.contains("revision") {
        TASK_COLS
    } else {
        LEGACY_TASK_COLS
    })
}

fn finding_columns(conn: &Connection) -> Result<&'static str> {
    let mut stmt = conn.prepare("PRAGMA table_info(findings)")?;
    let cols: HashSet<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(if cols.contains("line_end") {
        FINDING_COLS
    } else {
        LEGACY_FINDING_COLS
    })
}

pub(crate) fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    let found: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![table],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn migrate_schema(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("PRAGMA table_info(tasks)")?;
    let existing: HashSet<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<_, _>>()?;
    drop(stmt);

    for (col, ddl) in [
        (
            "revision",
            "ALTER TABLE tasks ADD COLUMN revision INTEGER NOT NULL DEFAULT 1",
        ),
        ("claimed_by", "ALTER TABLE tasks ADD COLUMN claimed_by TEXT"),
        (
            "claim_expires_at",
            "ALTER TABLE tasks ADD COLUMN claim_expires_at TEXT",
        ),
        (
            "attention",
            "ALTER TABLE tasks ADD COLUMN attention TEXT NOT NULL DEFAULT 'none'",
        ),
        (
            "attention_msg",
            "ALTER TABLE tasks ADD COLUMN attention_msg TEXT",
        ),
        (
            "handoff_note",
            "ALTER TABLE tasks ADD COLUMN handoff_note TEXT",
        ),
        ("closed_sha", "ALTER TABLE tasks ADD COLUMN closed_sha TEXT"),
        (
            "close_evidence",
            "ALTER TABLE tasks ADD COLUMN close_evidence TEXT",
        ),
    ] {
        if !existing.contains(col) {
            conn.execute(ddl, [])?;
        }
    }

    let mut fstmt = conn.prepare("PRAGMA table_info(findings)")?;
    let fcols: HashSet<String> = fstmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<_, _>>()?;
    drop(fstmt);

    for (col, ddl) in [
        (
            "line_end",
            "ALTER TABLE findings ADD COLUMN line_end INTEGER",
        ),
        (
            "category",
            "ALTER TABLE findings ADD COLUMN category TEXT NOT NULL DEFAULT 'bug'",
        ),
        (
            "confidence",
            "ALTER TABLE findings ADD COLUMN confidence TEXT NOT NULL DEFAULT 'high'",
        ),
        (
            "hunk_hash",
            "ALTER TABLE findings ADD COLUMN hunk_hash TEXT",
        ),
        (
            "suggested_patch",
            "ALTER TABLE findings ADD COLUMN suggested_patch TEXT",
        ),
        (
            "commit_sha",
            "ALTER TABLE findings ADD COLUMN commit_sha TEXT",
        ),
        (
            "review_job_id",
            "ALTER TABLE findings ADD COLUMN review_job_id TEXT",
        ),
    ] {
        if !fcols.contains(col) {
            conn.execute(ddl, [])?;
        }
    }
    Ok(())
}

fn get_task_with_conn(conn: &Connection, id: &str) -> Result<Task> {
    let cols = task_columns(conn)?;
    let sql = format!("SELECT {cols} FROM tasks WHERE id = ?1");
    conn.query_row(&sql, params![id], row_to_task)
        .optional()?
        .ok_or_else(|| IntentError::TaskNotFound(id.to_string()))
}

fn list_tasks_with_conn(conn: &Connection, filter: &ListTasksFilter) -> Result<Vec<Task>> {
    let cols = task_columns(conn)?;
    let sql = format!("SELECT {cols} FROM tasks ORDER BY created_at DESC, id DESC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], row_to_task)?;
    let mut tasks = Vec::new();
    for row in rows {
        let task = row?;
        if filter.status.is_some_and(|s| task.status != s)
            || filter.tier.is_some_and(|t| task.tier != t)
            || filter.mode.is_some_and(|m| task.mode != m)
        {
            continue;
        }
        tasks.push(task);
    }
    Ok(tasks)
}

/// Validates that a task ID is a safe single path/slug component.
pub fn validate_task_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || id.starts_with('.')
        || id.contains("..")
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(IntentError::InvalidInput(format!(
            "invalid task id '{id}'; use 1..64 ASCII [A-Za-z0-9._-] chars without leading '.' or '..'"
        )));
    }
    Ok(())
}

/// Validates that a relative path string is non-empty, NUL-free, and free of traversal (`..`) or root prefixes.
pub fn validate_rel_path_syntax(raw: &str) -> Result<PathBuf> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(IntentError::InvalidInput(format!(
            "invalid relative path '{raw}'"
        )));
    }
    let normalized = raw.replace('\\', "/");
    let path = Path::new(&normalized);
    if path.is_absolute() || normalized.starts_with('/') {
        return Err(IntentError::InvalidInput(format!(
            "absolute path '{raw}' is forbidden"
        )));
    }
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => clean.push(seg),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(IntentError::InvalidInput(format!(
                    "path traversal outside workspace is forbidden: '{raw}'"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(IntentError::InvalidInput("empty target path".to_string()));
    }
    Ok(clean)
}

/// Normalizes `candidate` relative to `root`, rejecting traversal outside `root` and any live/dangling symlinks.
pub fn safe_rel_path(root: &Path, candidate: &Path) -> Result<PathBuf> {
    let raw = candidate.to_string_lossy();
    if raw.contains('\0') {
        return Err(IntentError::InvalidInput(format!(
            "invalid path containing NUL byte: '{raw}'"
        )));
    }
    let canon_root = fs::canonicalize(root)?;
    let clean = if candidate.is_absolute() {
        let candidate_clean = lexical_clean(candidate);
        let stripped = candidate_clean
            .strip_prefix(&canon_root)
            .or_else(|_| candidate_clean.strip_prefix(root))
            .map_err(|_| {
                IntentError::InvalidInput(format!(
                    "absolute path '{}' lies outside root '{}'",
                    candidate.display(),
                    root.display()
                ))
            })?;
        validate_rel_path_syntax(&stripped.to_string_lossy())?
    } else {
        validate_rel_path_syntax(&raw)?
    };

    let mut cursor = canon_root;
    for comp in clean.components() {
        cursor.push(comp);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(IntentError::InvalidInput(format!(
                    "symlinks are forbidden inside repository paths: '{}'",
                    candidate.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(clean)
}

pub fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Atomically writes `contents` to `target` via a sibling temporary file, fsync, and rename.
pub fn write_atomic(target: &Path, contents: &[u8], restricted: bool) -> std::io::Result<()> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("anvil");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if restricted {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = restricted;
    let res = {
        let mut file = opts.open(&tmp)?;
        file.write_all(contents).and_then(|()| file.sync_all())
    };
    if let Err(e) = res.and_then(|()| fs::rename(&tmp, target)) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

pub(crate) fn parse_rfc3339(s: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })
}

pub(crate) fn parse_enum<T: FromStr>(s: &str) -> rusqlite::Result<T>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    s.parse::<T>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn row_to_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    let tier_str: String = row.get(3)?;
    let mode_str: String = row.get(4)?;
    let status_str: String = row.get(5)?;
    let criteria_json: String = row.get(6)?;
    let owned_json: String = row.get(9)?;
    let last_verify_passed_int: Option<i64> = row.get(11)?;
    let claim_exp_str: Option<String> = row.get(17)?;
    let att_str: String = row.get(18)?;
    let created_str: String = row.get(23)?;
    let updated_str: String = row.get(24)?;

    let acceptance_criteria: Vec<String> = serde_json::from_str(&criteria_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let owned_paths: Vec<String> = serde_json::from_str(&owned_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(Task {
        id: row.get(0)?,
        title: row.get(1)?,
        description: row.get(2)?,
        tier: parse_enum(&tier_str)?,
        mode: parse_enum(&mode_str)?,
        status: parse_enum(&status_str)?,
        acceptance_criteria,
        worktree_path: row.get(7)?,
        branch: row.get(8)?,
        owned_paths,
        last_verified_sha: row.get(10)?,
        last_verify_passed: last_verify_passed_int.map(|v| v != 0),
        verify_runs: row.get(12)?,
        findings_opened: row.get(13)?,
        findings_resolved: row.get(14)?,
        revision: row.get(15)?,
        claimed_by: row.get(16)?,
        claim_expires_at: claim_exp_str.as_deref().map(parse_rfc3339).transpose()?,
        attention: parse_enum(&att_str)?,
        attention_msg: row.get(19)?,
        handoff_note: row.get(20)?,
        closed_sha: row.get(21)?,
        close_evidence: row.get(22)?,
        created_at: parse_rfc3339(&created_str)?,
        updated_at: parse_rfc3339(&updated_str)?,
    })
}

fn row_to_finding(row: &rusqlite::Row<'_>) -> rusqlite::Result<Finding> {
    let sev_str: String = row.get(2)?;
    let line_i64: Option<i64> = row.get(4)?;
    let status_str: String = row.get(8)?;
    let created_str: String = row.get(11)?;
    let resolved_str: Option<String> = row.get(12)?;
    let line_end_i64: Option<i64> = row.get(13)?;
    let category_str: String = row.get(14)?;
    let confidence_str: String = row.get(15)?;

    Ok(Finding {
        id: row.get(0)?,
        task_id: row.get(1)?,
        severity: parse_enum(&sev_str)?,
        category: parse_enum::<FindingCategory>(&category_str)?,
        confidence: parse_enum::<FindingConfidence>(&confidence_str)?,
        file: row.get(3)?,
        line: line_i64.and_then(|v| u32::try_from(v).ok()),
        line_end: line_end_i64.and_then(|v| u32::try_from(v).ok()),
        mechanism: row.get(5)?,
        repro_cmd: row.get(6)?,
        reviewer_model: row.get(7)?,
        hunk_hash: row.get(16)?,
        suggested_patch: row.get(17)?,
        commit_sha: row.get(18)?,
        review_job_id: row.get(19)?,
        status: parse_enum(&status_str)?,
        resolved_sha: row.get(9)?,
        resolution_note: row.get(10)?,
        created_at: parse_rfc3339(&created_str)?,
        resolved_at: resolved_str.as_deref().map(parse_rfc3339).transpose()?,
    })
}
