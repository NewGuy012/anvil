use std::fs;
use std::path::{Component, Path, PathBuf};

use anvil_intent::{IntentStore, TaskStatus, UpdateTaskInput};
use chrono::{DateTime, Utc};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::git_ops::{git_status_snapshot, run_git_raw, run_git_stdout, validate_git_ref};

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
    if task_id.is_empty()
        || !task_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(GitError::InvalidPath(
            task_id.to_string(),
            "task_id must contain only [A-Za-z0-9._-]".to_string(),
        ));
    }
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
    fs::write(lease_file(workspace_root, task_id), lease_json)?;

    let rel_wt = format!(".anvil/worktrees/{task_id}");
    let next_status = if task.status == TaskStatus::Open {
        Some(TaskStatus::InProgress)
    } else {
        None
    };

    store.update_task(UpdateTaskInput {
        id: task_id.to_string(),
        status: next_status,
        worktree_path: Some(Some(rel_wt)),
        branch: Some(Some(branch)),
        owned_paths: if owned_paths.is_empty() {
            None
        } else {
            Some(owned_paths)
        },
        ..Default::default()
    })?;

    Ok(lease)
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

    if lease.worktree_path.exists() {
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

/// Audits all dirty/untracked/staged files inside the worktree against the task's `owned_paths` lease.
pub fn audit_worktree_leases(workspace_root: impl AsRef<Path>, task_id: &str) -> Result<Vec<String>> {
    let lease = get_lease(workspace_root.as_ref(), task_id)?;
    let snapshot = git_status_snapshot(&lease.worktree_path)?;
    let dirty = snapshot.dirty_paths();

    if lease.owned_paths.is_empty() {
        return Ok(dirty);
    }

    let globset = build_globset(&lease.owned_paths)?;
    for path in &dirty {
        let norm = path.replace('\\', "/");
        if !globset.is_match(&norm) {
            return Err(GitError::PathLeaseViolation {
                task_id: task_id.to_string(),
                path: norm,
                owned_paths: lease.owned_paths,
            });
        }
    }
    Ok(dirty)
}

fn build_globset(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        builder.add(Glob::new(pat)?);
    }
    Ok(builder.build()?)
}

fn normalize_rel_path(worktree_root: &Path, candidate: &Path) -> Result<PathBuf> {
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

    // Check existing ancestor symlink safety inside worktree.
    let canon_root = fs::canonicalize(worktree_root)?;
    let full = worktree_root.join(&clean);
    let mut probe = full.as_path();
    while !probe.exists() {
        match probe.parent() {
            Some(p) => probe = p,
            None => break,
        }
    }
    if probe.exists() {
        let canon_probe = fs::canonicalize(probe)?;
        if !canon_probe.starts_with(&canon_root) {
            return Err(GitError::InvalidPath(
                candidate.display().to_string(),
                "symlink escapes worktree root".to_string(),
            ));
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
