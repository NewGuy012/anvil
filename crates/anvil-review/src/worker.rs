use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anvil_git::{audit_worktree_leases, resolve_task_root, try_head_sha};
use anvil_intent::{EnqueueReviewJobInput, IntentStore, ReviewJob, ReviewJobStatus, ReviewVerdict};
use anvil_verify::{VerifyOptions, verify_run};
use serde::{Deserialize, Serialize};

use crate::compact::compact_findings;
use crate::config::{AgentBackendSpec, load_review_config};
use crate::error::{Result, ReviewError};
use crate::ingest::{IngestReviewInput, ReviewIngestReport, ingest_review_output};
use crate::packet::{ReviewPackOptions, build_review_packet};

/// Result returned when executing a review job via configured CLI backends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerRunResult {
    pub job: ReviewJob,
    pub ingest: ReviewIngestReport,
}

/// Result of running a closed-loop `anvil review refine` pass in a worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefineReport {
    pub task_id: String,
    pub iterations: usize,
    pub clean: bool,
    pub final_verdict: Option<ReviewVerdict>,
    pub remaining_open_findings: usize,
    pub history: Vec<String>,
}

/// Records a commit event and enqueues a pending `ReviewJob` when enabled in `REVIEW.md`.
pub fn enqueue_commit_review(
    workspace_root: impl AsRef<Path>,
    sha: &str,
    branch: Option<&str>,
    subject: &str,
) -> Result<Option<ReviewJob>> {
    let root = workspace_root.as_ref();
    let store = IntentStore::open(root)?;
    store.record_commit_event(sha, branch, subject)?;

    let (config, _) = load_review_config(root)?;
    if !config.auto_enqueue_on_commit {
        return Ok(None);
    }

    let tasks = store.list_tasks(Default::default())?;
    let active_task = tasks
        .into_iter()
        .find(|t| branch.is_some_and(|b| t.branch.as_deref() == Some(b)));

    let task_id = active_task.as_ref().map(|t| t.id.clone());
    let review_type = if config.panel_agents.len() > 1 {
        "panel".to_string()
    } else {
        "standard".to_string()
    };
    let panel_models: Vec<String> = config
        .panel_agents
        .iter()
        .map(|a| a.model.clone().unwrap_or_else(|| a.name.clone()))
        .collect();

    let job = store.enqueue_review_job(EnqueueReviewJobInput {
        task_id: task_id.clone(),
        commit_sha: Some(sha.to_string()),
        base_ref: None,
        review_type,
        panel_models,
        agent_backend: config.panel_agents.first().map(|a| a.name.clone()),
        prompt_hash: None,
    })?;

    store.supersede_pending_reviews(task_id.as_deref(), Some(&job.id))?;
    Ok(Some(job))
}

/// Executes a pending (or new) review job across configured CLI agent runners and ingests the synthesized result.
pub fn run_review_job(
    workspace_root: impl AsRef<Path>,
    job_id: Option<&str>,
    task_id: Option<&str>,
    backend_override: Option<&str>,
    include_workdir: bool,
) -> Result<WorkerRunResult> {
    let root = workspace_root.as_ref();
    let store = IntentStore::open(root)?;
    let (config, _) = load_review_config(root)?;

    let job = match job_id {
        Some(id) => store.get_review_job(id)?,
        None => {
            if let Some(pending) = store
                .list_review_jobs(task_id, Some(ReviewJobStatus::Pending))?
                .into_iter()
                .next()
            {
                pending
            } else {
                let resolved_task = store.resolve_active_task(task_id)?;
                let tid = task_id
                    .map(str::to_string)
                    .or_else(|| resolved_task.map(|t| t.id));
                let target_root = resolve_task_root(root, tid.as_deref());
                let sha = if include_workdir {
                    None
                } else {
                    try_head_sha(&target_root)?
                };
                store.enqueue_review_job(EnqueueReviewJobInput {
                    task_id: tid,
                    commit_sha: sha,
                    base_ref: None,
                    review_type: if config.panel_agents.len() > 1 {
                        "panel".to_string()
                    } else {
                        "standard".to_string()
                    },
                    panel_models: config
                        .panel_agents
                        .iter()
                        .map(|a| a.model.clone().unwrap_or_else(|| a.name.clone()))
                        .collect(),
                    agent_backend: backend_override
                        .map(str::to_string)
                        .or_else(|| config.panel_agents.first().map(|a| a.name.clone())),
                    prompt_hash: None,
                })?
            }
        }
    };

    let backends = select_backends(&config.panel_agents, backend_override)?;
    let backend_label = backends
        .iter()
        .map(|b| b.name.as_str())
        .collect::<Vec<_>>()
        .join("+");
    store.mark_review_job_running(&job.id, Some(&backend_label))?;

    let started = Instant::now();
    let packet = match build_review_packet(
        root,
        ReviewPackOptions {
            task_id: job.task_id.clone().or_else(|| task_id.map(str::to_string)),
            commit_sha: job.commit_sha.clone(),
            base_ref: job.base_ref.clone(),
            review_type: Some(job.review_type.clone()),
            include_workdir,
            max_bytes: None,
        },
    ) {
        Ok(p) => p,
        Err(e) => {
            let _ = store.fail_review_job(&job.id, &e.to_string(), None);
            return Err(e);
        }
    };

    let target_root = resolve_task_root(root, packet.task_id.as_deref());
    let mut panel_outputs = Vec::with_capacity(backends.len());

    for spec in &backends {
        match invoke_agent_cli(spec, &target_root, &packet.prompt) {
            Ok(out) => panel_outputs.push(out),
            Err(e) => {
                let dur = started.elapsed().as_millis() as i64;
                let _ = store.fail_review_job(&job.id, &e.to_string(), Some(dur));
                return Err(e);
            }
        }
    }

    let duration_ms = started.elapsed().as_millis() as i64;
    let ingest = match ingest_review_output(
        root,
        IngestReviewInput {
            job_id: Some(job.id.clone()),
            task_id: packet.task_id,
            commit_sha: packet.commit_sha,
            base_ref: Some(packet.base_ref),
            review_type: Some(packet.review_type),
            agent_backend: Some(backend_label),
            prompt_hash: Some(packet.prompt_hash),
            duration_ms: Some(duration_ms),
            panel_outputs,
        },
    ) {
        Ok(rep) => rep,
        Err(e) => {
            let _ = store.fail_review_job(&job.id, &e.to_string(), Some(duration_ms));
            return Err(e);
        }
    };

    Ok(WorkerRunResult {
        job: ingest.job.clone(),
        ingest,
    })
}

