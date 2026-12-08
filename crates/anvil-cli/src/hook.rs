use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

use anvil_git::{
    GuardDecision, OVERRIDE_ENV_VAR, check_shell_command_for_git, find_git_root_fast,
    find_lease_for_path, main_workspace_for_git_root, run_git_raw, try_head_sha,
};
use anvil_intent::{
    CompiledMarkdownGuard, GlobMatcher, RepoPolicy, StopHookMode, lexical_clean, load_repo_policy,
    read_bounded_file, reject_if_symlink, safe_rel_path, write_atomic,
};
use anvil_verify::{VerifyOptions, lint_diff_fast, verify_run, verify_status};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{read_stdin_bounded, resolve_session_workspace};

const MAX_HOOK_STDIN_BYTES: usize = 256 * 1024;
const MAX_STATE_FILE_BYTES: usize = 4096;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookInput {
    #[serde(default)]
    conversation_id: String,
    #[serde(default)]
    workspace_paths: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    tool_call: Option<HookToolCall>,
    #[serde(default)]
    termination_reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookToolCall {
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreToolUseOutput {
    pub decision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PreToolUseOutput {
    fn allow() -> Self {
        Self {
            decision: "allow".to_string(),
            reason: None,
        }
    }

    fn force_ask(reason: String) -> Self {
        Self {
            decision: "force_ask".to_string(),
            reason: Some(reason),
        }
    }

    fn deny(reason: String) -> Self {
        Self {
            decision: "deny".to_string(),
            reason: Some(reason),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl StopOutput {
    fn allow() -> Self {
        Self::default()
    }

    fn force_continue(reason: String) -> Self {
        Self {
            decision: Some("continue".to_string()),
            reason: Some(reason),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StopRetryState {
    retries: u8,
    #[serde(default)]
    last_clean_fp: String,
}

/// Reads an Antigravity `PreToolUse` payload from stdin and returns JSON output.
pub fn run_pre_tool_use_hook(cli_workspace: &Path) -> Result<String> {
    let raw = read_hook_stdin()?;
    let out = evaluate_pre_tool_use(cli_workspace, &raw);
    Ok(serde_json::to_string(&out)?)
}

/// Reads an Antigravity `Stop` payload from stdin and returns JSON output.
pub fn run_stop_hook(cli_workspace: &Path) -> Result<String> {
    let raw = read_hook_stdin()?;
    let out = evaluate_stop(cli_workspace, &raw);
    Ok(serde_json::to_string(&out)?)
}

fn read_hook_stdin() -> Result<String> {
    if io::stdin().is_terminal() {
        return Ok(String::new());
    }
    read_stdin_bounded(MAX_HOOK_STDIN_BYTES, "hook")
}

/// Dry-runs `PreToolUse` guardrails for a shell command (`cmd`) or file path (`path`).
pub fn explain_pre_tool_use(
    cli_workspace: &Path,
    cmd: Option<&str>,
    path: Option<&Path>,
) -> Result<PreToolUseOutput> {
    let resolved = resolve_session_workspace(cli_workspace, None, &[], None, None);
    let cwd = if resolved.is_absolute() {
        resolved
    } else {
        env::current_dir()
            .map(|d| lexical_clean(&d.join(&resolved)))
            .unwrap_or(resolved)
    };
    match (cmd, path) {
        (Some(c), None) => Ok(eval_shell_command(&cwd, c)),
        (None, Some(p)) => Ok(eval_write_path(&cwd, &p.to_string_lossy())),
        _ => anyhow::bail!("specify exactly one of --cmd or --path"),
    }
}

/// Evaluates an Antigravity `PreToolUse` JSON payload (fail-open on malformed payloads).
pub fn evaluate_pre_tool_use(cli_workspace: &Path, stdin_json: &str) -> PreToolUseOutput {
    if stdin_json.trim().is_empty() {
        return PreToolUseOutput::allow();
    }
    let input: HookInput = match serde_json::from_str(stdin_json) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("anvil hook pre-tool-use: ignoring malformed payload: {e}");
            return PreToolUseOutput::allow();
        }
    };
    let Some(tool_call) = input.tool_call.as_ref() else {
        return PreToolUseOutput::allow();
    };
    let cwd = resolve_session_workspace(
        cli_workspace,
        input.cwd.as_deref(),
        &input.workspace_paths,
        None,
        None,
    );

    match tool_call.name.as_str() {
        "run_command" => eval_run_command(&cwd, &tool_call.args),
        "edit_file"
        | "write_file"
        | "write_to_file"
        | "replace_file_content"
        | "multi_replace_file_content" => eval_file_write(&cwd, &tool_call.args),
        _ => PreToolUseOutput::allow(),
    }
}

fn eval_run_command(cwd: &Path, args: &Value) -> PreToolUseOutput {
    let Some(cmd_line) = first_str_arg(args, &["CommandLine", "commandLine", "command"]) else {
        return PreToolUseOutput::allow();
    };
    let effective_cwd = first_str_arg(args, &["Cwd", "cwd"])
        .map(|c| {
            let p = PathBuf::from(c);
            if p.is_absolute() { p } else { cwd.join(p) }
        })
        .unwrap_or_else(|| cwd.to_path_buf());
    eval_shell_command(&effective_cwd, cmd_line)
}

fn eval_shell_command(cwd: &Path, cmd_line: &str) -> PreToolUseOutput {
    let override_token = env::var(OVERRIDE_ENV_VAR).ok();

    match check_shell_command_for_git(cwd, cmd_line, override_token.as_deref()) {
        Ok(GuardDecision::Block(report)) => PreToolUseOutput::force_ask(format!(
            "Anvil Git Guard: {} (command: `{}`)",
            report.reason, report.command
        )),
        Ok(GuardDecision::Allow | GuardDecision::AllowWithOverride) => PreToolUseOutput::allow(),
        Err(e) => {
            eprintln!("anvil hook pre-tool-use: git guard error: {e}");
            PreToolUseOutput::allow()
        }
    }
}

fn eval_file_write(cwd: &Path, args: &Value) -> PreToolUseOutput {
    let Some(raw_path) = first_str_arg(args, &["Path", "TargetFile", "path", "file_path"]) else {
        return PreToolUseOutput::allow();
    };
    eval_write_path(cwd, raw_path)
}

fn eval_write_path(cwd: &Path, raw_path: &str) -> PreToolUseOutput {
    let candidate = Path::new(raw_path);
    let abs_target = lexical_clean(&if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    });

    let Some(repo_root) = find_git_root_fast(&abs_target) else {
        return PreToolUseOutput::allow();
    };
    let main_root = main_workspace_for_git_root(&repo_root);

    // Zero repo pollution: stay silent in repos without `anvil.json` or `.anvil/`.
    if !repo_uses_anvil(&repo_root, &main_root) {
        return PreToolUseOutput::allow();
    }

    let mut owned_paths = Vec::new();
    match find_lease_for_path(&main_root, &abs_target) {
        Ok(Some((lease, rel_in_wt))) => {
            owned_paths = lease.owned_paths.clone();
            if let Ok(matcher) = lease.compile_matcher()
                && let Err(err) = matcher.check_path(&rel_in_wt)
            {
                return PreToolUseOutput::deny(format!("Anvil Lease Guard: {err}"));
            }
        }
        Ok(None) => {}
        Err(e) => {
            eprintln!("anvil hook pre-tool-use: lease check error: {e}");
        }
    }

    let policy = match load_effective_policy(&repo_root, &main_root) {
        Ok(Some(p)) => p,
        Ok(None) => return PreToolUseOutput::allow(),
        Err(e) => {
            eprintln!("anvil hook pre-tool-use: policy load error: {e}");
            return PreToolUseOutput::allow();
        }
    };

    let rel_path = match safe_rel_path(&repo_root, &abs_target) {
        Ok(r) => r.to_string_lossy().replace('\\', "/"),
        Err(e) => {
            return PreToolUseOutput::deny(format!("Anvil Path Guard: {e}"));
        }
    };

    if !policy.markdown_guard.governance_paths.is_empty()
        && let Ok(gov) = GlobMatcher::compile(&policy.markdown_guard.governance_paths)
        && gov.is_match(&rel_path)
    {
        return PreToolUseOutput::force_ask(format!(
            "Anvil Governance Guard: `{rel_path}` is protected by `governance_paths` in anvil.json. Approve if you intended this edit."
        ));
    }

    if policy.markdown_guard.enabled
        && fs::symlink_metadata(&abs_target).is_err()
        && let Ok(guard) = CompiledMarkdownGuard::compile(&policy.markdown_guard, &owned_paths)
        && guard.is_unsolicited(&rel_path)
    {
        return PreToolUseOutput::deny(format!(
            "Anvil Markdown Guard: unsolicited new Markdown file `{rel_path}` is blocked by anvil.json (`allow_new_globs`). Delete temporary plans/notes or write living docs under allowed paths."
        ));
    }

    PreToolUseOutput::allow()
}

/// Evaluates an Antigravity `Stop` JSON payload with fast short-circuits and a retry circuit breaker.
pub fn evaluate_stop(cli_workspace: &Path, stdin_json: &str) -> StopOutput {
    if stdin_json.trim().is_empty() {
        return StopOutput::allow();
    }
    let input: HookInput = match serde_json::from_str(stdin_json) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("anvil hook stop: ignoring malformed payload: {e}");
            return StopOutput::allow();
        }
    };

    // Never trap the user on cancel, error, or budget/invocation limits.
    if input.termination_reason.as_deref() != Some("NO_TOOL_CALL") {
        return StopOutput::allow();
    }

    let cwd = resolve_session_workspace(
        cli_workspace,
        input.cwd.as_deref(),
        &input.workspace_paths,
        None,
        None,
    );
    let Some(repo_root) = find_git_root_fast(&cwd) else {
        return StopOutput::allow();
    };
    let main_root = main_workspace_for_git_root(&repo_root);
    if !repo_uses_anvil(&repo_root, &main_root) {
        return StopOutput::allow();
    }

    let policy = match load_effective_policy(&repo_root, &main_root) {
        Ok(Some(p)) => p,
        Ok(None) => RepoPolicy::default(),
        Err(e) => {
            eprintln!("anvil hook stop: invalid anvil.json: {e}");
            return StopOutput::allow();
        }
    };
    if policy.stop_hook.mode == StopHookMode::Off {
        return StopOutput::allow();
    }

    let fp = quick_repo_fingerprint(&repo_root);
    let state_key = retry_state_key(&input.conversation_id, &repo_root);
    let mut state = load_retry_state(&state_key).unwrap_or_default();

    // Skip all diff/AST work on unchanged Q&A turns after a clean check.
    if !fp.is_empty() && state.last_clean_fp == fp {
        return StopOutput::allow();
    }
    if state.retries >= policy.stop_hook.max_retries {
        return StopOutput::allow();
    }

    let fast = match lint_diff_fast(&main_root, &repo_root, &policy, None, None) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("anvil hook stop: fast lint error: {e}");
            return StopOutput::allow();
        }
    };
    if !fast.is_clean() {
        state.retries = state.retries.saturating_add(1);
        save_retry_state(&state_key, &state);
        return StopOutput::force_continue(format_fast_lint_failure(&fast));
    }

    if policy.stop_hook.mode == StopHookMode::Verify && fast.files_checked > 0 {
        let already_clean = verify_status(&main_root, None)
            .map(|r| r.clean_stamp)
            .unwrap_or(false);
        if !already_clean {
            match verify_run(
                &main_root,
                VerifyOptions {
                    profile: policy.stop_hook.profile,
                    ..Default::default()
                },
            ) {
                Ok(report) if !report.clean_stamp => {
                    state.retries = state.retries.saturating_add(1);
                    save_retry_state(&state_key, &state);
                    return StopOutput::force_continue(format_verify_failure(&report));
                }
                Err(e) => {
                    eprintln!("anvil hook stop: verify error: {e}");
                    return StopOutput::allow();
                }
                Ok(_) => {}
            }
        }
    }

    state.retries = 0;
    state.last_clean_fp = fp;
    save_retry_state(&state_key, &state);
    StopOutput::allow()
}

fn repo_uses_anvil(repo_root: &Path, main_root: &Path) -> bool {
    repo_root.join("anvil.json").symlink_metadata().is_ok()
        || main_root.join("anvil.json").symlink_metadata().is_ok()
        || main_root.join(".anvil").symlink_metadata().is_ok()
}

fn load_effective_policy(repo_root: &Path, main_root: &Path) -> Result<Option<RepoPolicy>> {
    if let Some(p) = load_repo_policy(repo_root)? {
        return Ok(Some(p));
    }
    if main_root != repo_root {
        return Ok(load_repo_policy(main_root)?);
    }
    Ok(None)
}

fn first_str_arg<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    let obj = args.as_object()?;
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return Some(s);
        }
    }
    None
}

