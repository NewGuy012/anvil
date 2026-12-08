use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anvil_cli::{
    hook::{explain_pre_tool_use, run_pre_tool_use_hook, run_stop_hook},
    plugin::{plugin_install, plugin_status, plugin_uninstall},
    read_stdin_bounded,
    statusline::render_statusline,
};
use anvil_ctx::{PackOptions, ctx_fence, ctx_pack};
use anvil_git::{
    GuardExecOutcome, OVERRIDE_ENV_VAR, audit_worktree_leases, check_path_lease, execute_git_guard,
    git_health_metrics, hooks_install, hooks_uninstall, issue_override_token, resolve_task_root,
    worktree_close, worktree_exec, worktree_list, worktree_open, worktree_prune,
};
use anvil_intent::{
    AnvilStats, AttentionState, CreateLearningInput, CreateTaskInput, FindingCategory,
    FindingConfidence, FindingSeverity, FindingStatus, IntentStore, ListTasksFilter,
    OpenFindingInput, RepoPolicy, ReviewJobStatus, TaskMode, TaskStatus, TaskTier, UpdateTaskInput,
    VerifyProfile, load_repo_policy, merge_feature_paths, validate_safe_token, validate_task_id,
};
use anvil_mcp::{AnvilMcpServer, McpAccessMode};
use anvil_review::{
    DoctorOptions, DoctorReport, FindingFilter, IngestReviewInput, InitOptions, ReviewPackOptions,
    apply_finding_patch, build_review_packet, compact_findings, doctor_check_with_options,
    enqueue_commit_review, filter_and_sort_findings, finding_comment, finding_comment_list,
    finding_list, finding_open, finding_resolve, format_finding_detail_text, format_findings_text,
    format_review_job_text, format_review_jobs_text, generate_insights, ingest_review_output,
    init_workspace_with_options, load_finding_detail, load_worker_config,
    pr_bundle_with_walkthrough, refine_task, run_review_job, task_close,
};
use anvil_verify::{FastLintReport, VerifyOptions, lint_diff_fast, verify_run, verify_status};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "anvil",
    version,
    about = "Anvil CLI & local stdio MCP server for Google Antigravity"
)]
struct Cli {
    /// Workspace root directory.
    #[arg(long, global = true, default_value = ".")]
    workspace: PathBuf,

    /// Subcommand to execute (defaults to launching the interactive TUI).
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the stdio Model Context Protocol (MCP) server.
    Mcp {
        /// Physically omit mutating tools from the MCP tool list.
        #[arg(long)]
        read_only: bool,
        /// Expose read-only workspace inspection plus review ledger recording tools.
        #[arg(long, conflicts_with = "read_only")]
        reviewer: bool,
    },

    /// Manage local tasks and Task-Scale Router cards (.anvil/state.db + events.jsonl).
    Intent {
        #[command(subcommand)]
        action: IntentCmd,
    },

    /// Manage isolated Git worktrees and owned_paths leases.
    Worktree {
        #[command(subcommand)]
        action: WorktreeCmd,
    },

    /// Guard Git commands against destructive operations (reset, stash, clean, amend, force-push).
    GitGuard {
        /// Git arguments to validate and forward to `git`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        git_args: Vec<String>,
    },

    /// Issue a short-lived human override token for `anvil git-guard`.
    GitOverride {
        #[arg(long, default_value_t = 120)]
        ttl_secs: u64,
    },

    /// Pack Tree-sitter AST symbol maps and fence untrusted external data.
    Ctx {
        #[command(subcommand)]
        action: CtxCmd,
    },