/// Runs a closed-loop branch refinement cycle inside a task worktree:
/// compact -> verify -> review -> invoke fixer command (if needed) -> repeat.
pub fn refine_task(
    workspace_root: impl AsRef<Path>,
    task_id: &str,
    max_iters: usize,
    fixer_cmd: &[String],
    reviewer_backend: Option<&str>,
) -> Result<RefineReport> {
    let root = workspace_root.as_ref();
    let store = IntentStore::open(root)?;
    let _task = store.get_task(task_id)?;
    let target_root = resolve_task_root(root, Some(task_id));

    let iterations_cap = max_iters.clamp(1, 10);
    let mut history = Vec::new();
    let mut final_verdict = None;

    for iter in 1..=iterations_cap {
        let comp = compact_findings(root, Some(task_id), false)?;
        history.push(format!(
            "iter {iter}: compact checked={}, resolved={}, reanchored={}",
            comp.checked, comp.resolved, comp.reanchored
        ));

        let verify = verify_run(
            root,
            VerifyOptions {
                task_id: Some(task_id.to_string()),
                package: None,
                lang: None,
                base_ref: None,
                scan_all_tests: false,
            },
        )?;
        history.push(format!(
            "iter {iter}: verify clean_stamp={}",
            verify.clean_stamp
        ));

        let run_res = run_review_job(root, None, Some(task_id), reviewer_backend, true)?;
        final_verdict = run_res.job.verdict;
        let open = store.list_findings(Some(task_id), true)?;
        history.push(format!(
            "iter {iter}: review verdict={:?}, open_findings={}",
            final_verdict,
            open.len()
        ));

        if verify.clean_stamp && open.is_empty() {
            return Ok(RefineReport {
                task_id: task_id.to_string(),
                iterations: iter,
                clean: true,
                final_verdict,
                remaining_open_findings: 0,
                history,
            });
        }

        if iter == iterations_cap || fixer_cmd.is_empty() {
            return Ok(RefineReport {
                task_id: task_id.to_string(),
                iterations: iter,
                clean: false,
                final_verdict,
                remaining_open_findings: open.len(),
                history,
            });
        }

        let fixer_payload = serde_json::to_string_pretty(&serde_json::json!({
            "task_id": task_id,
            "verify_clean": verify.clean_stamp,
            "diagnostics": verify.checks.diagnostics,
            "open_findings": open,
        }))?;
        invoke_fixer_cli(fixer_cmd, &target_root, task_id, &fixer_payload)?;
        if anvil_git::get_lease(root, task_id).is_ok() {
            audit_worktree_leases(root, task_id)?;
        }
        history.push(format!(
            "iter {iter}: fixer completed and passed lease audit"
        ));
    }

    let remaining = store.list_findings(Some(task_id), true)?.len();
    Ok(RefineReport {
        task_id: task_id.to_string(),
        iterations: iterations_cap,
        clean: false,
        final_verdict,
        remaining_open_findings: remaining,
        history,
    })
}

