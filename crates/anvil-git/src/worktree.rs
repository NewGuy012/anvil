use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anvil_intent::{
    AttentionState, CompiledMarkdownGuard, GlobMatcher, IntentStore, RepoPolicy, TaskStatus,
    Timestamp, UpdateTaskInput, lexical_clean, load_repo_policy, read_bounded_file,
    reject_if_symlink, safe_rel_path, validate_task_id, write_atomic,
};
use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::git_ops::{
    GitStatusSnapshot, default_base_ref, git_status_snapshot, run_git_raw, run_git_stdout,
    validate_git_ref,
};

/// Lease binding a task to a worktree directory and optional `owned_paths` allowlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeLease {
    pub task_id: String,
    pub worktree_name: String,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub owned_paths: Vec<String>,
    pub created_at: Timestamp,
}

const MAX_LEASE_BYTES: usize = 64_000;

fn leases_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".anvil").join("leases")
}

fn lease_file(workspace_root: &Path, task_id: &str) -> PathBuf {
    leases_dir(workspace_root).join(format!("{task_id}.json"))
}

fn worktrees_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".anvil").join("worktrees")
}

/// Creates an isolated Git worktree under `.anvil/worktrees/<task_id>` with optional `owned_paths` leases.
pub fn worktree_open(
    workspace_root: impl AsRef<Path>,
    task_id: &str,
    branch_name: Option<&str>,
    owned_paths: Vec<String>,
    base_ref: Option<&str>,
) -> Result<WorktreeLease> {
    let workspace_root = workspace_root.as_ref();
    let store = IntentStore::open(workspace_root)?;
    let task = store.get_task(task_id)?;

    validate_task_id(task_id)?;
    let wt_dir = worktrees_dir(workspace_root);
    let l_dir = leases_dir(workspace_root);
    reject_if_symlink(&workspace_root.join(".anvil"), ".anvil directory")?;
    reject_if_symlink(&wt_dir, "worktrees directory")?;
    reject_if_symlink(&l_dir, "leases directory")?;
    fs::create_dir_all(&wt_dir)?;
    fs::create_dir_all(&l_dir)?;

    let wt_path = wt_dir.join(task_id);
    if fs::symlink_metadata(&wt_path).is_ok() {
        return Err(GitError::WorktreeExists(task_id.to_string()));
    }

    // Validate glob patterns upfront before modifying git or DB state.
    GlobMatcher::compile(&owned_paths)?;

    let branch = branch_name
        .map(str::to_string)
        .unwrap_or_else(|| format!("anvil/{task_id}"));
    validate_git_ref(&branch)?;
    if let Some(r) = base_ref {
        validate_git_ref(r)?;
    }

    let base_commit = match base_ref {
        Some(r) => run_git_stdout(
            workspace_root,
            &["rev-parse", "--verify", &format!("{r}^{{commit}}")],
        )?,
        None => run_git_stdout(workspace_root, &["rev-parse", "--verify", "HEAD^{commit}"])?,
    };

    let branch_ref = format!("refs/heads/{branch}");
    let branch_exists = run_git_raw(
        workspace_root,
        &["show-ref", "--verify", "--quiet", &branch_ref],
    )?
    .status
    .success();

    let wt_path_str = wt_path.to_string_lossy().into_owned();
    if branch_exists {
        run_git_stdout(workspace_root, &["worktree", "add", &wt_path_str, &branch])?;
    } else {
        run_git_stdout(
            workspace_root,
            &["worktree", "add", "-b", &branch, &wt_path_str, &base_commit],
        )?;
    }

    let rel_wt = format!(".anvil/worktrees/{task_id}");
    let stored_lease = WorktreeLease {
        task_id: task_id.to_string(),
        worktree_name: task_id.to_string(),
        worktree_path: PathBuf::from(&rel_wt),
        branch: branch.clone(),
        owned_paths: owned_paths.clone(),
        created_at: Timestamp::now(),
    };
    let lease = WorktreeLease {
        worktree_path: wt_path.clone(),
        ..stored_lease.clone()
    };

    let lease_json = serde_json::to_string_pretty(&stored_lease)?;
    let lf = lease_file(workspace_root, task_id);
    if let Err(err) = write_atomic(&lf, lease_json.as_bytes(), false).map_err(GitError::from) {
        cleanup_failed_worktree(workspace_root, &wt_path, &branch, !branch_exists);
        return Err(err);
    }

    let next_status = if task.status == TaskStatus::Open {
        Some(TaskStatus::InProgress)
    } else {
        None
    };

    if let Err(err) = store.update_task(UpdateTaskInput {
        id: task_id.to_string(),
        status: next_status,
        worktree_path: Some(Some(rel_wt)),
        branch: Some(Some(branch.clone())),
        owned_paths: if owned_paths.is_empty() {
            None
        } else {
            Some(owned_paths)
        },
        ..Default::default()
    }) {
        let _ = fs::remove_file(&lf);
        cleanup_failed_worktree(workspace_root, &wt_path, &branch, !branch_exists);
        return Err(err.into());
    }

    Ok(lease)
}

