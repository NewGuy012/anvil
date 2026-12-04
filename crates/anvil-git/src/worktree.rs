use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anvil_intent::{IntentStore, TaskStatus, UpdateTaskInput, validate_task_id, write_atomic};
use chrono::{DateTime, Utc};
use globset::{Glob, GlobSet, GlobSetBuilder};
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
    pub created_at: DateTime<Utc>,
}

fn leases_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".anvil").join("leases")
}

fn lease_file(workspace_root: &Path, task_id: &str) -> PathBuf {
    leases_dir(workspace_root).join(format!("{task_id}.json"))
}

fn worktrees_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".anvil").join("worktrees")
}

fn sanitize_worktree_name(task_id: &str) -> Result<String> {
    validate_task_id(task_id)?;
    Ok(task_id.to_string())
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

    let worktree_name = sanitize_worktree_name(task_id)?;
    let wt_dir = worktrees_dir(workspace_root);
    fs::create_dir_all(&wt_dir)?;
    fs::create_dir_all(leases_dir(workspace_root))?;

    let wt_path = wt_dir.join(&worktree_name);
    if wt_path.exists() {
        return Err(GitError::WorktreeExists(task_id.to_string()));
    }

    // Validate glob patterns upfront before modifying git or DB state.
    build_globset(&owned_paths)?;

    let branch = branch_name
        .map(str::to_string)
        .unwrap_or_else(|| format!("anvil/{task_id}"));
    validate_git_ref(&branch)?;
    if let Some(r) = base_ref {
        validate_git_ref(r)?;
    }

    let base_commit = match base_ref {
        Some(r) => run_git_stdout(workspace_root, &["rev-parse", "--verify", &format!("{r}^{{commit}}")])?,
        None => run_git_stdout(workspace_root, &["rev-parse", "--verify", "HEAD^{commit}"])?,
    };

    let branch_ref = format!("refs/heads/{branch}");
    let branch_exists = run_git_raw(workspace_root, &["show-ref", "--verify", "--quiet", &branch_ref])?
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

    let lease = WorktreeLease {
        task_id: task_id.to_string(),
        worktree_name,
        worktree_path: wt_path.clone(),
        branch: branch.clone(),
        owned_paths: owned_paths.clone(),
        created_at: Utc::now(),
    };

    let lease_json = serde_json::to_string_pretty(&lease)?;
    let lf = lease_file(workspace_root, task_id);
    if let Err(err) = write_atomic(&lf, lease_json.as_bytes(), false).map_err(GitError::from) {
        cleanup_failed_worktree(workspace_root, &wt_path, &branch, !branch_exists);
        return Err(err);
    }

    let rel_wt = format!(".anvil/worktrees/{task_id}");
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

fn cleanup_failed_worktree(workspace_root: &Path, wt_path: &Path, branch: &str, delete_branch: bool) {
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
    let dir = leases_dir(workspace_root.as_ref());
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut leases = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let content = fs::read_to_string(&path)?;
        let lease: WorktreeLease = serde_json::from_str(&content)?;
        leases.push(lease);
    }
    leases.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    Ok(leases)
}

