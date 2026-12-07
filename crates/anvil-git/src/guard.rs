use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anvil_intent::{Timestamp, read_bounded_file, write_safe_under_root};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::git_ops::{
    GitStatusSnapshot, find_git_root_fast, git_status_snapshot, main_workspace_for_git_root,
};

pub const OVERRIDE_ENV_VAR: &str = "ANVIL_GIT_OVERRIDE_TOKEN";

/// Short-lived human override token stored in `.anvil/override_token.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideToken {
    pub token: String,
    pub issued_at: Timestamp,
    pub expires_at: Timestamp,
}

impl OverrideToken {
    pub fn remaining_secs(&self) -> i64 {
        self.expires_at.num_seconds_since(Timestamp::now()).max(0)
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
pub fn issue_override_token(
    workspace_root: impl AsRef<Path>,
    ttl_secs: u64,
) -> Result<OverrideToken> {
    let workspace_root = workspace_root.as_ref();
    let token = format!("anv-ovr-{}", random_hex(24)?);
    let issued_at = Timestamp::now();
    let expires_at = issued_at.add_secs(ttl_secs.min(3600) as i64);

    let record = OverrideToken {
        token,
        issued_at,
        expires_at,
    };
    let json = serde_json::to_string_pretty(&record)?;
    write_safe_under_root(
        workspace_root,
        Path::new(".anvil/override_token.json"),
        json.as_bytes(),
        true,
    )?;
    Ok(record)
}

fn random_hex(bytes_len: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes_len];
    #[cfg(unix)]
    {
        use std::io::Read;
        fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    }
    #[cfg(not(unix))]
    {
        return Err(crate::error::GitError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "OS CSPRNG is not implemented for non-Unix targets",
        )));
    }
    #[cfg(unix)]
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Returns the currently valid override token for `workspace_root`, if any.
pub fn active_override_token(workspace_root: impl AsRef<Path>) -> Option<OverrideToken> {
    let raw = read_bounded_file(
        &override_token_path(workspace_root.as_ref()),
        4096,
        "override token",
    )
    .ok()??;
    let record: OverrideToken = serde_json::from_str(&raw).ok()?;
    (Timestamp::now() <= record.expires_at).then_some(record)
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
    let (effective_dir, subcommand, reason) =
        match parse_git_invocation(workspace_root.as_ref(), args) {
            ParsedGit::None => return Ok(GuardDecision::Allow),
            ParsedGit::BlockedGlobal { dir, flag, reason } => (dir, flag, reason),
            ParsedGit::Subcommand {
                dir,
                git_dir,
                subcommand,
                sub_args,
            } => {
                let status_dir = if dir.exists() {
                    dir.as_path()
                } else {
                    workspace_root.as_ref()
                };
                let Some(reason) = detect_destructive_op(&subcommand, sub_args).or_else(|| {
                    detect_destructive_alias(
                        status_dir,
                        git_dir.as_deref(),
                        &subcommand,
                        sub_args,
                        0,
                    )
                }) else {
                    return Ok(GuardDecision::Allow);
                };
                (dir, subcommand, reason)
            }
        };

    if verify_override_token(workspace_root.as_ref(), override_token) {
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
            let mut cmd = Command::new("git");
            cmd.args(args).current_dir(workspace_root.as_ref());
            if matches!(decision, GuardDecision::Allow) {
                for var in SANITIZED_GIT_ENV_VARS {
                    cmd.env_remove(var);
                }
            }
            let output = cmd.output()?;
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

enum ParsedGit<'a> {
    None,
    BlockedGlobal {
        dir: PathBuf,
        flag: String,
        reason: String,
    },
    Subcommand {
        dir: PathBuf,
        git_dir: Option<PathBuf>,
        subcommand: String,
        sub_args: &'a [String],
    },
}

const SANITIZED_GIT_ENV_VARS: &[&str] = &[
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_EXEC_PATH",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_SSH_COMMAND",
    "GIT_SSH",
    "GIT_ASKPASS",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_PAGER",
];

fn resolve_cd(base: &Path, dir: &str) -> PathBuf {
    let p = Path::new(dir);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

fn abs_git_dir(base: &Path, raw: &str) -> PathBuf {
    let resolved = resolve_cd(base, raw);
    if resolved.is_absolute() {
        resolved
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&resolved))
            .unwrap_or(resolved)
    }
}