fn cleanup_failed_worktree(
    workspace_root: &Path,
    wt_path: &Path,
    branch: &str,
    delete_branch: bool,
) {
    let wt_str = wt_path.to_string_lossy().into_owned();
    let _ = run_git_raw(workspace_root, &["worktree", "remove", "--force", &wt_str]);
    if wt_path.exists() {
        let _ = fs::remove_dir_all(wt_path);
    }
    let _ = run_git_raw(workspace_root, &["worktree", "prune"]);
    if delete_branch {
        let _ = run_git_raw(workspace_root, &["branch", "-D", branch]);
    }
}

/// Lists all recorded worktree leases under `.anvil/leases/`.
pub fn worktree_list(workspace_root: impl AsRef<Path>) -> Result<Vec<WorktreeLease>> {
    let root = workspace_root.as_ref();
    let dir = leases_dir(root);
    if reject_if_symlink(&dir, "leases directory")?.is_none() {
        return Ok(Vec::new());
    }
    let mut leases = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Some(content) = read_bounded_file(&path, MAX_LEASE_BYTES, "worktree lease")? else {
            continue;
        };
        let lease: WorktreeLease = serde_json::from_str(&content)?;
        leases.push(resolve_lease_path(root, lease)?);
    }
    leases.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    Ok(leases)
}

/// Loads a single worktree lease by task ID.
pub fn get_lease(workspace_root: impl AsRef<Path>, task_id: &str) -> Result<WorktreeLease> {
    let root = workspace_root.as_ref();
    validate_task_id(task_id)?;
    reject_if_symlink(&leases_dir(root), "leases directory")?;
    let lf = lease_file(root, task_id);
    let Some(content) = read_bounded_file(&lf, MAX_LEASE_BYTES, "worktree lease")? else {
        return Err(GitError::WorktreeNotFound(task_id.to_string()));
    };
    let lease: WorktreeLease = serde_json::from_str(&content)?;
    resolve_lease_path(root, lease)
}

fn resolve_lease_path(workspace_root: &Path, mut lease: WorktreeLease) -> Result<WorktreeLease> {
    validate_task_id(&lease.task_id)?;
    let wt_dir = worktrees_dir(workspace_root);
    reject_if_symlink(&workspace_root.join(".anvil"), ".anvil directory")?;
    reject_if_symlink(&wt_dir, "worktrees directory")?;
    let resolved = if lease.worktree_path.is_relative() {
        workspace_root.join(&lease.worktree_path)
    } else {
        lease.worktree_path.clone()
    };
    let clean_wt_dir = lexical_clean(&wt_dir);
    let clean_resolved = lexical_clean(&resolved);
    let Ok(rel_wt) = clean_resolved.strip_prefix(&clean_wt_dir) else {
        return Err(GitError::InvalidPath(
            resolved.display().to_string(),
            "worktree path lies outside .anvil/worktrees".to_string(),
        ));
    };
    if rel_wt.as_os_str().is_empty() {
        return Err(GitError::InvalidPath(
            resolved.display().to_string(),
            "worktree path lies outside .anvil/worktrees".to_string(),
        ));
    }
    let mut cursor = wt_dir;
    for comp in rel_wt.components() {
        cursor.push(comp);
        if reject_if_symlink(&cursor, "worktree path")?.is_none() {
            break;
        }
    }
    lease.worktree_path = clean_resolved;
    Ok(lease)
}

