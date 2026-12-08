use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, Instant};

use anvil_git::{audit_worktree_leases, resolve_task_root, try_head_sha};
use anvil_intent::{
    AttentionState, DEFAULT_MAX_OUTPUT_BYTES, EnqueueReviewJobInput, IntentStore, ProcessRequest,
    ReviewJob, ReviewJobStatus, ReviewVerdict, builtin_agent_preset, run_command_bounded,
};
use anvil_verify::{VerifyOptions, verify_run};
use serde::{Deserialize, Serialize};

use crate::compact::compact_findings;
use crate::config::{AgentBackendSpec, load_review_config, load_worker_config};
use crate::error::{Result, ReviewError};
use crate::ingest::{IngestReviewInput, ReviewIngestReport, ingest_review_output};
use crate::packet::{ReviewPackOptions, ReviewPacket, build_review_packet};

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

/// Options for triggering a headless or panel AI code review job.
#[derive(Debug, Clone, Default)]
pub struct RunReviewOptions {
    pub job_id: Option<String>,
    pub task_id: Option<String>,
    pub backend_override: Option<String>,
    pub review_type: Option<String>,
    pub include_workdir: bool,
}

/// Enqueued review job paired with its packed AST-aware Antigravity review prompt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedReviewPacket {
    pub job: ReviewJob,
    pub packet: ReviewPacket,
}

fn enqueue_task_review_job(
    store: &IntentStore,
    root: &Path,
    include_workdir: bool,
    mut input: EnqueueReviewJobInput,
) -> Result<ReviewJob> {
    let resolved_task = store.resolve_active_task(input.task_id.as_deref())?;
    let tid = input.task_id.take().or_else(|| resolved_task.map(|t| t.id));
    let target_root = resolve_task_root(root, tid.as_deref());
    let sha = if include_workdir {
        None
    } else {
        try_head_sha(&target_root)?
    };
    input.task_id = tid.clone();
    input.commit_sha = sha;
    let job = store.enqueue_review_job(input)?;
    store.supersede_pending_reviews(tid.as_deref(), Some(&job.id))?;
    Ok(job)
}

/// Enqueues a pending `ReviewJob` for Antigravity and builds the corresponding AST-enriched review prompt.
pub fn enqueue_and_pack_review(
    workspace_root: impl AsRef<Path>,
    task_id: Option<&str>,
    review_type: Option<&str>,
    include_workdir: bool,
) -> Result<QueuedReviewPacket> {
    let root = workspace_root.as_ref();
    let packet = build_review_packet(
        root,
        ReviewPackOptions {
            task_id: task_id.map(str::to_string),
            commit_sha: None,
            base_ref: None,
            review_type: review_type.map(str::to_string),
            include_workdir,
            max_bytes: None,
        },
    )?;
    let store = IntentStore::open(root)?;
    let job = enqueue_task_review_job(
        &store,
        root,
        include_workdir,
        EnqueueReviewJobInput {
            task_id: packet
                .task_id
                .clone()
                .or_else(|| task_id.map(str::to_string)),
            commit_sha: None,
            base_ref: None,
            review_type: packet.review_type.clone(),
            panel_models: vec!["antigravity".to_string()],
            agent_backend: Some("antigravity".to_string()),
            prompt_hash: Some(packet.prompt_hash.clone()),
        },
    )?;
    Ok(QueuedReviewPacket { job, packet })
}

/// Executes a pending (or new) review job across configured CLI agent runners and ingests the synthesized result.
pub fn run_review_job(
    workspace_root: impl AsRef<Path>,
    job_id: Option<&str>,
    task_id: Option<&str>,
    backend_override: Option<&str>,
    include_workdir: bool,
) -> Result<WorkerRunResult> {
    run_review_job_with_options(
        workspace_root,
        RunReviewOptions {
            job_id: job_id.map(str::to_string),
            task_id: task_id.map(str::to_string),
            backend_override: backend_override.map(str::to_string),
            review_type: None,
            include_workdir,
        },
    )
}

/// Executes a review job with explicit review type and runner options.
pub fn run_review_job_with_options(
    workspace_root: impl AsRef<Path>,
    opts: RunReviewOptions,
) -> Result<WorkerRunResult> {
    let root = workspace_root.as_ref();
    let store = IntentStore::open(root)?;
    let worker_cfg = load_worker_config(root)?;
    let task_id = opts.task_id.as_deref();
    let backend_override = opts.backend_override.as_deref();
    let include_workdir = opts.include_workdir;

    let job = match opts.job_id.as_deref() {
        Some(id) => store.get_review_job(id)?,
        None => {
            if opts.review_type.is_none()
                && let Some(pending) = store
                    .list_review_jobs(task_id, Some(ReviewJobStatus::Pending))?
                    .into_iter()
                    .next()
            {
                pending
            } else {
                let (default_type, panel_models, agent_backend) =
                    review_job_defaults(&worker_cfg.panel_agents, backend_override);
                let review_type = opts
                    .review_type
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(default_type);
                enqueue_task_review_job(
                    &store,
                    root,
                    include_workdir,
                    EnqueueReviewJobInput {
                        task_id: task_id.map(str::to_string),
                        commit_sha: None,
                        base_ref: None,
                        review_type,
                        panel_models,
                        agent_backend,
                        prompt_hash: None,
                    },
                )?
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
        if let Some(builtin) = builtin_agent_preset(trimmed) {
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

fn invoke_agent_cli(spec: &AgentBackendSpec, cwd: &Path, prompt: &str) -> Result<String> {
    let timeout = Duration::from_secs(spec.timeout_secs.unwrap_or(180).clamp(5, 900));
    run_worker_command(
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
    let cwd_display = cwd.display().to_string();
    let timeout = Duration::from_secs(600);
    run_worker_command(
        &cmd[0],
        &cmd[0],
        &cmd[1..],
        cwd,
        &[
            ("ANVIL_TASK_ID", OsStr::new(task_id)),
            ("ANVIL_WORKTREE", OsStr::new(&cwd_display)),
        ],
        payload,
        timeout,
    )?;
    Ok(())
}

fn run_worker_command(
    label: &str,
    program: &str,
    args: &[String],
    cwd: &Path,
    envs: &[(&str, &OsStr)],
    stdin_payload: &str,
    timeout: Duration,
) -> Result<String> {
    if program.trim().is_empty() {
        return Err(ReviewError::WorkerFailed(format!(
            "worker '{label}' has empty command"
        )));
    }
    let out = run_command_bounded(ProcessRequest {
        program,
        args,
        cwd,
        envs,
        stdin: Some(stdin_payload.as_bytes()),
        timeout,
        max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
    })
    .map_err(|e| ReviewError::WorkerFailed(format!("failed spawning '{program}': {e}")))?;

    if out.timed_out {
        return Err(ReviewError::WorkerFailed(format!(
            "worker '{label}' timed out after {}s",
            timeout.as_secs()
        )));
    }
    if !out.success {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(ReviewError::WorkerFailed(format!(
            "worker '{label}' exited with {:?}: {}",
            out.exit_code,
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