fn parse_git_invocation<'a>(workspace_root: &Path, args: &'a [String]) -> ParsedGit<'a> {
    let mut effective_dir = workspace_root.to_path_buf();
    let mut git_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-C" {
            if let Some(dir) = args.get(i + 1) {
                effective_dir = resolve_cd(&effective_dir, dir);
            }
            i += 2;
            continue;
        }
        if let Some(dir) = arg.strip_prefix("-C") {
            effective_dir = resolve_cd(&effective_dir, dir);
            i += 1;
            continue;
        }
        if arg == "--git-dir" {
            if let Some(gd) = args.get(i + 1) {
                git_dir = Some(abs_git_dir(&effective_dir, gd));
            }
            i += 2;
            continue;
        }
        if let Some(gd) = arg.strip_prefix("--git-dir=") {
            git_dir = Some(abs_git_dir(&effective_dir, gd));
            i += 1;
            continue;
        }
        if arg == "-c"
            || (arg.starts_with("-c") && arg.len() > 2)
            || arg == "--config-env"
            || arg.starts_with("--config-env=")
            || arg == "--exec-path"
            || arg.starts_with("--exec-path=")
        {
            return ParsedGit::BlockedGlobal {
                dir: effective_dir,
                flag: arg.to_string(),
                reason: format!(
                    "git global flag `{arg}` can define aliases or execute external commands; use an operator override token if intentional."
                ),
            };
        }
        if matches!(arg, "--work-tree" | "--namespace" | "--super-prefix") {
            i += 2;
            continue;
        }
        if arg == "--" {
            return ParsedGit::None;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        return ParsedGit::Subcommand {
            dir: effective_dir,
            git_dir,
            subcommand: arg.to_string(),
            sub_args: &args[i + 1..],
        };
    }
    ParsedGit::None
}