/// Loads a single worktree lease by task ID.
pub fn get_lease(workspace_root: impl AsRef<Path>, task_id: &str) -> Result<WorktreeLease> {
    validate_task_id(task_id)?;
    let lf = lease_file(workspace_root.as_ref(), task_id);
    if !lf.exists() {
        return Err(GitError::WorktreeNotFound(task_id.to_string()));
    }
    let content = fs::read_to_string(lf)?;
    Ok(serde_json::from_str(&content)?)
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

/// Checks whether a candidate path is allowed under the task's `owned_paths` lease, returning its safe absolute path.
pub fn check_path_lease(
    workspace_root: impl AsRef<Path>,
    task_id: &str,
    candidate_path: impl AsRef<Path>,
) -> Result<PathBuf> {
    let lease = get_lease(workspace_root.as_ref(), task_id)?;
    let rel = normalize_rel_path(&lease.worktree_path, candidate_path.as_ref())?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");

    if !lease.owned_paths.is_empty() {
        let globset = build_globset(&lease.owned_paths)?;
        if !globset.is_match(&rel_str) {
            return Err(GitError::PathLeaseViolation {
                task_id: task_id.to_string(),
                path: rel_str,
                owned_paths: lease.owned_paths,
            });
        }
    }

    Ok(lease.worktree_path.join(rel))
}

/// Writes `contents` to `candidate_path` inside the task's worktree ONLY if permitted by `owned_paths`.
pub fn leased_write(
    workspace_root: impl AsRef<Path>,
    task_id: &str,
    candidate_path: impl AsRef<Path>,
    contents: &[u8],
) -> Result<PathBuf> {
    let target = check_path_lease(workspace_root, task_id, candidate_path)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&target, contents)?;
    Ok(target)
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
    let globset = build_globset(&lease.owned_paths)?;
    for path in &dirty {
        let norm = path.replace('\\', "/");
        if !globset.is_match(&norm) {
            return Err(GitError::PathLeaseViolation {
                task_id: lease.task_id.clone(),
                path: norm,
                owned_paths: lease.owned_paths.clone(),
            });
        }
    }
    Ok(dirty)
}

/// Audits all dirty/untracked/staged files inside the worktree against the task's `owned_paths` lease.
pub fn audit_worktree_leases(workspace_root: impl AsRef<Path>, task_id: &str) -> Result<Vec<String>> {
    let lease = get_lease(workspace_root.as_ref(), task_id)?;
    let snapshot = git_status_snapshot(&lease.worktree_path)?;
    audit_snapshot_against_lease(&lease, &snapshot)
}

/// Runs a command inside `task_id`'s worktree and optionally enforces `owned_paths` afterwards.
pub fn worktree_exec(
    workspace_root: impl AsRef<Path>,
    task_id: &str,
    command: &[String],
    audit_after: bool,
) -> Result<i32> {
    if command.is_empty() || command[0].trim().is_empty() {
        return Err(GitError::GitCommand("worktree exec requires a command".to_string()));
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
        let is_clean = !missing
            && git_status_snapshot(&lease.worktree_path).is_ok_and(|s| s.clean);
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

fn build_globset(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        builder.add(Glob::new(pat)?);
    }
    Ok(builder.build()?)
}

pub(crate) fn normalize_rel_path(worktree_root: &Path, candidate: &Path) -> Result<PathBuf> {
    let raw_rel = if candidate.is_absolute() {
        let canon_root = fs::canonicalize(worktree_root)?;
        let candidate_clean = lexical_clean(candidate);
        candidate_clean
            .strip_prefix(&canon_root)
            .or_else(|_| candidate_clean.strip_prefix(worktree_root))
            .map(Path::to_path_buf)
            .map_err(|_| {
                GitError::InvalidPath(
                    candidate.display().to_string(),
                    "absolute path lies outside worktree root".to_string(),
                )
            })?
    } else {
        candidate.to_path_buf()
    };

    let mut clean = PathBuf::new();
    for comp in raw_rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => clean.push(seg),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(GitError::InvalidPath(
                    candidate.display().to_string(),
                    "path traversal outside worktree is forbidden".to_string(),
                ));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(GitError::InvalidPath(
            candidate.display().to_string(),
            "empty target path".to_string(),
        ));
    }

    // Reject live or dangling symlinks along every existing component inside the worktree.
    let canon_root = fs::canonicalize(worktree_root)?;
    let mut cursor = canon_root.clone();
    for comp in clean.components() {
        cursor.push(comp);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(GitError::InvalidPath(
                    candidate.display().to_string(),
                    "symlinks are forbidden inside leased paths".to_string(),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }

    Ok(clean)
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}