/// Closes and prunes an `anvil` worktree and removes its lease metadata.
pub fn worktree_close(
    workspace_root: impl AsRef<Path>,
    task_id: &str,
    delete_branch: bool,
) -> Result<()> {
    let workspace_root = workspace_root.as_ref();
    let lease = get_lease(workspace_root, task_id)?;

    let wt_dir = worktrees_dir(workspace_root);
    if let Ok(meta) = fs::symlink_metadata(&lease.worktree_path) {
        if meta.file_type().is_symlink() {
            return Err(GitError::InvalidPath(
                lease.worktree_path.display().to_string(),
                "worktree path cannot be a symlink".to_string(),
            ));
        }
        let canon_wt_dir = fs::canonicalize(&wt_dir)?;
        let canon_wt = fs::canonicalize(&lease.worktree_path)?;
        if !canon_wt.starts_with(&canon_wt_dir) || canon_wt == canon_wt_dir {
            return Err(GitError::InvalidPath(
                lease.worktree_path.display().to_string(),
                "worktree path lies outside .anvil/worktrees".to_string(),
            ));
        }
        let wt_str = lease.worktree_path.to_string_lossy().into_owned();
        let _ = run_git_raw(workspace_root, &["worktree", "remove", "--force", &wt_str]);
        if lease.worktree_path.exists() {
            fs::remove_dir_all(&lease.worktree_path)?;
        }
    }
    let _ = run_git_raw(workspace_root, &["worktree", "prune"]);

    if delete_branch && validate_git_ref(&lease.branch).is_ok() {
        let _ = run_git_raw(workspace_root, &["branch", "-D", &lease.branch]);
    }

    let lf = lease_file(workspace_root, task_id);
    if lf.exists() {
        fs::remove_file(lf)?;
    }

    let store = IntentStore::open(workspace_root)?;
    if store.get_task(task_id).is_ok() {
        store.update_task(UpdateTaskInput {
            id: task_id.to_string(),
            worktree_path: Some(None),
            ..Default::default()
        })?;
    }
    Ok(())
}

/// Precompiled path matcher for a `WorktreeLease`.
pub struct LeaseMatcher<'a> {
    lease: &'a WorktreeLease,
    globs: Option<GlobMatcher>,
}

impl WorktreeLease {
    /// Compiles this lease's `owned_paths` glob matcher once for repeated path checks.
    pub fn compile_matcher(&self) -> Result<LeaseMatcher<'_>> {
        let globs = (!self.owned_paths.is_empty())
            .then(|| GlobMatcher::compile(&self.owned_paths))
            .transpose()?;
        Ok(LeaseMatcher { lease: self, globs })
    }
}

impl LeaseMatcher<'_> {
    /// Validates `candidate_path` against this worktree root and `owned_paths` allowlist.
    pub fn check_path(&self, candidate_path: impl AsRef<Path>) -> Result<PathBuf> {
        let rel = normalize_rel_path(&self.lease.worktree_path, candidate_path.as_ref())?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if self.globs.as_ref().is_some_and(|g| !g.is_match(&rel_str)) {
            return Err(GitError::PathLeaseViolation {
                task_id: self.lease.task_id.clone(),
                path: rel_str,
                owned_paths: self.lease.owned_paths.clone(),
            });
        }
        Ok(self.lease.worktree_path.join(rel))
    }
}

/// Checks whether a candidate path is allowed under the task's `owned_paths` lease, returning its safe absolute path.
pub fn check_path_lease(
    workspace_root: impl AsRef<Path>,
    task_id: &str,
    candidate_path: impl AsRef<Path>,
) -> Result<PathBuf> {
    let lease = get_lease(workspace_root.as_ref(), task_id)?;
    lease.compile_matcher()?.check_path(candidate_path)
}

/// Resolves the target execution root for `task_id` (open worktree if active, else `workspace_root`).
pub fn resolve_task_root(workspace_root: &Path, task_id: Option<&str>) -> PathBuf {
    match task_id {
        Some(tid) => match get_lease(workspace_root, tid) {
            Ok(lease) if lease.worktree_path.exists() => lease.worktree_path,
            _ => workspace_root.to_path_buf(),
        },
        None => workspace_root.to_path_buf(),
    }
}