fn detect_destructive_op(subcommand: &str, sub_args: &[String]) -> Option<String> {
    match subcommand {
        "reset" => Some(
            "`git reset` is blocked because it discards staged or working-tree changes."
                .to_string(),
        ),
        "stash" => Some(
            "`git stash` is blocked because it hides uncommitted work outside tracked worktrees."
                .to_string(),
        ),
        "clean" => Some(
            "`git clean` is blocked because it permanently deletes untracked files.".to_string(),
        ),
        "commit" => {
            if sub_args
                .iter()
                .take_while(|a| a.as_str() != "--")
                .any(|a| a == "--amend" || a.starts_with("--amend="))
            {
                Some(
                    "`git commit --amend` is blocked because it rewrites existing commit history."
                        .to_string(),
                )
            } else {
                None
            }
        }
        "push" => {
            let mut after_sep = false;
            let mut destructive = false;
            for a in sub_args {
                if !after_sep && a == "--" {
                    after_sep = true;
                    continue;
                }
                if !after_sep && a.starts_with("--") {
                    if matches!(
                        a.as_str(),
                        "--force"
                            | "--force-with-lease"
                            | "--force-if-includes"
                            | "--mirror"
                            | "--delete"
                            | "--prune"
                    ) || a.starts_with("--force-with-lease=")
                    {
                        destructive = true;
                        break;
                    }
                } else if !after_sep && a.starts_with('-') {
                    if a[1..].chars().any(|c| matches!(c, 'f' | 'd')) {
                        destructive = true;
                        break;
                    }
                } else if (a.starts_with('+') || a.starts_with(':')) && a.len() > 1 {
                    destructive = true;
                    break;
                }
            }
            if destructive {
                Some("`git push` force/delete/mirror operation is blocked because it alters remote history.".to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

fn is_known_safe_builtin(subcommand: &str) -> bool {
    matches!(
        subcommand,
        "status"
            | "diff"
            | "log"
            | "show"
            | "add"
            | "commit"
            | "checkout"
            | "switch"
            | "branch"
            | "worktree"
            | "rev-parse"
            | "ls-files"
            | "merge-base"
            | "symbolic-ref"
            | "push"
            | "pull"
            | "fetch"
            | "tag"
            | "merge"
            | "rebase"
            | "cherry-pick"
            | "remote"
            | "config"
            | "init"
            | "clone"
    )
}

fn detect_destructive_alias(
    dir: &Path,
    git_dir: Option<&Path>,
    subcommand: &str,
    sub_args: &[String],
    depth: u8,
) -> Option<String> {
    if is_known_safe_builtin(subcommand) || subcommand.starts_with('-') {
        return None;
    }
    if depth >= 4 {
        return Some(format!(
            "`git {subcommand}` exceeds maximum alias expansion depth without an override token."
        ));
    }
    let key = format!("alias.{subcommand}");
    let mut cmd = Command::new("git");
    if let Some(gd) = git_dir {
        cmd.arg("--git-dir").arg(gd);
    }
    for var in SANITIZED_GIT_ENV_VARS {
        cmd.env_remove(var);
    }
    let out = cmd
        .args(["config", "--get", &key])
        .current_dir(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if val.is_empty() {
        return None;
    }
    if val.starts_with('!') {
        return Some(format!(
            "`git {subcommand}` expands to shell alias `{val}`, which is blocked without an override token."
        ));
    }
    if val.contains(['"', '\'', '\\', '\n']) {
        return Some(format!(
            "`git {subcommand}` expands to quoted alias `{val}`, which cannot be statically verified."
        ));
    }
    let mut expanded: Vec<String> = val.split_whitespace().map(str::to_string).collect();
    if expanded.is_empty() {
        return None;
    }
    expanded.extend(sub_args.iter().cloned());
    match parse_git_invocation(dir, &expanded) {
        ParsedGit::None => None,
        ParsedGit::BlockedGlobal { reason, .. } => Some(format!(
            "`git {subcommand}` alias expands to `{val}`: {reason}"
        )),
        ParsedGit::Subcommand {
            dir: next_dir,
            git_dir: next_gd,
            subcommand: target_sub,
            sub_args: next_args,
        } => {
            let lookup_dir = if next_dir.exists() {
                next_dir.as_path()
            } else {
                dir
            };
            let eff_gd = next_gd.as_deref().or(git_dir);
            detect_destructive_op(&target_sub, next_args)
                .or_else(|| {
                    detect_destructive_alias(lookup_dir, eff_gd, &target_sub, next_args, depth + 1)
                })
                .map(|reason| format!("`git {subcommand}` alias expands to `{val}`: {reason}"))
        }
    }
}

const MAX_SHELL_CMD_BYTES: usize = 64 * 1024;
const MAX_SHELL_DEPTH: u8 = 4;

/// Inspects a shell command line for destructive `git` invocations without spawning subprocesses
/// on non-git or known-safe builtin git commands.
pub fn check_shell_command_for_git(
    cwd: impl AsRef<Path>,
    command_line: &str,
    override_token: Option<&str>,
) -> Result<GuardDecision> {
    // Fast-path: skip tokenization and subprocesses entirely when `git` never appears.
    if !command_line
        .as_bytes()
        .windows(3)
        .any(|w| w.eq_ignore_ascii_case(b"git"))
    {
        return Ok(GuardDecision::Allow);
    }
    let cwd = cwd.as_ref();
    if command_line.len() > MAX_SHELL_CMD_BYTES {
        return Ok(block_shell_report(
            cwd,
            "<oversized command>".to_string(),
            "shell".to_string(),
            format!(
                "shell command containing `git` exceeds {MAX_SHELL_CMD_BYTES} byte inspection limit."
            ),
        ));
    }
    inspect_shell_script(cwd, command_line, override_token, 0)
}

fn block_shell_report(
    status_root: &Path,
    command: String,
    subcommand: String,
    reason: String,
) -> GuardDecision {
    let git_status = git_status_snapshot(status_root).unwrap_or(GitStatusSnapshot {
        branch: None,
        head_sha: None,
        clean: false,
        staged: vec![],
        modified: vec![],
        untracked: vec![],
        conflicted: vec![],
    });
    GuardDecision::Block(Box::new(GuardBlockedReport {
        blocked: true,
        command,
        subcommand,
        reason,
        override_hint: format!(
            "Approve inline or run `anvil git-override --ttl-secs 120` and set {OVERRIDE_ENV_VAR}."
        ),
        git_status,
    }))
}

fn inspect_shell_script(
    cwd: &Path,
    script: &str,
    override_token: Option<&str>,
    depth: u8,
) -> Result<GuardDecision> {
    if depth > MAX_SHELL_DEPTH {
        return Ok(block_shell_report(
            cwd,
            script.chars().take(120).collect(),
            "shell".to_string(),
            "nested shell invocation containing `git` exceeds max inspection depth.".to_string(),
        ));
    }

    let (segments, subshells) = tokenize_shell_segments(script);
    for sub in subshells {
        let dec = inspect_shell_script(cwd, &sub, override_token, depth + 1)?;
        if matches!(dec, GuardDecision::Block(_)) {
            return Ok(dec);
        }
    }

    let mut cur_dir = cwd.to_path_buf();
    for seg in segments {
        if seg.is_empty() {
            continue;
        }
        let (blocked_env, cmd_slice) = peel_env_and_wrappers(&seg);
        let Some((cmd, rest)) = cmd_slice.split_first() else {
            continue;
        };

        if cmd == "cd" {
            if let Some(target) = rest.iter().find(|a| !a.starts_with('-')) {
                cur_dir = resolve_cd(&cur_dir, target);
            }
            continue;
        }

        if is_shell_binary(cmd) {
            if let Some(inner) = extract_shell_c_script(rest) {
                let dec = inspect_shell_script(&cur_dir, inner, override_token, depth + 1)?;
                if matches!(dec, GuardDecision::Block(_)) {
                    return Ok(dec);
                }
            }
            continue;
        }

        if !is_git_binary(cmd) {
            continue;
        }

        let parsed = parse_git_invocation(&cur_dir, rest);
        if let Some(var) = blocked_env {
            let (target_dir, has_git_dir) = match &parsed {
                ParsedGit::None => (cur_dir.as_path(), false),
                ParsedGit::BlockedGlobal { dir, .. } => (dir.as_path(), false),
                ParsedGit::Subcommand { dir, git_dir, .. } => (dir.as_path(), git_dir.is_some()),
            };
            let repo_root = find_git_root_fast(target_dir);
            if repo_root.is_some() || has_git_dir {
                let ovr_root = repo_root
                    .as_deref()
                    .map(main_workspace_for_git_root)
                    .unwrap_or_else(|| cur_dir.clone());
                if !verify_override_token(&ovr_root, override_token) {
                    return Ok(block_shell_report(
                        repo_root.as_deref().unwrap_or(target_dir),
                        format!("{var}=... git {}", rest.join(" ")),
                        var.to_string(),
                        format!(
                            "setting `{var}` before `git` can override repo config or hooks without approval."
                        ),
                    ));
                }
            }
        }

        match parsed {
            ParsedGit::None => continue,
            ParsedGit::Subcommand {
                ref subcommand,
                sub_args,
                ..
            } if detect_destructive_op(subcommand, sub_args).is_none()
                && is_known_safe_builtin(subcommand) =>
            {
                // Zero-subprocess fast path for safe builtin git commands.
                continue;
            }
            ParsedGit::BlockedGlobal { dir, .. } | ParsedGit::Subcommand { dir, .. } => {
                let has_explicit_git_dir = rest
                    .iter()
                    .any(|a| a == "--git-dir" || a.starts_with("--git-dir="));
                let target = if dir.exists() {
                    dir.as_path()
                } else {
                    cur_dir.as_path()
                };
                let Some(repo_root) = find_git_root_fast(target) else {
                    if !has_explicit_git_dir {
                        continue;
                    }
                    let dec = check_git_command(target, rest, override_token)?;
                    if matches!(dec, GuardDecision::Block(_)) {
                        return Ok(dec);
                    }
                    continue;
                };
                let ovr_root = main_workspace_for_git_root(&repo_root);
                if verify_override_token(&ovr_root, override_token) {
                    continue;
                }
                let dec = check_git_command(&cur_dir, rest, override_token)?;
                if matches!(dec, GuardDecision::Block(_)) {
                    return Ok(dec);
                }
            }
        }
    }

    Ok(GuardDecision::Allow)
}

fn is_git_binary(cmd: &str) -> bool {
    cmd == "git" || cmd.ends_with("/git")
}

fn is_shell_binary(cmd: &str) -> bool {
    let base = cmd.rsplit('/').next().unwrap_or(cmd);
    matches!(base, "sh" | "bash" | "zsh" | "dash" | "ksh")
}

fn extract_shell_c_script(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            return None;
        }
        if a == "-c"
            || (a.starts_with('-')
                && !a.starts_with("--")
                && a.len() > 1
                && a[1..].chars().all(|c| c.is_ascii_alphabetic())
                && a[1..].contains('c'))
        {
            return args.get(i + 1).map(String::as_str);
        }
        if !a.starts_with('-') {
            return None;
        }
        i += 1;
    }
    None
}

fn env_assignment_key(tok: &str) -> Option<&str> {
    let (k, _) = tok.split_once('=')?;
    if !k.is_empty()
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !k.as_bytes()[0].is_ascii_digit()
    {
        Some(k)
    } else {
        None
    }
}

fn peel_env_and_wrappers<'a>(seg: &'a [String]) -> (Option<&'a str>, &'a [String]) {
    let mut i = 0;
    let mut blocked_env: Option<&'a str> = None;
    while i < seg.len() {
        let tok = seg[i].as_str();
        if let Some(k) = env_assignment_key(tok) {
            if blocked_env.is_none() && SANITIZED_GIT_ENV_VARS.contains(&k) {
                blocked_env = Some(k);
            }
            i += 1;
            continue;
        }
        let base = tok.rsplit('/').next().unwrap_or(tok);
        if matches!(base, "command" | "builtin" | "exec" | "nohup" | "time") {
            i += 1;
            while i < seg.len() && seg[i].starts_with('-') {
                let stop = seg[i] == "--";
                i += 1;
                if stop {
                    break;
                }
            }
            continue;
        }
        if base == "env" {
            i += 1;
            while i < seg.len() {
                let a = seg[i].as_str();
                if a == "--" {
                    i += 1;
                    break;
                }
                if a == "-u" || a == "-C" || a == "--chdir" {
                    i = (i + 2).min(seg.len());
                    continue;
                }
                if a.starts_with('-') {
                    i += 1;
                    continue;
                }
                if let Some(k) = env_assignment_key(a) {
                    if blocked_env.is_none() && SANITIZED_GIT_ENV_VARS.contains(&k) {
                        blocked_env = Some(k);
                    }
                    i += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        break;
    }
    (blocked_env, &seg[i..])
}

/// Quote-aware POSIX shell splitter returning command segments and extracted `$(...)`/backtick subshells.
fn tokenize_shell_segments(input: &str) -> (Vec<Vec<String>>, Vec<String>) {
    let bytes = input.as_bytes();
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut current_seg: Vec<String> = Vec::new();
    let mut current_tok = String::new();
    let mut in_tok = false;
    let mut subshells: Vec<String> = Vec::new();
    let mut i = 0;

    let flush_tok = |tok: &mut String, in_t: &mut bool, seg: &mut Vec<String>| {
        if *in_t {
            seg.push(std::mem::take(tok));
            *in_t = false;
        }
    };
    let flush_seg = |seg: &mut Vec<String>, all: &mut Vec<Vec<String>>| {
        if !seg.is_empty() {
            all.push(std::mem::take(seg));
        }
    };

    while i < bytes.len() {
        let ch = input[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        match ch {
            ' ' | '\t' | '\r' => {
                flush_tok(&mut current_tok, &mut in_tok, &mut current_seg);
                i += ch_len;
            }
            '\n' | ';' | '|' | '&' => {
                flush_tok(&mut current_tok, &mut in_tok, &mut current_seg);
                flush_seg(&mut current_seg, &mut segments);
                i += ch_len;
                if matches!(ch, '|' | '&') && bytes.get(i) == Some(&(ch as u8)) {
                    i += 1;
                }
            }
            '#' if !in_tok => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            '\'' => {
                in_tok = true;
                i += 1;
                while i < bytes.len() {
                    let c = input[i..].chars().next().unwrap();
                    i += c.len_utf8();
                    if c == '\'' {
                        break;
                    }
                    current_tok.push(c);
                }
            }
            '"' => {
                in_tok = true;
                i += 1;
                while i < bytes.len() {
                    let c = input[i..].chars().next().unwrap();
                    let clen = c.len_utf8();
                    if c == '"' {
                        i += 1;
                        break;
                    }
                    if c == '\\' && i + 1 < bytes.len() {
                        let next = input[i + 1..].chars().next().unwrap();
                        if matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                            current_tok.push(next);
                            i += 1 + next.len_utf8();
                            continue;
                        }
                    }
                    if c == '$' && bytes.get(i + 1) == Some(&b'(') {
                        let (sub, next_i) = extract_dollar_subshell(input, i + 2);
                        subshells.push(sub);
                        i = next_i;
                        continue;
                    }
                    if c == '`' {
                        let (sub, next_i) = extract_backtick_subshell(input, i + 1);
                        subshells.push(sub);
                        i = next_i;
                        continue;
                    }
                    current_tok.push(c);
                    i += clen;
                }
            }
            '\\' => {
                in_tok = true;
                i += 1;
                if i < bytes.len() {
                    let next = input[i..].chars().next().unwrap();
                    if next != '\n' {
                        current_tok.push(next);
                    }
                    i += next.len_utf8();
                }
            }
            '$' if bytes.get(i + 1) == Some(&b'(') => {
                in_tok = true;
                let (sub, next_i) = extract_dollar_subshell(input, i + 2);
                subshells.push(sub);
                i = next_i;
            }
            '`' => {
                in_tok = true;
                let (sub, next_i) = extract_backtick_subshell(input, i + 1);
                subshells.push(sub);
                i = next_i;
            }
            '(' | ')' => {
                flush_tok(&mut current_tok, &mut in_tok, &mut current_seg);
                flush_seg(&mut current_seg, &mut segments);
                i += 1;
            }
            _ => {
                in_tok = true;
                current_tok.push(ch);
                i += ch_len;
            }
        }
    }
    flush_tok(&mut current_tok, &mut in_tok, &mut current_seg);
    flush_seg(&mut current_seg, &mut segments);
    (segments, subshells)
}

fn extract_dollar_subshell(input: &str, start: usize) -> (String, usize) {
    let bytes = input.as_bytes();
    let mut depth = 1usize;
    let mut i = start;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if in_double {
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return (input[start..i].to_string(), i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    (input[start..].to_string(), bytes.len())
}

fn extract_backtick_subshell(input: &str, start: usize) -> (String, usize) {
    let bytes = input.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            return (input[start..i].to_string(), i + 1);
        }
        i += 1;
    }
    (input[start..].to_string(), bytes.len())
}
