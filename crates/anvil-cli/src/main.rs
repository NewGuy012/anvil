use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};
use anvil_cli::{statusline::render_statusline, tui::run_tui};
use anvil_ctx::{PackOptions, ctx_fence, ctx_pack};
use anvil_git::{
    GuardExecOutcome, OVERRIDE_ENV_VAR, check_path_lease, execute_git_guard,
    issue_override_token, worktree_close, worktree_list, worktree_open,
};
use anvil_intent::{
    CreateTaskInput, FindingSeverity, FindingStatus, IntentStore, ListTasksFilter,
    OpenFindingInput, TaskMode, TaskStatus, TaskTier, UpdateTaskInput, route_task,
};
use anvil_mcp::AnvilMcpServer;
use anvil_review::{doctor_check, finding_list, finding_open, finding_resolve, pr_bundle};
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
        tier: Option<String>,
        #[arg(long)]
        mode: Option<String>,
        #[arg(long = "criteria")]
        acceptance_criteria: Vec<String>,
        #[arg(long = "own")]
        owned_paths: Vec<String>,
    },
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        tier: Option<String>,
        #[arg(long)]
        mode: Option<String>,
    },
    Card {
        id: String,
    },
    Update {
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        tier: Option<String>,
        #[arg(long)]
        mode: Option<String>,
        #[arg(long)]
        status: Option<String>,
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
        severity: String,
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
        status: String,
        #[arg(long)]
        sha: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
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
                let tier = tier.as_deref().map(str::parse::<TaskTier>).transpose()?;
                let mode = mode.as_deref().map(str::parse::<TaskMode>).transpose()?;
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
                let scale_route = route_task(task.tier, task.mode);
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "task": task,
                        "scale_route": scale_route,
                    }))?
                );
            }
            IntentCmd::List { status, tier, mode } => {
                let status = status.as_deref().map(str::parse::<TaskStatus>).transpose()?;
                let tier = tier.as_deref().map(str::parse::<TaskTier>).transpose()?;
                let mode = mode.as_deref().map(str::parse::<TaskMode>).transpose()?;
                let store = IntentStore::open_readonly(ws)?;
                let tasks = store.list_tasks(ListTasksFilter { status, tier, mode })?;
                println!("{}", serde_json::to_string_pretty(&tasks)?);
            }
            IntentCmd::Card { id } => {
                let store = IntentStore::open_readonly(ws)?;
                print!("{}", store.get_card_yaml(&id)?);
            }
            IntentCmd::Update {
                id,
                title,
                description,
                tier,
                mode,
                status,
            } => {
                let tier = tier.as_deref().map(str::parse::<TaskTier>).transpose()?;
                let mode = mode.as_deref().map(str::parse::<TaskMode>).transpose()?;
                let status = status.as_deref().map(str::parse::<TaskStatus>).transpose()?;
                let store = IntentStore::open(ws)?;
                let updated = store.update_task(UpdateTaskInput {
                    id,
                    title,
                    description,
                    tier,
                    mode,
                    status,
                    ..Default::default()
                })?;
                println!("{}", serde_json::to_string_pretty(&updated)?);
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
                println!("{}", serde_json::to_string_pretty(&lease)?);
            }
            WorktreeCmd::List => {
                let leases = worktree_list(ws)?;
                println!("{}", serde_json::to_string_pretty(&leases)?);
            }
            WorktreeCmd::Close {
                task_id,
                delete_branch,
            } => {
                worktree_close(ws, &task_id, delete_branch)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "closed": true,
                        "task_id": task_id,
                    }))?
                );
            }
            WorktreeCmd::CheckLease { task_id, path } => {
                let abs = check_path_lease(ws, &task_id, path)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "allowed": true,
                        "resolved_path": abs,
                    }))?
                );
            }
        },
        Commands::GitGuard { git_args } => {
            let token = std::env::var(OVERRIDE_ENV_VAR).ok();
            match execute_git_guard(ws, &git_args, token.as_deref())? {
                GuardExecOutcome::Blocked(report) => {
                    println!("{}", serde_json::to_string_pretty(&report)?);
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
            println!("{}", serde_json::to_string_pretty(&tok)?);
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
            println!("{}", serde_json::to_string_pretty(&report)?);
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
                let severity: FindingSeverity = severity.parse()?;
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
                    },
                )?;
                println!("{}", serde_json::to_string_pretty(&finding)?);
            }
            FindingCmd::List { task, open_only } => {
                let findings = finding_list(ws, task.as_deref(), open_only)?;
                println!("{}", serde_json::to_string_pretty(&findings)?);
            }
            FindingCmd::Resolve {
                id,
                status,
                sha,
                note,
            } => {
                let status: FindingStatus = status.parse()?;
                let finding = finding_resolve(ws, &id, status, sha, note)?;
                println!("{}", serde_json::to_string_pretty(&finding)?);
            }
        },
        Commands::PrBundle { task, base, json } => {
            let bundle = pr_bundle(ws, task.as_deref(), base.as_deref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&bundle)?);
            } else {
                print!("{}", bundle.markdown);
            }
        }
        Commands::Doctor { json } => {
            let report = doctor_check(ws)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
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
                println!("{}", serde_json::to_string_pretty(&stats)?);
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
    }

    Ok(())
}