/// Audits an already-fetched `GitStatusSnapshot` against a worktree lease's `owned_paths`.
pub fn audit_snapshot_against_lease(
    lease: &WorktreeLease,
    snapshot: &GitStatusSnapshot,
) -> Result<Vec<String>> {
    let dirty = snapshot.dirty_paths();
    if lease.owned_paths.is_empty() {
        return Ok(dirty);
    }
    let matcher = GlobMatcher::compile(&lease.owned_paths)?;
    for path in &dirty {
        let norm = path.replace('\\', "/");
        if !matcher.is_match(&norm) {
            return Err(GitError::PathLeaseViolation {
                task_id: lease.task_id.clone(),
                path: norm,
                owned_paths: lease.owned_paths.clone(),
            });
        }
    }
    Ok(dirty)
}

/// Audits all dirty/untracked/staged files inside the worktree against the task's `owned_paths` lease
/// and optional `anvil.json` Markdown/governance policies.
pub fn audit_worktree_leases(
    workspace_root: impl AsRef<Path>,
    task_id: &str,
) -> Result<Vec<String>> {
    let root = workspace_root.as_ref();
    let lease = get_lease(root, task_id)?;
    let snapshot = git_status_snapshot(&lease.worktree_path)?;
    let dirty = audit_snapshot_against_lease(&lease, &snapshot)?;

    let policy = match load_repo_policy(root)? {
        Some(p) => Some(p),
        None => load_repo_policy(&lease.worktree_path)?,
    };
    if let Some(ref pol) = policy {
        let gov_hits = audit_markdown_and_governance(&lease, &snapshot, pol)?;
        if !gov_hits.is_empty()
            && let Ok(store) = IntentStore::open(root)
            && let Ok(task) = store.get_task(task_id)
        {
            let msg = format!("Governance file(s) modified: {}", gov_hits.join(", "));
            if task.attention != AttentionState::NeedsHuman
                || task.attention_msg.as_deref() != Some(msg.as_str())
            {
                let _ = store.flag_task_attention(task_id, AttentionState::NeedsHuman, Some(msg));
            }
        }
    }

    Ok(dirty)
}

fn file_exists_in_head(worktree_root: &Path, norm_rel: &str) -> bool {
    let spec = format!("HEAD:{norm_rel}");
    run_git_raw(worktree_root, &["cat-file", "-e", &spec]).is_ok_and(|out| out.status.success())
}

/// Checks dirty worktree paths against `RepoPolicy.markdown_guard`, rejecting unsolicited new Markdown
/// and returning any modified governance paths.
pub fn audit_markdown_and_governance(
    lease: &WorktreeLease,
    snapshot: &GitStatusSnapshot,
    policy: &RepoPolicy,
) -> Result<Vec<String>> {
    let dirty = snapshot.dirty_paths();
    let untracked: std::collections::BTreeSet<String> = snapshot
        .untracked
        .iter()
        .map(|p| p.replace('\\', "/"))
        .collect();

    if policy.markdown_guard.enabled {
        let guard = CompiledMarkdownGuard::compile(&policy.markdown_guard, &lease.owned_paths)?;
        for path in &dirty {
            let norm = path.replace('\\', "/");
            if guard.is_unsolicited(&norm)
                && (untracked.contains(&norm) || !file_exists_in_head(&lease.worktree_path, &norm))
            {
                return Err(GitError::PolicyViolation {
                    rule: "markdown_guard".to_string(),
                    path: norm,
                    detail: "unsolicited new Markdown file outside allow_new_globs and without an exact path lease".to_string(),
                });
            }
        }
    }

    if policy.markdown_guard.governance_paths.is_empty() {
        return Ok(Vec::new());
    }
    let gov_matcher = GlobMatcher::compile(&policy.markdown_guard.governance_paths)?;
    let mut gov_hits = Vec::new();
    for path in &dirty {
        let norm = path.replace('\\', "/");
        if gov_matcher.is_match(&norm) {
            gov_hits.push(norm);
        }
    }
    Ok(gov_hits)
}