    /// Run HEAD-stamped verification checks (Rust Cargo, Python uv/ty/ruff, TypeScript bun).
    Verify {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        package: Option<String>,
        /// Language toolchain override (`rust`, `python`, `typescript`); auto-detected if omitted.
        #[arg(long)]
        lang: Option<String>,
        #[arg(long)]
        base_ref: Option<String>,
        /// Verification profile (`quick`, `standard`, `release`).
        #[arg(long, default_value_t = VerifyProfile::Standard)]
        profile: VerifyProfile,
        /// Record passing benchmark values as updated baselines.
        #[arg(long)]
        update_baselines: bool,
        #[arg(long)]
        scan_all_tests: bool,
        #[arg(long)]
        scan_all_policy: bool,
        /// Inspect persisted stamp validity without re-running checks.
        #[arg(long)]
        status_only: bool,
        /// Run fast single-pass diff policy and AST anti-tautology lints without toolchains or .anvil/ writes.
        #[arg(
            long,
            conflicts_with_all = [
                "status_only",
                "package",
                "lang",
                "update_baselines",
                "scan_all_tests",
                "scan_all_policy",
            ]
        )]
        fast: bool,
    },

    /// Manage SARIF-lite adversarial review findings.
    Finding {
        #[command(subcommand)]
        action: FindingCmd,
    },

    /// AST-enriched AI code review queue, synthesis, compaction, insights, and refine loop.
    Review {
        #[command(subcommand)]
        action: ReviewCmd,
    },

    /// Manage persistent reviewer learnings (false-positive suppressions & conventions).
    Learning {
        #[command(subcommand)]
        action: LearningCmd,
    },

    /// Build a transcript-free 3-section (Outcome, Verification, Risk) PR summary.
    PrBundle {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        with_walkthrough: bool,
        #[arg(long)]
        json: bool,
    },

    /// Audit Antigravity config contracts and repository hygiene.
    Doctor {
        #[arg(long)]
        json: bool,
        /// Run deep gardening audit (policy scan, feature coverage, unwired verify_steps, stale worktrees).
        #[arg(long)]
        garden: bool,
    },

    /// Consume Antigravity session JSON on stdin and render the cockpit HUD line.
    Statusline {
        #[arg(long)]
        task: Option<String>,
    },

    /// Display per-task verification counts and findings-resolved metrics from .anvil/state.db.
    Stats {
        #[arg(long)]
        json: bool,
    },

    /// Launch the interactive central human supervision command center (TUI).
    #[command(visible_alias = "tui")]
    Ui,

    /// Initialize anvil.json, .gitignore, Git hooks (add --scaffold-agents for .agents/ files), and run doctor checks.
    Init {
        #[arg(long)]
        force: bool,
        /// Skip automatic Git hook installation (pre-commit and post-commit).
        #[arg(long)]
        no_hooks: bool,
        /// Also install the optional pre-push branch verification hook.
        #[arg(long)]
        pre_push: bool,
        /// Also scaffold legacy per-repo AGENTS.md, CLAUDE.md, .agents/rules, skills, and mcp_config.json.
        #[arg(long)]
        scaffold_agents: bool,
        #[arg(long)]
        json: bool,
    },

    /// Manage non-destructive Git hooks (pre-commit lease audit, post-commit log, optional pre-push).
    Hooks {
        #[command(subcommand)]
        action: HooksCmd,
    },

    /// Manage the global Antigravity plugin (~/.gemini/config/plugins/anvil).
    Plugin {
        #[command(subcommand)]
        action: PluginCmd,
    },

    /// Antigravity lifecycle hook handlers (consumes camelCase JSON on stdin, emits JSON on stdout).
    Hook {
        #[command(subcommand)]
        action: HookCmd,
    },
}

