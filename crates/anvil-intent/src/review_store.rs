use std::collections::BTreeMap;

use chrono::Utc;
use rusqlite::{OptionalExtension, params};

use crate::error::{IntentError, Result};
use crate::model::{
    CompleteReviewJobInput, CreateLearningInput, EnqueueReviewJobInput, FindingComment,
    LearningRule, ReviewJob, ReviewJobStatus, ReviewVerdict, RiskLevel, WalkthroughFile,
};
use crate::store::{IntentStore, parse_enum, parse_rfc3339, table_exists};

const REVIEW_JOB_COLS: &str = "id, task_id, commit_sha, base_ref, review_type, \
    panel_models_json, agent_backend, status, verdict, effort_score, risk_level, \
    summary_md, walkthrough_layers_json, mermaid_diagram, nitpicks_json, prompt_hash, \
    error_msg, duration_ms, created_at, finished_at";

const LEARNING_COLS: &str = "id, path_glob, pattern, rationale, source_finding_id, \
    hit_count, active, created_at";

impl IntentStore {
    /// Attaches a discussion or rebuttal comment to an existing adversarial finding.
    pub fn add_finding_comment(
        &self,
        finding_id: &str,
        author: &str,
        body: &str,
    ) -> Result<FindingComment> {
        self.ensure_writable()?;
        let author = author.trim();
        let body = body.trim();
        if author.is_empty() || body.is_empty() {
            return Err(IntentError::InvalidInput(
                "finding comment author and body cannot be empty".to_string(),
            ));
        }

        let mut conn = self.connect()?;
        let tx = IntentStore::begin_immediate(&mut conn)?;

        let task_id: Option<String> = tx
            .query_row(
                "SELECT task_id FROM findings WHERE id = ?1",
                params![finding_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| IntentError::FindingNotFound(finding_id.to_string()))?;

        let now = Utc::now();
        tx.execute(
            "INSERT INTO finding_comments (finding_id, author, body, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![finding_id, author, body, now.to_rfc3339()],
        )?;
        let id = tx.last_insert_rowid();

        let comment = FindingComment {
            id,
            finding_id: finding_id.to_string(),
            author: author.to_string(),
            body: body.to_string(),
            created_at: now,
        };

        let event = Self::prepare_event(
            &tx,
            "finding_commented",
            task_id.as_deref(),
            serde_json::to_value(&comment)?,
        )?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(comment)
    }

    /// Lists discussion/rebuttal comments for a specific finding in chronological order.
    pub fn list_finding_comments(&self, finding_id: &str) -> Result<Vec<FindingComment>> {
        if !self.has_readable_db() {
            return Ok(Vec::new());
        }
        let conn = self.connect()?;
        if !table_exists(&conn, "finding_comments")? {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare(
            "SELECT id, finding_id, author, body, created_at
             FROM finding_comments WHERE finding_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![finding_id], |row| {
            let created: String = row.get(4)?;
            Ok(FindingComment {
                id: row.get(0)?,
                finding_id: row.get(1)?,
                author: row.get(2)?,
                body: row.get(3)?,
                created_at: parse_rfc3339(&created)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Batch-fetches comments for a set of finding IDs in chronological order.
    pub fn list_comments_for_findings(
        &self,
        finding_ids: &[String],
    ) -> Result<BTreeMap<String, Vec<FindingComment>>> {
        let mut out: BTreeMap<String, Vec<FindingComment>> = BTreeMap::new();
        if finding_ids.is_empty() || !self.has_readable_db() {
            return Ok(out);
        }
        let conn = self.connect()?;
        if !table_exists(&conn, "finding_comments")? {
            return Ok(out);
        }
        for chunk in finding_ids.chunks(500) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT id, finding_id, author, body, created_at
                 FROM finding_comments WHERE finding_id IN ({placeholders}) ORDER BY id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                let created: String = row.get(4)?;
                Ok(FindingComment {
                    id: row.get(0)?,
                    finding_id: row.get(1)?,
                    author: row.get(2)?,
                    body: row.get(3)?,
                    created_at: parse_rfc3339(&created)?,
                })
            })?;
            for row in rows {
                let c = row?;
                out.entry(c.finding_id.clone()).or_default().push(c);
            }
        }
        Ok(out)
    }

    /// Enqueues a new code review job in `.anvil/state.db`.
    pub fn enqueue_review_job(&self, input: EnqueueReviewJobInput) -> Result<ReviewJob> {
        self.ensure_writable()?;
        let review_type = if input.review_type.trim().is_empty() {
            "standard".to_string()
        } else {
            input.review_type.trim().to_string()
        };

        let mut conn = self.connect()?;
        let tx = IntentStore::begin_immediate(&mut conn)?;

        if let Some(ref tid) = input.task_id {
            Self::ensure_task_exists(&tx, tid)?;
        }

        let id = format!("REV-{}", Self::next_counter(&tx, "review_seq")?);
        let now = Utc::now();
        let panel_json = serde_json::to_string(&input.panel_models)?;

        tx.execute(
            "INSERT INTO review_jobs (
                id, task_id, commit_sha, base_ref, review_type,
                panel_models_json, agent_backend, status, prompt_hash, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9)",
            params![
                &id,
                &input.task_id,
                &input.commit_sha,
                &input.base_ref,
                &review_type,
                &panel_json,
                &input.agent_backend,
                &input.prompt_hash,
                now.to_rfc3339(),
            ],
        )?;

        let job = ReviewJob {
            id: id.clone(),
            task_id: input.task_id.clone(),
            commit_sha: input.commit_sha,
            base_ref: input.base_ref,
            review_type,
            panel_models: input.panel_models,
            agent_backend: input.agent_backend,
            status: ReviewJobStatus::Pending,
            verdict: None,
            effort_score: None,
            risk_level: None,
            summary_md: None,
            walkthrough_layers: Vec::new(),
            mermaid_diagram: None,
            nitpicks: Vec::new(),
            prompt_hash: input.prompt_hash,
            error_msg: None,
            duration_ms: None,
            created_at: now,
            finished_at: None,
        };

        let event = Self::prepare_event(
            &tx,
            "review_enqueued",
            input.task_id.as_deref(),
            serde_json::to_value(&job)?,
        )?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(job)
    }

    /// Marks a pending review job as running with the chosen backend label.
    pub fn mark_review_job_running(
        &self,
        id: &str,
        agent_backend: Option<&str>,
    ) -> Result<ReviewJob> {
        self.ensure_writable()?;
        let mut conn = self.connect()?;
        let tx = IntentStore::begin_immediate(&mut conn)?;

        let mut job = get_review_job_with_conn(&tx, id)?;
        job.status = ReviewJobStatus::Running;
        if let Some(backend) = agent_backend {
            job.agent_backend = Some(backend.to_string());
        }
        tx.execute(
            "UPDATE review_jobs SET status = 'running', agent_backend = ?2 WHERE id = ?1",
            params![&job.id, &job.agent_backend],
        )?;
        let event = Self::prepare_event(
            &tx,
            "review_started",
            job.task_id.as_deref(),
            serde_json::to_value(&job)?,
        )?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(job)
    }

    /// Completes a review job with synthesized walkthrough, verdict, and metadata.
    pub fn complete_review_job(&self, input: CompleteReviewJobInput) -> Result<ReviewJob> {
        self.ensure_writable()?;
        let mut conn = self.connect()?;
        let tx = IntentStore::begin_immediate(&mut conn)?;

        let mut job = get_review_job_with_conn(&tx, &input.id)?;
        let now = Utc::now();
        job.status = ReviewJobStatus::Completed;
        job.verdict = Some(input.verdict);
        job.effort_score = input.effort_score.map(|s| s.clamp(1, 5));
        job.risk_level = input.risk_level;
        job.summary_md = input.summary_md;
        job.walkthrough_layers = input.walkthrough_layers;
        job.mermaid_diagram = input.mermaid_diagram;
        job.nitpicks = input.nitpicks;
        if let Some(models) = input.panel_models {
            job.panel_models = models;
        }
        if let Some(backend) = input.agent_backend {
            job.agent_backend = Some(backend);
        }
        if let Some(ph) = input.prompt_hash {
            job.prompt_hash = Some(ph);
        }
        job.error_msg = None;
        job.duration_ms = input.duration_ms;
        job.finished_at = Some(now);

        tx.execute(
            "UPDATE review_jobs SET
                status = 'completed', verdict = ?2, effort_score = ?3, risk_level = ?4,
                summary_md = ?5, walkthrough_layers_json = ?6, mermaid_diagram = ?7,
                nitpicks_json = ?8, panel_models_json = ?9, agent_backend = ?10,
                prompt_hash = ?11, error_msg = NULL, duration_ms = ?12, finished_at = ?13
             WHERE id = ?1",
            params![
                &job.id,
                job.verdict.map(|v| v.as_str()),
                job.effort_score.map(i64::from),
                job.risk_level.map(|r| r.as_str()),
                &job.summary_md,
                serde_json::to_string(&job.walkthrough_layers)?,
                &job.mermaid_diagram,
                serde_json::to_string(&job.nitpicks)?,
                serde_json::to_string(&job.panel_models)?,
                &job.agent_backend,
                &job.prompt_hash,
                job.duration_ms,
                now.to_rfc3339(),
            ],
        )?;

        let event = Self::prepare_event(
            &tx,
            "review_completed",
            job.task_id.as_deref(),
            serde_json::to_value(&job)?,
        )?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(job)
    }

    /// Marks a review job as failed with a bounded error message.
    pub fn fail_review_job(
        &self,
        id: &str,
        error_msg: &str,
        duration_ms: Option<i64>,
    ) -> Result<ReviewJob> {
        self.ensure_writable()?;
        let mut conn = self.connect()?;
        let tx = IntentStore::begin_immediate(&mut conn)?;

        let mut job = get_review_job_with_conn(&tx, id)?;
        let now = Utc::now();
        job.status = ReviewJobStatus::Failed;
        job.error_msg = Some(error_msg.to_string());
        job.duration_ms = duration_ms;
        job.finished_at = Some(now);

        tx.execute(
            "UPDATE review_jobs SET status = 'failed', error_msg = ?2, duration_ms = ?3, finished_at = ?4
             WHERE id = ?1",
            params![&job.id, &job.error_msg, job.duration_ms, now.to_rfc3339()],
        )?;

        let event = Self::prepare_event(
            &tx,
            "review_failed",
            job.task_id.as_deref(),
            serde_json::to_value(&job)?,
        )?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(job)
    }

    /// Marks stale pending review jobs for the same task as superseded when a newer commit arrives.
    pub fn supersede_pending_reviews(
        &self,
        task_id: Option<&str>,
        keep_id: Option<&str>,
    ) -> Result<usize> {
        self.ensure_writable()?;
        let conn = self.connect()?;
        let updated = match (task_id, keep_id) {
            (Some(tid), Some(kid)) => conn.execute(
                "UPDATE review_jobs SET status = 'superseded'
                 WHERE status = 'pending' AND task_id = ?1 AND id != ?2",
                params![tid, kid],
            )?,
            (Some(tid), None) => conn.execute(
                "UPDATE review_jobs SET status = 'superseded'
                 WHERE status = 'pending' AND task_id = ?1",
                params![tid],
            )?,
            (None, Some(kid)) => conn.execute(
                "UPDATE review_jobs SET status = 'superseded'
                 WHERE status = 'pending' AND task_id IS NULL AND id != ?1",
                params![kid],
            )?,
            (None, None) => conn.execute(
                "UPDATE review_jobs SET status = 'superseded' WHERE status = 'pending'",
                [],
            )?,
        };
        Ok(updated)
    }

    /// Retrieves a single review job by ID.
    pub fn get_review_job(&self, id: &str) -> Result<ReviewJob> {
        if !self.has_readable_db() {
            return Err(IntentError::ReviewJobNotFound(id.to_string()));
        }
        let conn = self.connect()?;
        if !table_exists(&conn, "review_jobs")? {
            return Err(IntentError::ReviewJobNotFound(id.to_string()));
        }
        get_review_job_with_conn(&conn, id)
    }

    /// Lists review jobs ordered newest-first, optionally filtered by `task_id` and `status`.
    pub fn list_review_jobs(
        &self,
        task_id: Option<&str>,
        status: Option<ReviewJobStatus>,
    ) -> Result<Vec<ReviewJob>> {
        if !self.has_readable_db() {
            return Ok(Vec::new());
        }
        let conn = self.connect()?;
        if !table_exists(&conn, "review_jobs")? {
            return Ok(Vec::new());
        }
        let sql =
            format!("SELECT {REVIEW_JOB_COLS} FROM review_jobs ORDER BY created_at DESC, id DESC");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_review_job)?;
        let mut out = Vec::new();
        for row in rows {
            let job = row?;
            if task_id.is_some_and(|tid| job.task_id.as_deref() != Some(tid)) {
                continue;
            }
            if status.is_some_and(|st| job.status != st) {
                continue;
            }
            out.push(job);
        }
        Ok(out)
    }

    /// Returns the most recent completed review job, scoped optionally to `task_id`.
    pub fn latest_completed_review(&self, task_id: Option<&str>) -> Result<Option<ReviewJob>> {
        let completed = self.list_review_jobs(task_id, Some(ReviewJobStatus::Completed))?;
        Ok(completed.into_iter().next())
    }

    /// Persists a reviewer learning rule (for false-positive suppression or repo conventions).
    pub fn add_learning(&self, input: CreateLearningInput) -> Result<LearningRule> {
        self.ensure_writable()?;
        let pattern = input.pattern.trim();
        let rationale = input.rationale.trim();
        if pattern.is_empty() || rationale.is_empty() {
            return Err(IntentError::InvalidInput(
                "learning pattern and rationale cannot be empty".to_string(),
            ));
        }
        let path_glob = if input.path_glob.trim().is_empty() {
            "**/*".to_string()
        } else {
            input.path_glob.trim().to_string()
        };

        let mut conn = self.connect()?;
        let tx = IntentStore::begin_immediate(&mut conn)?;

        if let Some(ref fid) = input.source_finding_id {
            let exists: Option<String> = tx
                .query_row("SELECT id FROM findings WHERE id = ?1", params![fid], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Err(IntentError::FindingNotFound(fid.clone()));
            }
        }

        let id = format!("LRN-{}", Self::next_counter(&tx, "learning_seq")?);
        let now = Utc::now();

        tx.execute(
            "INSERT INTO learnings (
                id, path_glob, pattern, rationale, source_finding_id, hit_count, active, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 0, 1, ?6)",
            params![
                &id,
                &path_glob,
                pattern,
                rationale,
                &input.source_finding_id,
                now.to_rfc3339(),
            ],
        )?;

        let rule = LearningRule {
            id: id.clone(),
            path_glob,
            pattern: pattern.to_string(),
            rationale: rationale.to_string(),
            source_finding_id: input.source_finding_id,
            hit_count: 0,
            active: true,
            created_at: now,
        };

        let event = Self::prepare_event(&tx, "learning_added", None, serde_json::to_value(&rule)?)?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(rule)
    }

    /// Lists reviewer learning rules (`active_only = true` filters out deactivated rules).
    pub fn list_learnings(&self, active_only: bool) -> Result<Vec<LearningRule>> {
        if !self.has_readable_db() {
            return Ok(Vec::new());
        }
        let conn = self.connect()?;
        if !table_exists(&conn, "learnings")? {
            return Ok(Vec::new());
        }
        let sql = if active_only {
            format!("SELECT {LEARNING_COLS} FROM learnings WHERE active = 1 ORDER BY id ASC")
        } else {
            format!("SELECT {LEARNING_COLS} FROM learnings ORDER BY id ASC")
        };
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_learning)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Deactivates a learning rule so it is no longer injected into review packets.
    pub fn deactivate_learning(&self, id: &str) -> Result<LearningRule> {
        self.ensure_writable()?;
        let mut conn = self.connect()?;
        let tx = IntentStore::begin_immediate(&mut conn)?;
        let sql = format!("SELECT {LEARNING_COLS} FROM learnings WHERE id = ?1");
        let mut rule = tx
            .query_row(&sql, params![id], row_to_learning)
            .optional()?
            .ok_or_else(|| IntentError::LearningNotFound(id.to_string()))?;
        rule.active = false;
        tx.execute("UPDATE learnings SET active = 0 WHERE id = ?1", params![id])?;
        let event = Self::prepare_event(
            &tx,
            "learning_deactivated",
            None,
            serde_json::to_value(&rule)?,
        )?;
        tx.commit()?;
        self.write_event(&event)?;
        Ok(rule)
    }

    /// Increments the suppression hit counter for a matching learning rule.
    pub fn increment_learning_hit(&self, id: &str) -> Result<()> {
        self.ensure_writable()?;
        let conn = self.connect()?;
        let changed = conn.execute(
            "UPDATE learnings SET hit_count = hit_count + 1 WHERE id = ?1",
            params![id],
        )?;
        if changed == 0 {
            return Err(IntentError::LearningNotFound(id.to_string()));
        }
        Ok(())
    }
}

fn get_review_job_with_conn(conn: &rusqlite::Connection, id: &str) -> Result<ReviewJob> {
    let sql = format!("SELECT {REVIEW_JOB_COLS} FROM review_jobs WHERE id = ?1");
    conn.query_row(&sql, params![id], row_to_review_job)
        .optional()?
        .ok_or_else(|| IntentError::ReviewJobNotFound(id.to_string()))
}

fn row_to_review_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReviewJob> {
    let panel_json: String = row.get(5)?;
    let status_str: String = row.get(7)?;
    let verdict_str: Option<String> = row.get(8)?;
    let effort_i64: Option<i64> = row.get(9)?;
    let risk_str: Option<String> = row.get(10)?;
    let layers_json: String = row.get(12)?;
    let nitpicks_json: String = row.get(14)?;
    let created_str: String = row.get(18)?;
    let finished_str: Option<String> = row.get(19)?;

    let panel_models: Vec<String> = serde_json::from_str(&panel_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let walkthrough_layers: Vec<WalkthroughFile> =
        serde_json::from_str(&layers_json).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(12, rusqlite::types::Type::Text, Box::new(e))
        })?;
    let nitpicks: Vec<String> = serde_json::from_str(&nitpicks_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(14, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(ReviewJob {
        id: row.get(0)?,
        task_id: row.get(1)?,
        commit_sha: row.get(2)?,
        base_ref: row.get(3)?,
        review_type: row.get(4)?,
        panel_models,
        agent_backend: row.get(6)?,
        status: parse_enum(&status_str)?,
        verdict: verdict_str
            .as_deref()
            .map(parse_enum::<ReviewVerdict>)
            .transpose()?,
        effort_score: effort_i64.and_then(|v| u8::try_from(v).ok()),
        risk_level: risk_str
            .as_deref()
            .map(parse_enum::<RiskLevel>)
            .transpose()?,
        summary_md: row.get(11)?,
        walkthrough_layers,
        mermaid_diagram: row.get(13)?,
        nitpicks,
        prompt_hash: row.get(15)?,
        error_msg: row.get(16)?,
        duration_ms: row.get(17)?,
        created_at: parse_rfc3339(&created_str)?,
        finished_at: finished_str.as_deref().map(parse_rfc3339).transpose()?,
    })
}

fn row_to_learning(row: &rusqlite::Row<'_>) -> rusqlite::Result<LearningRule> {
    let active_int: i64 = row.get(6)?;
    let created_str: String = row.get(7)?;
    Ok(LearningRule {
        id: row.get(0)?,
        path_glob: row.get(1)?,
        pattern: row.get(2)?,
        rationale: row.get(3)?,
        source_finding_id: row.get(4)?,
        hit_count: row.get(5)?,
        active: active_int != 0,
        created_at: parse_rfc3339(&created_str)?,
    })
}