/// Runs a command inside `task_id`'s worktree and optionally enforces `owned_paths` afterwards.
pub fn worktree_exec(
    workspace_root: impl AsRef<Path>,
    task_id: &str,
    command: &[String],
    audit_after: bool,
) -> Result<i32> {
    if command.is_empty() || command[0].trim().is_empty() {
        return Err(GitError::GitCommand(
            "worktree exec requires a command".to_string(),
        ));
    }
    let root = workspace_root.as_ref();
    let lease = get_lease(root, task_id)?;
    if !lease.worktree_path.exists() {
        return Err(GitError::WorktreeNotFound(task_id.to_string()));
    }
    let status = Command::new(&command[0])
        .args(&command[1..])
        .current_dir(&lease.worktree_path)
        .env("ANVIL_TASK_ID", task_id)
        .env("ANVIL_WORKTREE", &lease.worktree_path)
        .status()?;
    if audit_after {
        audit_worktree_leases(root, task_id)?;
    }
    Ok(status.code().unwrap_or(1))
}

/// Prunes missing, completed (`done`/`cancelled`), or merged clean worktrees.
pub fn worktree_prune(workspace_root: impl AsRef<Path>, dry_run: bool) -> Result<Vec<String>> {
    let root = workspace_root.as_ref();
    let store = IntentStore::open_readonly(root)?;
    let base_ref = default_base_ref(root)?;
    let mut pruned = Vec::new();

    for lease in worktree_list(root)? {
        let missing = !lease.worktree_path.exists();
        let is_clean = !missing && git_status_snapshot(&lease.worktree_path).is_ok_and(|s| s.clean);
        let task_closed = store
            .get_task(&lease.task_id)
            .is_ok_and(|t| matches!(t.status, TaskStatus::Done | TaskStatus::Cancelled));
        let branch_merged = is_clean
            && base_ref.as_deref().is_some_and(|base| {
                run_git_raw(root, &["merge-base", "--is-ancestor", &lease.branch, base])
                    .is_ok_and(|out| out.status.success())
            });

        if missing || (is_clean && (task_closed || branch_merged)) {
            if !dry_run {
                worktree_close(root, &lease.task_id, false)?;
            }
            pruned.push(lease.task_id);
        }
    }
    Ok(pruned)
}

pub(crate) fn normalize_rel_path(worktree_root: &Path, candidate: &Path) -> Result<PathBuf> {
    safe_rel_path(worktree_root, candidate)
        .map_err(|e| GitError::InvalidPath(candidate.display().to_string(), e.to_string()))
}

fn canonicalize_with_suffix(path: &Path) -> PathBuf {
    let cleaned = lexical_clean(path);
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = cleaned.as_path();
    loop {
        if let Ok(canon) = fs::canonicalize(cur) {
            let mut out = canon;
            for seg in suffix.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        let Some(name) = cur.file_name() else {
            return cleaned;
        };
        suffix.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return cleaned;
        };
        cur = parent;
    }
}

/// Returns the active `WorktreeLease` and worktree-relative path if `abs_target` lies inside
/// a leased worktree under `workspace_root` (zero subprocesses; fast `None` when no leases exist).
pub fn find_lease_for_path(
    workspace_root: &Path,
    abs_target: &Path,
) -> Result<Option<(WorktreeLease, String)>> {
    if reject_if_symlink(&workspace_root.join(".anvil"), ".anvil directory")?.is_none() {
        return Ok(None);
    }
    let l_dir = leases_dir(workspace_root);
    if reject_if_symlink(&l_dir, "leases directory")?.is_none() || !l_dir.is_dir() {
        return Ok(None);
    }
    let canon_target = canonicalize_with_suffix(abs_target);
    for lease in worktree_list(workspace_root)? {
        let Ok(canon_wt) = fs::canonicalize(&lease.worktree_path) else {
            continue;
        };
        if let Ok(rel) = canon_target.strip_prefix(&canon_wt)
            && !rel.as_os_str().is_empty()
        {
            return Ok(Some((lease, rel.to_string_lossy().replace('\\', "/"))));
        }
    }
    Ok(None)
}
