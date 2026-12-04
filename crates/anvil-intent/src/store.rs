use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use crate::error::{IntentError, Result};
use crate::model::{
    AnvilStats, CreateTaskInput, Finding, FindingStatus, IntentEvent, ListTasksFilter,
    OpenFindingInput, RecordVerifyRunInput, Task, TaskCard, TaskMode, TaskStats, TaskStatus,
    UpdateTaskInput, VerifyRunRecord,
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
    file TEXT NOT NULL,
    line INTEGER,
    mechanism TEXT NOT NULL,
    repro_cmd TEXT,
    reviewer_model TEXT,
    status TEXT NOT NULL,
    resolved_sha TEXT,
    resolution_note TEXT,
    created_at TEXT NOT NULL,
    resolved_at TEXT,
    FOREIGN KEY(task_id) REFERENCES tasks(id) ON DELETE SET NULL
);
"#;

/// Local-first system of record backed by `.anvil/state.db` and `.anvil/events.jsonl`.
#[derive(Debug, Clone)]
pub struct IntentStore {
    workspace_root: PathBuf,
    anvil_dir: PathBuf,
    db_path: PathBuf,
    events_path: PathBuf,
    read_only: bool,
}

impl IntentStore {
    /// Opens or initializes `.anvil/state.db` and `.anvil/events.jsonl` under `workspace_root`.
    pub fn open(workspace_root: impl AsRef<Path>) -> Result<Self> {
        let workspace_root = workspace_root.as_ref().to_path_buf();
        let anvil_dir = workspace_root.join(".anvil");
        fs::create_dir_all(&anvil_dir)?;

        let db_path = anvil_dir.join("state.db");
        let events_path = anvil_dir.join("events.jsonl");

        let store = Self {
            workspace_root,
            anvil_dir,
            db_path,
            events_path,
            read_only: false,
        };
        let conn = store.connect()?;
        conn.execute_batch(SCHEMA_SQL)?;
        if !store.events_path.exists() {
            File::create(&store.events_path)?;
        }
        Ok(store)
    }

