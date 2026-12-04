use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};
use anvil_cli::{statusline::render_statusline, tui::run_tui};
use anvil_ctx::{PackOptions, ctx_fence, ctx_pack};
use anvil_git::{
    GuardExecOutcome, OVERRIDE_ENV_VAR, audit_worktree_leases, check_path_lease,
    execute_git_guard, hooks_install, hooks_uninstall, issue_override_token, worktree_close,
    worktree_exec, worktree_list, worktree_open, worktree_prune,
};
use anvil_intent::{
    AttentionState, CreateTaskInput, FindingSeverity, FindingStatus, IntentStore,
    ListTasksFilter, OpenFindingInput, TaskMode, TaskStatus, TaskTier, UpdateTaskInput,
    route_task,
};
use anvil_mcp::AnvilMcpServer;
use anvil_review::{
    doctor_check, finding_list, finding_open, finding_resolve, init_workspace, pr_bundle,
    task_close,
};
use anvil_verify::{VerifyOptions, verify_run, verify_status};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "anvil", version, about = "Anvil CLI & local stdio MCP server for Google Antigravity")]
struct Cli {
    /// Workspace root directory.
    #[arg(long, global = true, default_value = ".")]
    workspace: PathBuf,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the stdio Model Context Protocol (MCP) server.
    Mcp {
        /// Physically omit mutating tools from the MCP tool list.
        #[arg(long)]
        read_only: bool,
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

    /// Run HEAD-stamped cargo check, clippy, test, and AST anti-tautology test lints.
    Verify {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        package: Option<String>,
        #[arg(long)]
        base_ref: Option<String>,
        #[arg(long)]
        scan_all_tests: bool,
        /// Inspect persisted stamp validity without re-running Cargo.
        #[arg(long)]
        status_only: bool,
    },

    /// Manage SARIF-lite adversarial review findings.
    Finding {
        #[command(subcommand)]
        action: FindingCmd,
    },

    /// Build a transcript-free 3-section (Outcome, Verification, Risk) PR summary.
    PrBundle {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Audit Antigravity config contracts and repository hygiene.
    Doctor {
        #[arg(long)]
        json: bool,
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

    /// Scaffold AGENTS.md, CLAUDE.md symlink, .agents/rules, skills, and mcp_config.json.
    Init {
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },

    /// Manage non-destructive Git hooks (pre-commit lease audit, post-commit log, optional pre-push).
    Hooks {
        #[command(subcommand)]
        action: HooksCmd,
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
    #[command(hide = true)]
    RecordCommit {
        #[arg(long)]
        sha: String,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long, default_value = "")]
        subject: String,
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
        file: String,
        #[arg(long)]
        line: Option<u32>,
        #[arg(long)]
        mechanism: String,
        #[arg(long)]
        repro: Option<String>,
        #[arg(long)]
        model: Option<String>,
    },
    List {
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        open_only: bool,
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
}

fn print_json<T: serde::Serialize>(val: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(val)?);
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let ws = &cli.workspace;

    match cli.command {
        Commands::Mcp { read_only } => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("failed to start tokio runtime")?;
            let server = AnvilMcpServer::new(ws, read_only);
            rt.block_on(server.serve_stdio())?;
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
                let task = IntentStore::open(ws)?.create_task(CreateTaskInput {
                    id,
                    title,
                    description,
                    tier,
                    mode,
                    acceptance_criteria,
                    owned_paths,
                })?;
                let scale_route = route_task(task.tier, task.mode);
                print_json(&serde_json::json!({ "task": task, "scale_route": scale_route }))?;
            }
            IntentCmd::List { status, tier, mode } => {
                let tasks = IntentStore::open_readonly(ws)?
                    .list_tasks(ListTasksFilter { status, tier, mode })?;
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
                let task = IntentStore::open(ws)?
                    .claim_task(&id, &actor, ttl_secs, if_unowned, force)?;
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
                let task =
                    IntentStore::open(ws)?.handoff_task(&id, &note, attention, message)?;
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
            IntentCmd::RecordCommit {
                sha,
                branch,
                subject,
            } => {
                IntentStore::open(ws)?.record_commit_event(&sha, branch.as_deref(), &subject)?;
            }
        },
        Commands::Worktree { action } => match action {
            WorktreeCmd::Open {
                task_id,
                branch,
                owned_paths,
                base_ref,
            } => {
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
                print_json(&serde_json::json!({ "task_id": task_id, "clean": true, "dirty": dirty }))?;
            }
            WorktreeCmd::Exec {
                task_id,
                audit,
                command,
            } => {
                let code = worktree_exec(ws, &task_id, &command, audit)?;
                if code != 0 {
                    std::process::exit(code);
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
                    eprintln!("anvil git-guard blocked `{}`: {}", report.command, report.reason);
                    std::process::exit(2);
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
                        std::process::exit(exit_code);
                    }
                }
            }
        }
        Commands::GitOverride { ttl_secs } => {
            let tok = issue_override_token(ws, ttl_secs)?;
            print_json(&tok)?;
            eprintln!("Export in shell: export {OVERRIDE_ENV_VAR}=\"{}\"", tok.token);
        }
        Commands::Ctx { action } => match action {
            CtxCmd::Pack {
                scope_paths,
                target_files,
                include_private,
                max_bytes,
            } => {
                let packed = ctx_pack(
                    ws,
                    PackOptions {
                        scope_paths,
                        target_files,
                        include_private,
                        max_bytes,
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
                    None => {
                        let mut buf = String::new();
                        io::Read::read_to_string(&mut io::stdin(), &mut buf)
                            .context("failed reading stdin for ctx fence")?;
                        buf
                    }
                };
                let fenced = ctx_fence(&source, label.as_deref(), &raw);
                println!("{}", fenced.xml);
            }
        },
        Commands::Verify {
            task,
            package,
            base_ref,
            scan_all_tests,
            status_only,
        } => {
            let report = if status_only {
                verify_status(ws, task.as_deref())?
            } else {
                verify_run(
                    ws,
                    VerifyOptions {
                        task_id: task,
                        package,
                        base_ref,
                        scan_all_tests,
                    },
                )?
            };
            print_json(&report)?;
            if !report.clean_stamp {
                std::process::exit(1);
            }
        }
        Commands::Finding { action } => match action {
            FindingCmd::Open {
                task,
                severity,
                file,
                line,
                mechanism,
                repro,
                model,
            } => {
                let finding = finding_open(
                    ws,
                    OpenFindingInput {
                        task_id: task,
                        severity,
                        file,
                        line,
                        mechanism,
                        repro_cmd: repro,
                        reviewer_model: model,
                        ..Default::default()
                    },
                )?;
                print_json(&finding)?;
            }
            FindingCmd::List { task, open_only } => {
                print_json(&finding_list(ws, task.as_deref(), open_only)?)?;
            }
            FindingCmd::Resolve {
                id,
                status,
                sha,
                note,
            } => {
                print_json(&finding_resolve(ws, &id, status, sha, note)?)?;
            }
        },
        Commands::PrBundle { task, base, json } => {
            let bundle = pr_bundle(ws, task.as_deref(), base.as_deref())?;
            if json {
                print_json(&bundle)?;
            } else {
                print!("{}", bundle.markdown);
            }
        }
        Commands::Doctor { json } => {
            let report = doctor_check(ws)?;
            if json {
                print_json(&report)?;
            } else {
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
            }
            if !report.ok {
                std::process::exit(1);
            }
        }
        Commands::Statusline { task } => {
            let line = render_statusline(ws, task.as_deref())?;
            println!("{line}");
        }
        Commands::Stats { json } => {
            let store = IntentStore::open_readonly(ws)?;
            let stats = store.stats()?;
            if json {
                print_json(&stats)?;
            } else {
                println!(
                    "Tasks: {} total ({} done) | Verify runs: {}/{} clean | Findings: {} open, {} resolved",
                    stats.total_tasks,
                    stats.tasks_done,
                    stats.clean_verify_runs,
                    stats.total_verify_runs,
                    stats.open_findings,
                    stats.resolved_findings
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
            run_tui(ws)?;
        }
        Commands::Init { force, json } => {
            let report = init_workspace(ws, force)?;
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
    }

    Ok(())
}