fn format_fast_lint_failure(report: &anvil_verify::FastLintReport) -> String {
    let total = report.policy_violations.len() + report.test_lint_violations.len();
    let mut lines = vec![format!(
        "Anvil Stop Check found {total} policy/test-quality violation(s):"
    )];
    for v in report.policy_violations.iter().take(8) {
        lines.push(format!(
            "- {}:{} [{}] {} — {}",
            v.file, v.line, v.rule_id, v.detail, v.remediation
        ));
    }
    for v in report.test_lint_violations.iter().take(8) {
        lines.push(format!(
            "- {}:{} [anti-tautology] {}",
            v.file, v.line, v.detail
        ));
    }
    lines.push("Fix these violations before finishing.".to_string());
    lines.join("\n")
}

fn format_verify_failure(report: &anvil_verify::VerifyReport) -> String {
    let mut lines = vec!["Anvil Stop Verify failed:".to_string()];
    if let Some(ref b) = report.blocker {
        lines.push(format!(
            "- {}: {} ({})",
            b.condition, b.evidence, b.action_needed
        ));
    }
    for diag in report.checks.diagnostics.iter().take(5) {
        lines.push(format!("- {diag}"));
    }
    lines.push("Fix the verification failure before finishing.".to_string());
    lines.join("\n")
}