    /// Opens `.anvil/state.db` in strict read-only mode without creating files or directories.
    pub fn open_readonly(workspace_root: impl AsRef<Path>) -> Result<Self> {
        let workspace_root = workspace_root.as_ref().to_path_buf();
        let anvil_dir = workspace_root.join(".anvil");
        let db_path = anvil_dir.join("state.db");
        let events_path = anvil_dir.join("events.jsonl");
        Ok(Self {
            workspace_root,
            anvil_dir,
            db_path,
            events_path,
            read_only: true,
        })
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    pub fn anvil_dir(&self) -> &Path {
        &self.anvil_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn events_path(&self) -> &Path {
        &self.events_path
    }

    fn connect(&self) -> Result<Connection> {
        if self.read_only {
            let conn = Connection::open_with_flags(
                &self.db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.pragma_update(None, "busy_timeout", 5000)?;
            return Ok(conn);
        }
        let conn = Connection::open(&self.db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        Ok(conn)
    }

    fn ensure_writable(&self) -> Result<()> {
        if self.read_only {
            return Err(IntentError::InvalidInput(
                "cannot mutate read-only IntentStore".to_string(),
            ));
        }
        Ok(())
    }

    fn next_counter(tx: &rusqlite::Transaction<'_>, name: &str) -> Result<u64> {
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

    fn append_event_with_conn(
        &self,
        tx: &rusqlite::Transaction<'_>,
        kind: &str,
        task_id: Option<&str>,
        payload: serde_json::Value,
    ) -> Result<IntentEvent> {
        let seq = Self::next_counter(tx, "event_seq")?;
        let event = IntentEvent {
            seq,
            ts: Utc::now(),
            kind: kind.to_string(),
            task_id: task_id.map(str::to_string),
            payload,
        };
        let mut line = serde_json::to_string(&event)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.events_path)?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        Ok(event)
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
        let tx = conn.transaction()?;

        let id = match input.id {
            Some(custom) => {
                validate_task_id(&custom)?;
                custom
            }
            None => {
                let seq = Self::next_counter(&tx, "task_seq")?;
                format!("ANV-{seq}")
            }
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

        let acceptance_json = serde_json::to_string(&input.acceptance_criteria)?;
        let owned_paths_json = serde_json::to_string(&input.owned_paths)?;

        tx.execute(
            "INSERT INTO tasks (
                id, title, description, tier, mode, status,
                acceptance_criteria_json, worktree_path, branch, owned_paths_json,
                last_verified_sha, last_verify_passed, verify_runs,
                findings_opened, findings_resolved, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, NULL, NULL, 0, 0, 0, ?9, ?10)",
            params![
                &id,
                &input.title,
                &input.description,
                tier.as_str(),
                mode.as_str(),
                status.as_str(),
                &acceptance_json,
                &owned_paths_json,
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
            created_at: now,
            updated_at: now,
        };

        self.append_event_with_conn(
            &tx,
            "task_created",
            Some(&id),
            serde_json::to_value(&task)?,
        )?;
        tx.commit()?;
        Ok(task)
    }

    /// Retrieves a single task by ID.
    pub fn get_task(&self, id: &str) -> Result<Task> {
        if self.read_only && !self.db_path.exists() {
            return Err(IntentError::TaskNotFound(id.to_string()));
        }
        let conn = self.connect()?;
        let task = conn
            .query_row(
                "SELECT id, title, description, tier, mode, status,
                        acceptance_criteria_json, worktree_path, branch, owned_paths_json,
                        last_verified_sha, last_verify_passed, verify_runs,
                        findings_opened, findings_resolved, created_at, updated_at
                 FROM tasks WHERE id = ?1",
                params![id],
                row_to_task,
            )
            .optional()?;
        task.ok_or_else(|| IntentError::TaskNotFound(id.to_string()))
    }

    /// Lists tasks filtered optionally by status, tier, and mode.
    pub fn list_tasks(&self, filter: ListTasksFilter) -> Result<Vec<Task>> {
        if self.read_only && !self.db_path.exists() {
            return Ok(Vec::new());
        }
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT id, title, description, tier, mode, status,
                    acceptance_criteria_json, worktree_path, branch, owned_paths_json,
                    last_verified_sha, last_verify_passed, verify_runs,
                    findings_opened, findings_resolved, created_at, updated_at
             FROM tasks
             ORDER BY created_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], row_to_task)?;
        let mut tasks = Vec::new();
        for row in rows {
            let task = row?;
            if let Some(status) = filter.status
                && task.status != status
            {
                continue;
            }
            if let Some(tier) = filter.tier
                && task.tier != tier
            {
                continue;
            }
            if let Some(mode) = filter.mode
                && task.mode != mode
            {
                continue;
            }
            tasks.push(task);
        }
        Ok(tasks)
    }

    /// Updates mutable task attributes and appends an `intent_updated` event.
    pub fn update_task(&self, input: UpdateTaskInput) -> Result<Task> {
        self.ensure_writable()?;
        let mut conn = self.connect()?;
        let tx = conn.transaction()?;

        let mut task = tx
            .query_row(
                "SELECT id, title, description, tier, mode, status,
                        acceptance_criteria_json, worktree_path, branch, owned_paths_json,
                        last_verified_sha, last_verify_passed, verify_runs,
                        findings_opened, findings_resolved, created_at, updated_at
                 FROM tasks WHERE id = ?1",
                params![&input.id],
                row_to_task,
            )
            .optional()?
            .ok_or_else(|| IntentError::TaskNotFound(input.id.clone()))?;

        if let Some(title) = input.title {
            if title.trim().is_empty() {
                return Err(IntentError::InvalidInput(
                    "task title cannot be empty".to_string(),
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
        task.updated_at = Utc::now();

        tx.execute(
            "UPDATE tasks SET
                title = ?2,
                description = ?3,
                tier = ?4,
                mode = ?5,
                status = ?6,
                acceptance_criteria_json = ?7,
                worktree_path = ?8,
                branch = ?9,
                owned_paths_json = ?10,
                updated_at = ?11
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
                task.updated_at.to_rfc3339(),
            ],
        )?;

        self.append_event_with_conn(
            &tx,
            "task_updated",
            Some(&task.id),
            serde_json::to_value(&task)?,
        )?;
        tx.commit()?;
        Ok(task)
    }

    /// Builds a structured `TaskCard` containing live findings counts and scale routing.
    pub fn get_card(&self, id: &str) -> Result<TaskCard> {
        let task = self.get_task(id)?;
        let conn = self.connect()?;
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
        let tx = conn.transaction()?;

        if let Some(ref tid) = input.task_id {
            let exists: Option<String> = tx
                .query_row("SELECT id FROM tasks WHERE id = ?1", params![tid], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Err(IntentError::TaskNotFound(tid.clone()));
            }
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
                    now.to_rfc3339(),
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

        self.append_event_with_conn(
            &tx,
            "verify_recorded",
            input.task_id.as_deref(),
            serde_json::to_value(&record)?,
        )?;
        tx.commit()?;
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

        let mut conn = self.connect()?;
        let tx = conn.transaction()?;

        if let Some(ref tid) = input.task_id {
            let exists: Option<String> = tx
                .query_row("SELECT id FROM tasks WHERE id = ?1", params![tid], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Err(IntentError::TaskNotFound(tid.clone()));
            }
        }

        let seq = Self::next_counter(&tx, "finding_seq")?;
        let id = format!("F-{seq}");
        let now = Utc::now();

        tx.execute(
            "INSERT INTO findings (
                id, task_id, severity, file, line, mechanism,
                repro_cmd, reviewer_model, status, resolved_sha,
                resolution_note, created_at, resolved_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', NULL, NULL, ?9, NULL)",
            params![
                &id,
                &input.task_id,
                input.severity.as_str(),
                &input.file,
                input.line.map(i64::from),
                &input.mechanism,
                &input.repro_cmd,
                &input.reviewer_model,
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
            file: input.file,
            line: input.line,
            mechanism: input.mechanism,
            repro_cmd: input.repro_cmd,
            reviewer_model: input.reviewer_model,
            status: FindingStatus::Open,
            resolved_sha: None,
            resolution_note: None,
            created_at: now,
            resolved_at: None,
        };

        self.append_event_with_conn(
            &tx,
            "finding_opened",
            input.task_id.as_deref(),
            serde_json::to_value(&finding)?,
        )?;
        tx.commit()?;
        Ok(finding)
    }

    /// Lists findings optionally filtered by task ID and open-only status.
    pub fn list_findings(&self, task_id: Option<&str>, open_only: bool) -> Result<Vec<Finding>> {
        if self.read_only && !self.db_path.exists() {
            return Ok(Vec::new());
        }
        let conn = self.connect()?;
        let mut stmt = conn.prepare(
            "SELECT id, task_id, severity, file, line, mechanism, repro_cmd,
                    reviewer_model, status, resolved_sha, resolution_note,
                    created_at, resolved_at
             FROM findings
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], row_to_finding)?;
        let mut out = Vec::new();
        for row in rows {
            let f = row?;
            if let Some(tid) = task_id
                && f.task_id.as_deref() != Some(tid)
            {
                continue;
            }
            if open_only && f.status != FindingStatus::Open {
                continue;
            }
            out.push(f);
        }
        Ok(out)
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
        let tx = conn.transaction()?;

        let mut finding = tx
            .query_row(
                "SELECT id, task_id, severity, file, line, mechanism, repro_cmd,
                        reviewer_model, status, resolved_sha, resolution_note,
                        created_at, resolved_at
                 FROM findings WHERE id = ?1",
                params![id],
                row_to_finding,
            )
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
                status = ?2,
                resolved_sha = ?3,
                resolution_note = ?4,
                resolved_at = ?5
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

        self.append_event_with_conn(
            &tx,
            "finding_resolved",
            finding.task_id.as_deref(),
            serde_json::to_value(&finding)?,
        )?;
        tx.commit()?;
        Ok(finding)
    }

    /// Computes aggregate and per-task quality metrics for `anvil stats`.
    pub fn stats(&self) -> Result<AnvilStats> {
        if self.read_only && !self.db_path.exists() {
            return Ok(AnvilStats::default());
        }
        let conn = self.connect()?;
        let tasks = self.list_tasks(ListTasksFilter::default())?;
        let total_tasks = tasks.len() as i64;
        let tasks_done = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Done)
            .count() as i64;

        let total_verify_runs: i64 =
            conn.query_row("SELECT COUNT(*) FROM verify_runs", [], |r| r.get(0))?;
        let clean_verify_runs: i64 = conn.query_row(
            "SELECT COUNT(*) FROM verify_runs WHERE clean_stamp = 1",
            [],
            |r| r.get(0),
        )?;
        let total_findings: i64 =
            conn.query_row("SELECT COUNT(*) FROM findings", [], |r| r.get(0))?;
        let open_findings: i64 = conn.query_row(
            "SELECT COUNT(*) FROM findings WHERE status = 'open'",
            [],
            |r| r.get(0),
        )?;
        let resolved_findings: i64 = conn.query_row(
            "SELECT COUNT(*) FROM findings WHERE status != 'open'",
            [],
            |r| r.get(0),
        )?;

        let mut task_stats = Vec::with_capacity(tasks.len());
        for t in tasks {
            let clean_runs: i64 = conn.query_row(
                "SELECT COUNT(*) FROM verify_runs WHERE task_id = ?1 AND clean_stamp = 1",
                params![&t.id],
                |r| r.get(0),
            )?;
            let open_f: i64 = conn.query_row(
                "SELECT COUNT(*) FROM findings WHERE task_id = ?1 AND status = 'open'",
                params![&t.id],
                |r| r.get(0),
            )?;
            task_stats.push(TaskStats {
                task_id: t.id,
                title: t.title,
                tier: t.tier,
                status: t.status,
                verify_runs: t.verify_runs,
                clean_verify_runs: clean_runs,
                findings_opened: t.findings_opened,
                findings_resolved: t.findings_resolved,
                open_findings: open_f,
            });
        }

        Ok(AnvilStats {
            total_tasks,
            tasks_done,
            total_verify_runs,
            clean_verify_runs,
            total_findings,
            open_findings,
            resolved_findings,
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

fn parse_rfc3339(s: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })
}

fn parse_enum<T: FromStr>(s: &str) -> rusqlite::Result<T>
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
    let created_str: String = row.get(15)?;
    let updated_str: String = row.get(16)?;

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

    Ok(Finding {
        id: row.get(0)?,
        task_id: row.get(1)?,
        severity: parse_enum(&sev_str)?,
        file: row.get(3)?,
        line: line_i64.map(|v| v as u32),
        mechanism: row.get(5)?,
        repro_cmd: row.get(6)?,
        reviewer_model: row.get(7)?,
        status: parse_enum(&status_str)?,
        resolved_sha: row.get(9)?,
        resolution_note: row.get(10)?,
        created_at: parse_rfc3339(&created_str)?,
        resolved_at: resolved_str.as_deref().map(parse_rfc3339).transpose()?,
    })
}