fn select_backends(
    configured: &[AgentBackendSpec],
    override_spec: Option<&str>,
) -> Result<Vec<AgentBackendSpec>> {
    if let Some(raw) = override_spec {
        let trimmed = raw.trim();
        if let Some(found) = configured.iter().find(|b| b.name == trimmed) {
            return Ok(vec![found.clone()]);
        }
        if let Some(builtin) = builtin_backend_preset(trimmed) {
            return Ok(vec![builtin]);
        }
        return Err(ReviewError::InvalidInput(format!(
            "unknown reviewer backend '{trimmed}'; configure it in REVIEW.md frontmatter `panel_agents`"
        )));
    }
    if configured.is_empty() {
        return Err(ReviewError::InvalidInput(
            "no `panel_agents` configured in REVIEW.md (use `anvil review pack` + `anvil review ingest` in Antigravity, or pass `--backend`)".to_string(),
        ));
    }
    Ok(configured.to_vec())
}

fn builtin_backend_preset(name: &str) -> Option<AgentBackendSpec> {
    match name {
        "claude" => Some(AgentBackendSpec {
            name: "claude".to_string(),
            command: "claude".to_string(),
            args: vec![
                "-p".to_string(),
                "--output-format".to_string(),
                "text".to_string(),
            ],
            model: Some("claude".to_string()),
            timeout_secs: Some(180),
        }),
        "gemini" => Some(AgentBackendSpec {
            name: "gemini".to_string(),
            command: "gemini".to_string(),
            args: vec!["-p".to_string(), "-".to_string()],
            model: Some("gemini".to_string()),
            timeout_secs: Some(180),
        }),
        "codex" => Some(AgentBackendSpec {
            name: "codex".to_string(),
            command: "codex".to_string(),
            args: vec![
                "exec".to_string(),
                "--sandbox".to_string(),
                "read-only".to_string(),
                "-".to_string(),
            ],
            model: Some("codex".to_string()),
            timeout_secs: Some(180),
        }),
        _ => None,
    }
}

fn invoke_agent_cli(spec: &AgentBackendSpec, cwd: &Path, prompt: &str) -> Result<String> {
    use std::io::Read;

    if spec.command.trim().is_empty() {
        return Err(ReviewError::WorkerFailed(format!(
            "backend '{}' has empty command",
            spec.name
        )));
    }
    let mut child = Command::new(&spec.command)
        .args(&spec.args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            ReviewError::WorkerFailed(format!("failed spawning '{}': {e}", spec.command))
        })?;

    let mut stdin = child.stdin.take();
    let mut stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| ReviewError::WorkerFailed("missing child stdout".to_string()))?;
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| ReviewError::WorkerFailed("missing child stderr".to_string()))?;

    let timeout = Duration::from_secs(spec.timeout_secs.unwrap_or(180).clamp(5, 900));
    let deadline = Instant::now() + timeout;

    let (status, stdout_bytes, stderr_bytes) = std::thread::scope(|s| -> Result<_> {
        let out_handle = s.spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout_pipe.read_to_end(&mut buf);
            buf
        });
        let err_handle = s.spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr_pipe.read_to_end(&mut buf);
            buf
        });

        if let Some(mut sin) = stdin.take() {
            sin.write_all(prompt.as_bytes())?;
            drop(sin);
        }

        let status = loop {
            if let Some(st) = child
                .try_wait()
                .map_err(|e| ReviewError::WorkerFailed(e.to_string()))?
            {
                break st;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ReviewError::WorkerFailed(format!(
                    "reviewer backend '{}' timed out after {}s",
                    spec.name,
                    timeout.as_secs()
                )));
            }
            std::thread::sleep(Duration::from_millis(25));
        };

        let ob = out_handle.join().unwrap_or_default();
        let eb = err_handle.join().unwrap_or_default();
        Ok((status, ob, eb))
    })?;

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        return Err(ReviewError::WorkerFailed(format!(
            "backend '{}' exited with {:?}: {}",
            spec.name,
            status.code(),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
}

fn invoke_fixer_cli(cmd: &[String], cwd: &Path, task_id: &str, payload: &str) -> Result<()> {
    if cmd.is_empty() || cmd[0].trim().is_empty() {
        return Err(ReviewError::InvalidInput("empty fixer command".to_string()));
    }
    let mut child = Command::new(&cmd[0])
        .args(&cmd[1..])
        .current_dir(cwd)
        .env("ANVIL_TASK_ID", task_id)
        .env("ANVIL_WORKTREE", cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(payload.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(ReviewError::WorkerFailed(format!(
            "fixer command `{}` failed: {}",
            cmd[0],
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}