#[derive(Debug, Subcommand)]
enum PluginCmd {
    /// Install or refresh the global Antigravity plugin (hooks + 3 lean skills; zero MCP by default).
    Install {
        /// Override plugin install directory (defaults to ~/.gemini/config/plugins/anvil).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Override path to the anvil binary embedded in hooks.json.
        #[arg(long)]
        anvil_bin: Option<PathBuf>,
        /// Also include mcp_config.json for opt-in supervision/multi-agent MCP tools.
        #[arg(long)]
        with_mcp: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show global Antigravity plugin installation status.
    Status {
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Safely uninstall the global Antigravity plugin directory.
    Uninstall {
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum HookCmd {
    /// Handle Antigravity PreToolUse events (destructive Git guard & anvil.json write/lease guard).
    PreToolUse,
    /// Handle Antigravity Stop events (fast <200ms policy/AST check or opt-in verify gate).
    Stop,
    /// Dry-run PreToolUse guardrails for a shell command or file path without piping stdin JSON.
    #[command(group(clap::ArgGroup::new("target").required(true).multiple(false)))]
    Explain {
        /// Shell command to inspect with Anvil Git Guard.
        #[arg(long, group = "target")]
        cmd: Option<String>,
        /// File path to inspect with Anvil Lease, Governance, Markdown, and Path guards.
        #[arg(long, group = "target")]
        path: Option<PathBuf>,
        /// Output machine-readable JSON instead of a one-line summary.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum HooksCmd {
    Install {
        #[arg(long)]
        pre_push: bool,
    },
    Uninstall,
}

#[derive(Debug, Subcommand)]
enum IntentCmd {
    Create {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long)]
        tier: Option<TaskTier>,
        #[arg(long)]
        mode: Option<TaskMode>,
        #[arg(long = "criteria")]
        acceptance_criteria: Vec<String>,
        #[arg(long = "own")]
        owned_paths: Vec<String>,
    },
    List {
        #[arg(long)]
        status: Option<TaskStatus>,
        #[arg(long)]
        tier: Option<TaskTier>,
        #[arg(long)]
        mode: Option<TaskMode>,
    },
    Card {
        id: String,
    },
    Update {
        id: String,
        #[arg(long)]
        if_match: Option<i64>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        tier: Option<TaskTier>,
        #[arg(long)]
        mode: Option<TaskMode>,
        #[arg(long)]
        status: Option<TaskStatus>,
    },
    Claim {
        id: String,
        #[arg(long)]
        actor: String,
        #[arg(long, default_value_t = 1800)]
        ttl_secs: u64,
        #[arg(long)]
        if_unowned: bool,
        #[arg(long)]
        force: bool,
    },
    SweepClaims,
    Handoff {
        id: String,
        #[arg(long)]
        note: String,
        #[arg(long, default_value = "needs_human")]
        attention: AttentionState,
        #[arg(long)]
        message: Option<String>,
    },
    Close {
        id: String,
        #[arg(long)]
        evidence: String,
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
enum WorktreeCmd {
    Open {
        task_id: String,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long = "own")]
        owned_paths: Vec<String>,
        #[arg(long)]
        base_ref: Option<String>,
        /// Derive owned_paths from a Feature Map entry in anvil.json (`features.<name>`).
        #[arg(long)]
        feature: Option<String>,
    },
    List,
    Close {
        task_id: String,
        #[arg(long)]
        delete_branch: bool,
    },
    CheckLease {
        task_id: String,
        path: PathBuf,
    },
    Audit {
        task_id: String,
    },
    Exec {
        task_id: String,
        #[arg(long)]
        audit: bool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    Prune {
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
enum CtxCmd {
    Pack {
        #[arg(long = "scope")]
        scope_paths: Vec<String>,
        #[arg(long = "target")]
        target_files: Vec<String>,
        #[arg(long)]
        include_private: bool,
        #[arg(long)]
        max_bytes: Option<usize>,
        /// Scope context packing to a Feature Map entry in anvil.json (`features.<name>`).
        #[arg(long)]
        feature: Option<String>,
    },
    Fence {
        #[arg(long)]
        source: String,
        #[arg(long)]
        label: Option<String>,
        /// Text to fence; reads stdin if omitted.
        #[arg(long)]
        text: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum FindingCmd {
    Open {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        severity: FindingSeverity,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        guideline: Option<String>,
        #[arg(long)]
        file: String,
        #[arg(long)]
        line: Option<u32>,
        #[arg(long)]
        line_end: Option<u32>,
        #[arg(long)]
        category: Option<FindingCategory>,
        #[arg(long)]
        confidence: Option<FindingConfidence>,
        #[arg(long)]
        mechanism: String,
        #[arg(long)]
        repro: Option<String>,
        #[arg(long)]
        patch: Option<String>,
        #[arg(long)]
        model: Option<String>,
    },
    List {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        open_only: bool,
        #[arg(long)]
        status: Option<FindingStatus>,
        #[arg(long)]
        severity: Option<FindingSeverity>,
        #[arg(long)]
        job: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Show {
        id: String,
        #[arg(long)]
        json: bool,
    },
    Resolve {
        id: String,
        #[arg(long, default_value = "resolved")]
        status: FindingStatus,
        #[arg(long)]
        sha: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
    Comment {
        id: String,
        #[arg(long, default_value = "operator")]
        author: String,
        #[arg(long)]
        body: String,
    },
    Comments {
        id: String,
    },
    Compact {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    Apply {
        id: String,
        #[arg(long)]
        keep_open: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ReviewCmd {
    Enqueue {
        #[arg(long)]
        sha: String,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long, default_value = "")]
        subject: String,
        #[arg(long)]
        run: bool,
    },
    Pack {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        commit: Option<String>,
        #[arg(long)]
        base: Option<String>,
        #[arg(long = "type")]
        review_type: Option<String>,
        #[arg(long)]
        workdir: bool,
        #[arg(long)]
        max_bytes: Option<usize>,
        #[arg(long)]
        json: bool,
    },
    Ingest {
        #[arg(long)]
        job: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        commit: Option<String>,
        #[arg(long)]
        base: Option<String>,
        #[arg(long = "type")]
        review_type: Option<String>,
        #[arg(long)]
        backend: Option<String>,
        #[arg(long = "panel-file")]
        panel_files: Vec<PathBuf>,
    },
    Run {
        #[arg(long)]
        job: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        backend: Option<String>,
        #[arg(long)]
        workdir: bool,
    },
    Status {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        status: Option<ReviewJobStatus>,
        #[arg(long)]
        json: bool,
    },
    Show {
        id: String,
        #[arg(long)]
        json: bool,
    },
    Insights {
        #[arg(long, default_value_t = 1)]
        min_occurrences: usize,
        #[arg(long)]
        json: bool,
    },
    Refine {
        task: String,
        #[arg(long, default_value_t = 3)]
        max_iters: usize,
        #[arg(long)]
        backend: Option<String>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        fixer: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
enum LearningCmd {
    List {
        #[arg(long)]
        all: bool,
    },
    Add {
        #[arg(long = "glob", default_value = "**/*")]
        path_glob: String,
        #[arg(long)]
        pattern: String,
        #[arg(long)]
        rationale: String,
        #[arg(long)]
        finding: Option<String>,
    },
    Remove {
        id: String,
    },
}

fn print_json<T: serde::Serialize>(val: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(val)?);
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Error: {err:?}");
            ExitCode::FAILURE
        }
    }
}

fn launch_tui(ws: &std::path::Path) -> Result<()> {
    #[cfg(feature = "tui")]
    {
        anvil_cli::tui::run_tui(ws)?;
        Ok(())
    }
    #[cfg(not(feature = "tui"))]
    {
        let _ = ws;
        anyhow::bail!(
            "anvil was built without the `tui` feature; pass a subcommand (`anvil --help`)"
        )
    }
}

fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    let ws = &cli.workspace;

    let Some(command) = cli.command else {
        launch_tui(ws)?;
        return Ok(ExitCode::SUCCESS);
    };

    match command {
        Commands::Mcp {
            read_only,
            reviewer,
        } => {
            let mode = if read_only {
                McpAccessMode::ReadOnly
            } else if reviewer {
                McpAccessMode::Reviewer
            } else {
                McpAccessMode::ReadWrite
            };
            AnvilMcpServer::with_mode(ws, mode).serve_stdio()?;
        }
        Commands::Intent { action } => match action {
            IntentCmd::Create {
                id,
                title,
                description,
                tier,
                mode,
                acceptance_criteria,
                owned_paths,
            } => {
                let store = IntentStore::open(ws)?;
                let task = store.create_task(CreateTaskInput {
                    id,
                    title,
                    description,
                    tier,
                    mode,
                    acceptance_criteria,
                    owned_paths,
                })?;
                let scale_route = store.get_card(&task.id)?.scale_route;
                print_json(&serde_json::json!({ "task": task, "scale_route": scale_route }))?;
            }
            IntentCmd::List { status, tier, mode } => {
                let tasks = IntentStore::open_readonly(ws)?.list_tasks(ListTasksFilter {
                    status,
                    tier,
                    mode,
                })?;
                print_json(&tasks)?;
            }
            IntentCmd::Card { id } => {
                print!("{}", IntentStore::open_readonly(ws)?.get_card_yaml(&id)?);
            }
            IntentCmd::Update {
                id,
                if_match,
                title,
                description,
                tier,
                mode,
                status,
            } => {
                let updated = IntentStore::open(ws)?.update_task(UpdateTaskInput {
                    id,
                    expected_revision: if_match,
                    title,
                    description,
                    tier,
                    mode,
                    status,
                    ..Default::default()
                })?;
                print_json(&updated)?;
            }
            IntentCmd::Claim {
                id,
                actor,
                ttl_secs,
                if_unowned,
                force,
            } => {
                let task =
                    IntentStore::open(ws)?.claim_task(&id, &actor, ttl_secs, if_unowned, force)?;
                print_json(&task)?;
            }
            IntentCmd::SweepClaims => {
                let swept = IntentStore::open(ws)?.sweep_expired_claims()?;
                print_json(&swept)?;
            }
            IntentCmd::Handoff {
                id,
                note,
                attention,
                message,
            } => {
                let task = IntentStore::open(ws)?.handoff_task(&id, &note, attention, message)?;
                print_json(&task)?;
            }
            IntentCmd::Close {
                id,
                evidence,
                force,
            } => {
                let task = task_close(ws, &id, &evidence, force)?;
                print_json(&task)?;
            }
        },
        Commands::Worktree { action } => match action {
            WorktreeCmd::Open {
                task_id,
                branch,
                owned_paths,
                base_ref,
                feature,
            } => {
                let owned_paths = merge_feature_paths(ws, feature.as_deref(), owned_paths)?;
                let lease = worktree_open(
                    ws,
                    &task_id,
                    branch.as_deref(),
                    owned_paths,
                    base_ref.as_deref(),
                )?;
                print_json(&lease)?;
            }
            WorktreeCmd::List => {
                print_json(&worktree_list(ws)?)?;
            }
            WorktreeCmd::Close {
                task_id,
                delete_branch,
            } => {
                worktree_close(ws, &task_id, delete_branch)?;
                print_json(&serde_json::json!({ "closed": true, "task_id": task_id }))?;
            }
            WorktreeCmd::CheckLease { task_id, path } => {
                let abs = check_path_lease(ws, &task_id, path)?;
                print_json(&serde_json::json!({ "allowed": true, "resolved_path": abs }))?;
            }
            WorktreeCmd::Audit { task_id } => {
                let dirty = audit_worktree_leases(ws, &task_id)?;
                print_json(
                    &serde_json::json!({ "task_id": task_id, "clean": true, "dirty": dirty }),
                )?;
            }
            WorktreeCmd::Exec {
                task_id,
                audit,
                command,
            } => {
                let code = worktree_exec(ws, &task_id, &command, audit)?;
                if code != 0 {
                    return Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)));
                }
            }
            WorktreeCmd::Prune { dry_run } => {
                let pruned = worktree_prune(ws, dry_run)?;
                print_json(&serde_json::json!({ "dry_run": dry_run, "pruned": pruned }))?;
            }
        },
        Commands::GitGuard { git_args } => {
            let token = std::env::var(OVERRIDE_ENV_VAR).ok();
            match execute_git_guard(ws, &git_args, token.as_deref())? {
                GuardExecOutcome::Blocked(report) => {
                    print_json(&report)?;
                    eprintln!(
                        "anvil git-guard blocked `{}`: {}",
                        report.command, report.reason
                    );
                    return Ok(ExitCode::from(2));
                }
                GuardExecOutcome::Executed {
                    exit_code,
                    stdout,
                    stderr,
                    ..
                } => {
                    io::stdout().write_all(&stdout)?;
                    io::stderr().write_all(&stderr)?;
                    if exit_code != 0 {
                        return Ok(ExitCode::from(u8::try_from(exit_code).unwrap_or(1)));
                    }
                }
            }
        }
        Commands::GitOverride { ttl_secs } => {
            let tok = issue_override_token(ws, ttl_secs)?;
            print_json(&tok)?;
            eprintln!(
                "Export in shell: export {OVERRIDE_ENV_VAR}=\"{}\"",
                tok.token
            );
        }
        Commands::Ctx { action } => match action {
            CtxCmd::Pack {
                scope_paths,
                target_files,
                include_private,
                max_bytes,
                feature,
            } => {
                let packed = ctx_pack(
                    ws,
                    PackOptions {
                        scope_paths,
                        target_files,
                        include_private,
                        max_bytes,
                        feature,
                    },
                )?;
                print!("{}", packed.xml);
            }
            CtxCmd::Fence {
                source,
                label,
                text,
            } => {
                let raw = match text {
                    Some(t) => t,
                    None => read_stdin_bounded(8 * 1024 * 1024, "ctx fence")?,
                };
                let fenced = ctx_fence(&source, label.as_deref(), &raw);
                println!("{}", fenced.xml);
            }
        },
        Commands::Verify {
            task,
            package,
            lang,
            base_ref,
            profile,
            update_baselines,
            scan_all_tests,
            scan_all_policy,
            status_only,
            fast,
        } => {
            if fast {
                if let Some(ref tid) = task {
                    validate_task_id(tid)?;
                }
                if let Some(ref base) = base_ref {
                    validate_safe_token("base_ref", base)?;
                }
                let target_root = resolve_task_root(ws, task.as_deref());
                let policy = match load_repo_policy(&target_root)? {
                    Some(p) => p,
                    None if target_root != *ws => load_repo_policy(ws)?.unwrap_or_default(),
                    None => RepoPolicy::default(),
                };
                let report = lint_diff_fast(
                    ws,
                    &target_root,
                    &policy,
                    task.as_deref(),
                    base_ref.as_deref(),
                )?;
                #[derive(serde::Serialize)]
                struct FastVerifyOutput<'a> {
                    clean: bool,
                    #[serde(flatten)]
                    report: &'a FastLintReport,
                }
                let clean = report.is_clean();
                print_json(&FastVerifyOutput {
                    clean,
                    report: &report,
                })?;
                if !clean {
                    return Ok(ExitCode::FAILURE);
                }
            } else {
                let report = if status_only {
                    verify_status(ws, task.as_deref())?
                } else {
                    verify_run(
                        ws,
                        VerifyOptions {
                            task_id: task,
                            package,
                            lang,
                            base_ref,
                            profile,
                            update_baselines,
                            scan_all_tests,
                            scan_all_policy,
                        },
                    )?
                };
                print_json(&report)?;
                if !report.clean_stamp {
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
        Commands::Finding { action } => match action {
            FindingCmd::Open {
                task,
                severity,
                title,
                guideline,
                file,
                line,
                line_end,
                category,
                confidence,
                mechanism,
                repro,
                patch,
                model,
            } => {
                let finding = finding_open(
                    ws,
                    OpenFindingInput {
                        task_id: task,
                        severity,
                        title,
                        guideline_ref: guideline,
                        file,
                        line,
                        line_end,
                        category,
                        confidence,
                        mechanism,
                        repro_cmd: repro,
                        reviewer_model: model,
                        suggested_patch: patch,
                        ..Default::default()
                    },
                )?;
                print_json(&finding)?;
            }
            FindingCmd::List {
                task,
                open_only,
                status,
                severity,
                job,
                json,
            } => {
                let findings = filter_and_sort_findings(
                    finding_list(ws, task.as_deref(), open_only)?,
                    &FindingFilter {
                        status,
                        min_severity: severity,
                        review_job_id: job,
                    },
                );
                if json {
                    print_json(&findings)?;
                } else {
                    print!("{}", format_findings_text(&findings));
                }
            }
            FindingCmd::Show { id, json } => {
                let detail = load_finding_detail(ws, &id)?;
                if json {
                    #[derive(serde::Serialize)]
                    struct JsonDetail<'a> {
                        #[serde(flatten)]
                        finding: &'a anvil_intent::Finding,
                        comments: &'a [anvil_intent::FindingComment],
                        review_summary: Option<&'a str>,
                    }
                    print_json(&JsonDetail {
                        finding: &detail.finding,
                        comments: &detail.comments,
                        review_summary: detail.review_summary.as_deref(),
                    })?;
                } else {
                    print!("{}", format_finding_detail_text(&detail));
                }
            }
            FindingCmd::Resolve {
                id,
                status,
                sha,
                note,
            } => {
                print_json(&finding_resolve(ws, &id, status, sha, note)?)?;
            }
            FindingCmd::Comment { id, author, body } => {
                print_json(&finding_comment(ws, &id, &author, &body)?)?;
            }
            FindingCmd::Comments { id } => {
                print_json(&finding_comment_list(ws, &id)?)?;
            }
            FindingCmd::Compact { task, dry_run } => {
                print_json(&compact_findings(ws, task.as_deref(), dry_run)?)?;
            }
            FindingCmd::Apply { id, keep_open } => {
                print_json(&apply_finding_patch(ws, &id, !keep_open)?)?;
            }
        },
        Commands::Review { action } => match action {
            ReviewCmd::Enqueue {
                sha,
                branch,
                subject,
                run,
            } => {
                let job = enqueue_commit_review(ws, &sha, branch.as_deref(), &subject)?;
                if let Some(ref j) = job {
                    let worker_cfg = load_worker_config(ws)?;
                    if run || (worker_cfg.auto_run_worker && !worker_cfg.panel_agents.is_empty()) {
                        if run {
                            let res = run_review_job(ws, Some(&j.id), None, None, false)?;
                            print_json(&res)?;
                            return Ok(ExitCode::SUCCESS);
                        }
                        if let Ok(exe) = std::env::current_exe() {
                            let _ = std::process::Command::new(exe)
                                .arg("--workspace")
                                .arg(ws)
                                .args(["review", "run", "--job", &j.id])
                                .stdin(std::process::Stdio::null())
                                .stdout(std::process::Stdio::null())
                                .stderr(std::process::Stdio::null())
                                .spawn();
                        }
                    }
                }
                print_json(&job)?;
            }
            ReviewCmd::Pack {
                task,
                commit,
                base,
                review_type,
                workdir,
                max_bytes,
                json,
            } => {
                let packet = build_review_packet(
                    ws,
                    ReviewPackOptions {
                        task_id: task,
                        commit_sha: commit,
                        base_ref: base,
                        review_type,
                        include_workdir: workdir,
                        max_bytes,
                    },
                )?;
                if json {
                    print_json(&packet)?;
                } else {
                    println!("{}", packet.prompt);
                }
            }
            ReviewCmd::Ingest {
                job,
                task,
                commit,
                base,
                review_type,
                backend,
                panel_files,
            } => {
                let mut outputs = Vec::new();
                if panel_files.is_empty() {
                    outputs.push(read_stdin_bounded(8 * 1024 * 1024, "review ingest")?);
                } else {
                    for pf in panel_files {
                        outputs.push(
                            std::fs::read_to_string(&pf)
                                .with_context(|| format!("failed reading {}", pf.display()))?,
                        );
                    }
                }
                let report = ingest_review_output(
                    ws,
                    IngestReviewInput {
                        job_id: job,
                        task_id: task,
                        commit_sha: commit,
                        base_ref: base,
                        review_type,
                        agent_backend: backend,
                        prompt_hash: None,
                        duration_ms: None,
                        panel_outputs: outputs,
                    },
                )?;
                print_json(&report)?;
            }
            ReviewCmd::Run {
                job,
                task,
                backend,
                workdir,
            } => {
                let res = run_review_job(
                    ws,
                    job.as_deref(),
                    task.as_deref(),
                    backend.as_deref(),
                    workdir,
                )?;
                print_json(&res)?;
            }
            ReviewCmd::Status { task, status, json } => {
                let jobs =
                    IntentStore::open_readonly(ws)?.list_review_jobs(task.as_deref(), status)?;
                if json {
                    print_json(&jobs)?;
                } else {
                    print!("{}", format_review_jobs_text(&jobs));
                }
            }
            ReviewCmd::Show { id, json } => {
                let store = IntentStore::open_readonly(ws)?;
                let job = store.get_review_job(&id)?;
                if json {
                    print_json(&job)?;
                } else {
                    let linked = filter_and_sort_findings(
                        store.list_findings(job.task_id.as_deref(), false)?,
                        &FindingFilter {
                            review_job_id: Some(job.id.clone()),
                            ..Default::default()
                        },
                    );
                    print!("{}", format_review_job_text(&job, &linked));
                }
            }
            ReviewCmd::Insights {
                min_occurrences,
                json,
            } => {
                let report = generate_insights(ws, min_occurrences)?;
                if json {
                    print_json(&report)?;
                } else {
                    println!(
                        "Reviews: {} | Findings: {} ({} open, {} wont_fix) | Active Learnings: {}",
                        report.total_reviews,
                        report.total_findings,
                        report.open_findings,
                        report.wont_fix_findings,
                        report.active_learnings
                    );
                    for g in &report.suggested_guidelines {
                        println!("  - {g}");
                    }
                    if !report.graduation_candidates.is_empty() {
                        println!("Graduation Candidates (Inverse Trust Pyramid):");
                        for gc in &report.graduation_candidates {
                            println!(
                                "  * [{} | {:?}] {} ({}x) — {}",
                                gc.pyramid_layer, gc.kind, gc.target, gc.count, gc.action
                            );
                        }
                    }
                }
            }
            ReviewCmd::Refine {
                task,
                max_iters,
                backend,
                fixer,
            } => {
                let rep = refine_task(ws, &task, max_iters, &fixer, backend.as_deref())?;
                print_json(&rep)?;
                if !rep.clean {
                    return Ok(ExitCode::FAILURE);
                }
            }
        },
        Commands::Learning { action } => match action {
            LearningCmd::List { all } => {
                let rules = IntentStore::open_readonly(ws)?.list_learnings(!all)?;
                print_json(&rules)?;
            }
            LearningCmd::Add {
                path_glob,
                pattern,
                rationale,
                finding,
            } => {
                let rule = IntentStore::open(ws)?.add_learning(CreateLearningInput {
                    path_glob,
                    pattern,
                    rationale,
                    source_finding_id: finding,
                })?;
                print_json(&rule)?;
            }
            LearningCmd::Remove { id } => {
                let rule = IntentStore::open(ws)?.deactivate_learning(&id)?;
                print_json(&rule)?;
            }
        },
        Commands::PrBundle {
            task,
            base,
            with_walkthrough,
            json,
        } => {
            let bundle =
                pr_bundle_with_walkthrough(ws, task.as_deref(), base.as_deref(), with_walkthrough)?;
            if json {
                print_json(&bundle)?;
            } else {
                print!("{}", bundle.markdown);
            }
        }
        Commands::Doctor { json, garden } => {
            let report = doctor_check_with_options(ws, DoctorOptions { garden })?;
            if json {
                print_json(&report)?;
            } else {
                print_doctor_summary(&report);
            }
            if !report.ok {
                return Ok(ExitCode::FAILURE);
            }
        }
        Commands::Statusline { task } => {
            let line = render_statusline(ws, task.as_deref())?;
            println!("{line}");
        }
        Commands::Stats { json } => {
            #[derive(serde::Serialize)]
            struct StatsPayload {
                #[serde(flatten)]
                intent: AnvilStats,
                verify_clean_rate_pct: f64,
                git_health: anvil_git::GitHealthMetrics,
            }

            let store = IntentStore::open_readonly(ws)?;
            let stats = store.stats()?;
            let git_health = git_health_metrics(ws, 30).unwrap_or_default();
            let verify_clean_rate_pct = if stats.total_verify_runs > 0 {
                (stats.clean_verify_runs as f64 / stats.total_verify_runs as f64) * 100.0
            } else {
                0.0
            };
            if json {
                print_json(&StatsPayload {
                    intent: stats,
                    verify_clean_rate_pct,
                    git_health,
                })?;
            } else {
                println!(
                    "Tasks: {} total ({} done) | Verify runs: {}/{} clean ({verify_clean_rate_pct:.1}%) | Findings: {} open, {} resolved",
                    stats.total_tasks,
                    stats.tasks_done,
                    stats.clean_verify_runs,
                    stats.total_verify_runs,
                    stats.open_findings,
                    stats.resolved_findings
                );
                println!(
                    "Git Health (30d): commits={} | reverts={} ({:.1}%) | 48h_fix_forward={} ({:.1}%) | net_loc={:+} (+{}/-{})",
                    git_health.commits_analyzed,
                    git_health.reverts,
                    git_health.revert_rate_pct,
                    git_health.fix_forward_48h,
                    git_health.fix_forward_rate_pct,
                    git_health.net_loc,
                    git_health.insertions,
                    git_health.deletions,
                );
                for t in &stats.tasks {
                    println!(
                        "  {:<10} [{:<8} | {:<11}] verify={}/{} clean | findings={}/{} resolved ({} open) | {}",
                        t.task_id,
                        t.tier,
                        t.status,
                        t.clean_verify_runs,
                        t.verify_runs,
                        t.findings_resolved,
                        t.findings_opened,
                        t.open_findings,
                        t.title
                    );
                }
            }
        }
        Commands::Ui => {
            launch_tui(ws)?;
        }
        Commands::Init {
            force,
            no_hooks,
            pre_push,
            scaffold_agents,
            json,
        } => {
            let exe = std::env::current_exe().ok();
            let report = init_workspace_with_options(
                ws,
                InitOptions {
                    force,
                    install_hooks: !no_hooks,
                    pre_push,
                    scaffold_agents,
                    anvil_bin: exe,
                },
            )?;
            if json {
                print_json(&report)?;
            } else {
                println!(
                    "anvil init: {} created, {} skipped",
                    report.created.len(),
                    report.skipped.len()
                );
                for f in &report.created {
                    println!("  + {f}");
                }
                if report.hooks_installed.is_empty() {
                    if no_hooks {
                        println!("anvil hooks: skipped (--no-hooks)");
                    } else if !ws.join(".git").exists() {
                        println!("anvil hooks: skipped (not a Git repository)");
                    }
                } else {
                    println!(
                        "anvil hooks: installed {}",
                        report.hooks_installed.join(", ")
                    );
                }
                if let Some(doc) = &report.doctor {
                    print_doctor_summary(doc);
                }
            }
        }
        Commands::Hooks { action } => match action {
            HooksCmd::Install { pre_push } => {
                let exe = std::env::current_exe().ok();
                let installed = hooks_install(ws, exe.as_deref(), pre_push)?;
                print_json(&serde_json::json!({ "installed": installed }))?;
            }
            HooksCmd::Uninstall => {
                let removed = hooks_uninstall(ws)?;
                print_json(&serde_json::json!({ "removed": removed }))?;
            }
        },
        Commands::Plugin { action } => match action {
            PluginCmd::Install {
                dir,
                anvil_bin,
                with_mcp,
                json,
            } => {
                let report = plugin_install(dir.as_deref(), anvil_bin.as_deref(), with_mcp)?;
                if json {
                    print_json(&report)?;
                } else {
                    println!(
                        "anvil plugin installed (v{}) -> {}",
                        report.version, report.plugin_dir
                    );
                    println!("  binary: {}", report.anvil_bin);
                    println!("  hooks:  PreToolUse (git + write/lease), Stop (fast policy/AST)");
                    println!("  skills: {}", report.skills.join(", "));
                    println!(
                        "  mcp:    {}",
                        if report.mcp_enabled {
                            "enabled (--with-mcp)"
                        } else {
                            "disabled (zero context overhead; pass --with-mcp to opt in)"
                        }
                    );
                    println!("  manage: open Antigravity Customizations (customization://anvil)");
                }
            }
            PluginCmd::Status { dir, json } => {
                let report = plugin_status(dir.as_deref())?;
                if json {
                    print_json(&report)?;
                } else if report.installed {
                    let hook_state = if !report.hooks_configured {
                        "missing"
                    } else if !report.hooks_healthy {
                        "broken (missing binary or invalid hooks.json)"
                    } else if !report.hook_bin_matches_current {
                        "stale (differs from current binary; run `anvil plugin install` to refresh)"
                    } else {
                        "ok"
                    };
                    println!(
                        "anvil plugin: installed (v{}, current binary v{}) at {}",
                        report.installed_version.as_deref().unwrap_or("unknown"),
                        report.current_version,
                        report.plugin_dir
                    );
                    println!(
                        "  hooks={hook_state} hook_bin={} mcp={} skills=[{}]",
                        report.hook_bin.as_deref().unwrap_or("none"),
                        report.mcp_enabled,
                        report.skills.join(", ")
                    );
                } else {
                    println!(
                        "anvil plugin: not installed at {} (run `anvil plugin install`)",
                        report.plugin_dir
                    );
                }
            }
            PluginCmd::Uninstall { dir, json } => {
                let report = plugin_uninstall(dir.as_deref())?;
                if json {
                    print_json(&report)?;
                } else if report.removed {
                    println!("anvil plugin uninstalled: removed {}", report.plugin_dir);
                } else {
                    println!("anvil plugin not installed at {}", report.plugin_dir);
                }
            }
        },
        Commands::Hook { action } => match action {
            HookCmd::PreToolUse => {
                println!("{}", run_pre_tool_use_hook(ws)?);
            }
            HookCmd::Stop => {
                println!("{}", run_stop_hook(ws)?);
            }
            HookCmd::Explain { cmd, path, json } => {
                let out = explain_pre_tool_use(ws, cmd.as_deref(), path.as_deref())?;
                if json {
                    print_json(&out)?;
                } else if let Some(reason) = out.reason {
                    println!("{}: {reason}", out.decision);
                } else {
                    println!("{}", out.decision);
                }
            }
        },
    }

    Ok(ExitCode::SUCCESS)
}

fn print_doctor_summary(report: &DoctorReport) {
    println!(
        "anvil doctor: ok={} checks_passed={} errors={} warnings={}",
        report.ok,
        report.checks_passed,
        report.errors.len(),
        report.warnings.len()
    );
    for err in &report.errors {
        println!("  [ERROR] {} ({}): {}", err.check, err.path, err.message);
    }
    for warn in &report.warnings {
        println!("  [WARN]  {} ({}): {}", warn.check, warn.path, warn.message);
    }
    if let Some(ref g) = report.garden {
        println!(
            "  garden: policy_violations={} uncovered_sources={} unwired_verify_steps={} stale_worktrees={}",
            g.policy_violations.len(),
            g.uncovered_source_files.len(),
            g.unwired_verify_steps.len(),
            g.stale_worktrees.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_bare_invocation_defaults_to_none_subcommand_and_preserves_workspace_flag() {
        let bare = Cli::try_parse_from(["anvil"]).unwrap();
        assert!(bare.command.is_none());
        assert_eq!(bare.workspace, PathBuf::from("."));

        let scoped = Cli::try_parse_from(["anvil", "--workspace", "/tmp/demo"]).unwrap();
        assert!(scoped.command.is_none());
        assert_eq!(scoped.workspace, PathBuf::from("/tmp/demo"));

        let init = Cli::try_parse_from([
            "anvil",
            "init",
            "--no-hooks",
            "--pre-push",
            "--scaffold-agents",
        ])
        .unwrap();
        match init.command {
            Some(Commands::Init {
                force,
                no_hooks,
                pre_push,
                scaffold_agents,
                json,
            }) => {
                assert!(!force);
                assert!(no_hooks);
                assert!(pre_push);
                assert!(scaffold_agents);
                assert!(!json);
            }
            other => panic!("expected Init command, got {other:?}"),
        }

        assert!(Cli::try_parse_from(["anvil", "verify", "--fast"]).is_ok());
        assert!(Cli::try_parse_from(["anvil", "verify", "--fast", "--status-only"]).is_err());
        assert!(Cli::try_parse_from(["anvil", "hook", "explain"]).is_err());
        assert!(
            Cli::try_parse_from(["anvil", "hook", "explain", "--cmd", "ls", "--path", "a"])
                .is_err()
        );
        assert!(Cli::try_parse_from(["anvil", "hook", "explain", "--cmd", "git status"]).is_ok());
    }
}
