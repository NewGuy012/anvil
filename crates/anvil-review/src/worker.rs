use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anvil_git::{audit_worktree_leases, resolve_task_root, try_head_sha};
use anvil_intent::{
    AttentionState, EnqueueReviewJobInput, IntentStore, ReviewJob, ReviewJobStatus, ReviewVerdict,
};
use anvil_verify::{VerifyOptions, verify_run};
use serde::{Deserialize, Serialize};

use crate::compact::compact_findings;
use crate::config::{AgentBackendSpec, load_review_config, load_worker_config};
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
    #[serde(default)]
    pub circuit_breaker_tripped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breaker_reason: Option<String>,
}

fn review_job_defaults(
    panel_agents: &[AgentBackendSpec],
    backend_override: Option<&str>,
) -> (String, Vec<String>, Option<String>) {
    let review_type = if panel_agents.len() > 1 {
        "panel".to_string()
    } else {
        "standard".to_string()
    };
    let panel_models = panel_agents
        .iter()
        .map(|a| a.model.clone().unwrap_or_else(|| a.name.clone()))
        .collect();
    let backend = backend_override
        .map(str::to_string)
        .or_else(|| panel_agents.first().map(|a| a.name.clone()));
    (review_type, panel_models, backend)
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
    let worker_cfg = load_worker_config(root)?;

    let tasks = store.list_tasks(Default::default())?;
    let active_task = tasks
        .into_iter()
        .find(|t| branch.is_some_and(|b| t.branch.as_deref() == Some(b)));

    let task_id = active_task.as_ref().map(|t| t.id.clone());
    let (review_type, panel_models, agent_backend) =
        review_job_defaults(&worker_cfg.panel_agents, None);

    let job = store.enqueue_review_job(EnqueueReviewJobInput {
        task_id: task_id.clone(),
        commit_sha: Some(sha.to_string()),
        base_ref: None,
        review_type,
        panel_models,
        agent_backend,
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
    let worker_cfg = load_worker_config(root)?;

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
                let (review_type, panel_models, agent_backend) =
                    review_job_defaults(&worker_cfg.panel_agents, backend_override);
                store.enqueue_review_job(EnqueueReviewJobInput {
                    task_id: tid,
                    commit_sha: sha,
                    base_ref: None,
                    review_type,
                    panel_models,
                    agent_backend,
                    prompt_hash: None,
                })?
            }
        }
    };

    let backends = select_backends(&worker_cfg.panel_agents, backend_override)?;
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

    #[derive(PartialEq, Eq)]
    struct RefineFailureSig {
        verify_clean: bool,
        blocker: Option<(String, String)>,
        tests_failed: i64,
        failing_tests: Vec<String>,
        findings: Vec<(String, String)>,
    }

    let iterations_cap = max_iters.clamp(1, 10);
    let mut history = Vec::new();
    let mut final_verdict = None;
    let mut prev_failure_sig: Option<RefineFailureSig> = None;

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
                ..Default::default()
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
                circuit_breaker_tripped: false,
                breaker_reason: None,
            });
        }

        let mut finding_sig: Vec<(String, String)> = open
            .iter()
            .map(|f| (f.file.clone(), f.mechanism.clone()))
            .collect();
        finding_sig.sort();
        let mut failing_tests = verify.checks.failing_tests.clone();
        failing_tests.sort();
        let failure_sig = RefineFailureSig {
            verify_clean: verify.clean_stamp,
            blocker: verify
                .blocker
                .as_ref()
                .map(|b| (b.condition.clone(), b.evidence.clone())),
            tests_failed: verify.checks.tests_failed,
            failing_tests,
            findings: finding_sig,
        };
        if prev_failure_sig.as_ref() == Some(&failure_sig) {
            let reason = format!(
                "Circuit breaker tripped at iteration {iter}: identical failure signature repeated without progress ({} open finding(s), verify_clean={}). Attack the premise before retrying.",
                open.len(),
                verify.clean_stamp
            );
            history.push(format!("iter {iter}: {reason}"));
            let _ = store.handoff_task(
                task_id,
                &reason,
                AttentionState::NeedsHuman,
                Some(reason.clone()),
            );
            return Ok(RefineReport {
                task_id: task_id.to_string(),
                iterations: iter,
                clean: false,
                final_verdict,
                remaining_open_findings: open.len(),
                history,
                circuit_breaker_tripped: true,
                breaker_reason: Some(reason),
            });
        }
        prev_failure_sig = Some(failure_sig);

        if iter == iterations_cap || fixer_cmd.is_empty() {
            return Ok(RefineReport {
                task_id: task_id.to_string(),
                iterations: iter,
                clean: false,
                final_verdict,
                remaining_open_findings: open.len(),
                history,
                circuit_breaker_tripped: false,
                breaker_reason: None,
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
        circuit_breaker_tripped: false,
        breaker_reason: None,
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
            "unknown reviewer backend '{trimmed}'; configure it in `.anvil/worker.json` `panel_agents`"
        )));
    }
    if configured.is_empty() {
        return Err(ReviewError::InvalidInput(
            "no `panel_agents` configured in `.anvil/worker.json` (use `anvil review pack` + `anvil review ingest` in Antigravity, or pass `--backend`)".to_string(),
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
    let timeout = Duration::from_secs(spec.timeout_secs.unwrap_or(180).clamp(5, 900));
    run_process_with_stdin_timeout(
        &spec.name,
        &spec.command,
        &spec.args,
        cwd,
        &[],
        prompt,
        timeout,
    )
}

fn invoke_fixer_cli(cmd: &[String], cwd: &Path, task_id: &str, payload: &str) -> Result<()> {
    if cmd.is_empty() || cmd[0].trim().is_empty() {
        return Err(ReviewError::InvalidInput("empty fixer command".to_string()));
    }
    let timeout = Duration::from_secs(600);
    run_process_with_stdin_timeout(
        &cmd[0],
        &cmd[0],
        &cmd[1..],
        cwd,
        &[
            ("ANVIL_TASK_ID", task_id),
            ("ANVIL_WORKTREE", &cwd.display().to_string()),
        ],
        payload,
        timeout,
    )?;
    Ok(())
}

fn run_process_with_stdin_timeout(
    label: &str,
    command: &str,
    args: &[String],
    cwd: &Path,
    envs: &[(&str, &str)],
    stdin_payload: &str,
    timeout: Duration,
) -> Result<String> {
    use std::io::Read;

    if command.trim().is_empty() {
        return Err(ReviewError::WorkerFailed(format!(
            "worker '{label}' has empty command"
        )));
    }
    let mut cmd = Command::new(command);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| ReviewError::WorkerFailed(format!("failed spawning '{command}': {e}")))?;

    let mut stdin_pipe = child
        .stdin
        .take()
        .ok_or_else(|| ReviewError::WorkerFailed("missing child stdin".to_string()))?;
    let mut stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| ReviewError::WorkerFailed("missing child stdout".to_string()))?;
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| ReviewError::WorkerFailed("missing child stderr".to_string()))?;

    let deadline = Instant::now() + timeout;
    let payload_bytes = stdin_payload.as_bytes().to_vec();

    let in_handle = std::thread::spawn(move || -> std::io::Result<()> {
        let res = stdin_pipe.write_all(&payload_bytes);
        drop(stdin_pipe);
        match res {
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
            other => other,
        }
    });
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ReviewError::WorkerFailed(e.to_string()));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ReviewError::WorkerFailed(format!(
                "worker '{label}' timed out after {}s",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(25));
    };

    if let Ok(Err(e)) = in_handle.join() {
        return Err(ReviewError::Io(e));
    }
    let stdout_bytes = out_handle.join().unwrap_or_default();
    let stderr_bytes = err_handle.join().unwrap_or_default();

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        return Err(ReviewError::WorkerFailed(format!(
            "worker '{label}' exited with {:?}: {}",
            status.code(),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
}
