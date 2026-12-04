use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::git_ops::{GitStatusSnapshot, git_status_snapshot};

pub const OVERRIDE_ENV_VAR: &str = "ANVIL_GIT_OVERRIDE_TOKEN";

/// Short-lived human override token stored in `.anvil/override_token.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideToken {
    pub token: String,
    pub issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

impl OverrideToken {
    pub fn remaining_secs(&self) -> i64 {
        (self.expires_at - Utc::now()).num_seconds().max(0)
    }
}

/// Structured JSON payload returned when `anvil git-guard` blocks a destructive command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardBlockedReport {
    pub blocked: bool,
    pub command: String,
    pub subcommand: String,
    pub reason: String,
    pub override_hint: String,
    pub git_status: GitStatusSnapshot,
}

/// Decision returned by inspecting git arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    Allow,
    AllowWithOverride,
    Block(Box<GuardBlockedReport>),
}

/// Result of executing `anvil git-guard`.
#[derive(Debug, Clone)]
pub enum GuardExecOutcome {
    Executed {
        exit_code: i32,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        overridden: bool,
    },
    Blocked(Box<GuardBlockedReport>),
}

fn override_token_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".anvil").join("override_token.json")
}

/// Generates and stores a short-lived human override token in `.anvil/override_token.json`.
pub fn issue_override_token(workspace_root: impl AsRef<Path>, ttl_secs: u64) -> Result<OverrideToken> {
    let workspace_root = workspace_root.as_ref();
    fs::create_dir_all(workspace_root.join(".anvil"))?;

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let token = format!("anv-ovr-{pid:x}-{nanos:x}");
    let issued_at = Utc::now();
    let expires_at = issued_at + Duration::seconds(ttl_secs.min(3600) as i64);

    let record = OverrideToken {
        token,
        issued_at,
        expires_at,
    };
    fs::write(
        override_token_path(workspace_root),
        serde_json::to_string_pretty(&record)?,
    )?;
    Ok(record)
}

/// Returns the currently valid override token for `workspace_root`, if any.
pub fn active_override_token(workspace_root: impl AsRef<Path>) -> Option<OverrideToken> {
    let raw = fs::read_to_string(override_token_path(workspace_root.as_ref())).ok()?;
    let record: OverrideToken = serde_json::from_str(&raw).ok()?;
    (Utc::now() <= record.expires_at).then_some(record)
}

fn verify_override_token(workspace_root: &Path, candidate: Option<&str>) -> bool {
    let Some(candidate) = candidate.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    active_override_token(workspace_root)
        .is_some_and(|record| constant_time_eq(&record.token, candidate))
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    if a_bytes.len() != b_bytes.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a_bytes.iter().zip(b_bytes.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Inspects git command arguments and enforces destructive operation protections.
pub fn check_git_command(
    workspace_root: impl AsRef<Path>,
    args: &[String],
    override_token: Option<&str>,
) -> Result<GuardDecision> {
    let Some((effective_dir, subcommand, sub_args)) = parse_git_invocation(workspace_root.as_ref(), args) else {
        return Ok(GuardDecision::Allow);
    };

    let block_reason = detect_destructive_op(&subcommand, sub_args);
    let Some(reason) = block_reason else {
        return Ok(GuardDecision::Allow);
    };

    if verify_override_token(workspace_root.as_ref(), override_token)
        || verify_override_token(&effective_dir, override_token)
    {
        return Ok(GuardDecision::AllowWithOverride);
    }

    let status_root = if effective_dir.exists() {
        effective_dir.as_path()
    } else {
        workspace_root.as_ref()
    };
    let git_status = git_status_snapshot(status_root).unwrap_or(GitStatusSnapshot {
        branch: None,
        head_sha: None,
        clean: false,
        staged: vec![],
        modified: vec![],
        untracked: vec![],
        conflicted: vec![],
    });

    Ok(GuardDecision::Block(Box::new(GuardBlockedReport {
        blocked: true,
        command: format!("git {}", args.join(" ")),
        subcommand,
        reason,
        override_hint: format!(
            "Run `anvil git-override --ttl-secs 120` as operator and set {OVERRIDE_ENV_VAR} to override."
        ),
        git_status,
    })))
}

/// Executes `git` after checking `anvil git-guard` policies.
pub fn execute_git_guard(
    workspace_root: impl AsRef<Path>,
    args: &[String],
    override_token: Option<&str>,
) -> Result<GuardExecOutcome> {
    match check_git_command(workspace_root.as_ref(), args, override_token)? {
        GuardDecision::Block(report) => Ok(GuardExecOutcome::Blocked(report)),
        decision @ (GuardDecision::Allow | GuardDecision::AllowWithOverride) => {
            let output = Command::new("git")
                .args(args)
                .current_dir(workspace_root.as_ref())
                .output()?;
            let exit_code = output.status.code().unwrap_or(1);
            Ok(GuardExecOutcome::Executed {
                exit_code,
                stdout: output.stdout,
                stderr: output.stderr,
                overridden: matches!(decision, GuardDecision::AllowWithOverride),
            })
        }
    }
}

fn parse_git_invocation<'a>(
    workspace_root: &Path,
    args: &'a [String],
) -> Option<(PathBuf, String, &'a [String])> {
    let mut effective_dir = workspace_root.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-C" {
            if let Some(dir) = args.get(i + 1) {
                let p = Path::new(dir);
                effective_dir = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    effective_dir.join(p)
                };
            }
            i += 2;
            continue;
        }
        if let Some(dir) = arg.strip_prefix("-C") {
            let p = Path::new(dir);
            effective_dir = if p.is_absolute() {
                p.to_path_buf()
            } else {
                effective_dir.join(p)
            };
            i += 1;
            continue;
        }
        if matches!(arg, "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix") {
            i += 2;
            continue;
        }
        if arg.starts_with("--git-dir=")
            || arg.starts_with("--work-tree=")
            || arg.starts_with("--namespace=")
            || arg.starts_with('-')
        {
            i += 1;
            continue;
        }
        return Some((effective_dir, arg.to_string(), &args[i + 1..]));
    }
    None
}

fn detect_destructive_op(subcommand: &str, sub_args: &[String]) -> Option<String> {
    match subcommand {
        "reset" => Some("`git reset` is blocked because it discards staged or working-tree changes.".to_string()),
        "stash" => Some("`git stash` is blocked because it hides uncommitted work outside tracked worktrees.".to_string()),
        "clean" => Some("`git clean` is blocked because it permanently deletes untracked files.".to_string()),
        "commit" => {
            if sub_args.iter().any(|a| a == "--amend") {
                Some("`git commit --amend` is blocked because it rewrites existing commit history.".to_string())
            } else {
                None
            }
        }
        "push" => {
            let has_force_flag = sub_args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "-f" | "--force" | "--force-with-lease" | "--force-if-includes"
                ) || a.starts_with("--force-with-lease=")
                    || (a.starts_with('+') && a.len() > 1)
            });
            if has_force_flag {
                Some("`git push --force` (or `+refspec`) is blocked because it overwrites remote history.".to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}