/// Fast fingerprint combining `HEAD`, `git status --porcelain`, and dirty file metadata.
fn quick_repo_fingerprint(repo_root: &Path) -> String {
    let head = try_head_sha(repo_root).ok().flatten().unwrap_or_default();
    let Ok(out) = run_git_raw(repo_root, &["status", "--porcelain=v1", "-uall"]) else {
        return String::new();
    };
    if !out.status.success() {
        return String::new();
    }
    let porcelain = String::from_utf8_lossy(&out.stdout);
    let mut h = fnv1a64_init();
    h = fnv1a64_update(h, head.as_bytes());
    h = fnv1a64_update(h, b"\0");
    h = fnv1a64_update(h, porcelain.as_bytes());
    for line in porcelain.lines().take(256) {
        let raw_rel = line.get(3..).unwrap_or("").trim();
        let rel = raw_rel
            .rsplit_once(" -> ")
            .map(|(_, r)| r)
            .unwrap_or(raw_rel);
        if rel.is_empty() {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(repo_root.join(rel)) {
            h = fnv1a64_update(h, &meta.len().to_le_bytes());
            if let Ok(mtime) = meta.modified()
                && let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH)
            {
                h = fnv1a64_update(h, &dur.as_nanos().to_le_bytes());
            }
        }
    }
    format!("{h:016x}")
}

fn fnv1a64_init() -> u64 {
    0xcbf29ce484222325
}

fn fnv1a64_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn retry_state_key(conversation_id: &str, repo_root: &Path) -> String {
    let mut h = fnv1a64_init();
    h = fnv1a64_update(h, conversation_id.as_bytes());
    h = fnv1a64_update(h, b"\0");
    h = fnv1a64_update(h, repo_root.to_string_lossy().as_bytes());
    format!("{h:016x}")
}

fn retry_state_dir() -> Option<PathBuf> {
    let base = if let Some(rt) = env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        PathBuf::from(rt).join("anvil-hooks")
    } else {
        let user_raw = env::var("USER")
            .or_else(|_| env::var("USERNAME"))
            .unwrap_or_else(|_| "user".to_string());
        let user_clean: String = user_raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .take(32)
            .collect();
        let tag = if user_clean.is_empty() {
            "user"
        } else {
            &user_clean
        };
        env::temp_dir().join(format!("anvil-hooks-{tag}"))
    };

    if reject_if_symlink(&base, "anvil hook state dir")
        .ok()?
        .is_none()
    {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut b = fs::DirBuilder::new();
            b.mode(0o700);
            b.create(&base).ok()?;
        }
        #[cfg(not(unix))]
        fs::create_dir_all(&base).ok()?;
    }

    // Refuse shared or world-writable directories in /tmp to prevent symlink/state tampering.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(&base).ok()?;
        if !meta.is_dir() || (meta.permissions().mode() & 0o077) != 0 {
            return None;
        }
    }
    Some(base)
}

fn load_retry_state(key: &str) -> Option<StopRetryState> {
    let path = retry_state_dir()?.join(format!("{key}.json"));
    let raw = read_bounded_file(&path, MAX_STATE_FILE_BYTES, "hook retry state").ok()??;
    serde_json::from_str(&raw).ok()
}

fn save_retry_state(key: &str, state: &StopRetryState) {
    let Some(dir) = retry_state_dir() else {
        return;
    };
    let path = dir.join(format!("{key}.json"));
    if reject_if_symlink(&path, "hook retry state").is_err() {
        return;
    }
    if let Ok(bytes) = serde_json::to_vec(state) {
        let _ = write_atomic(&path, &bytes, true);
    }
}
