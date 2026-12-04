use std::collections::BTreeSet;
use std::path::Path;

use git2::{DiffFormat, DiffOptions, Repository, StatusOptions};
use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Structured snapshot of `git status` at a repository or worktree root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatusSnapshot {
    pub branch: Option<String>,
    pub head_sha: Option<String>,
    pub clean: bool,
    pub staged: Vec<String>,
    pub modified: Vec<String>,
    pub untracked: Vec<String>,
    pub conflicted: Vec<String>,
}

impl GitStatusSnapshot {
    /// Returns the deduplicated list of all non-clean file paths in the working tree/index.
    pub fn dirty_paths(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for p in self
            .staged
            .iter()
            .chain(self.modified.iter())
            .chain(self.untracked.iter())
            .chain(self.conflicted.iter())
        {
            set.insert(p.clone());
        }
        set.into_iter().collect()
    }
}

/// Returns the current `HEAD` commit SHA, or `None` if `HEAD` is unborn.
pub fn try_head_sha(repo_path: impl AsRef<Path>) -> Result<Option<String>> {
    let repo = Repository::discover(repo_path.as_ref())?;
    match repo.head() {
        Ok(head) => Ok(head.peel_to_commit().ok().map(|c| c.id().to_string())),
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch || e.code() == git2::ErrorCode::NotFound => {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

/// Returns the current `HEAD` commit SHA, failing if `HEAD` cannot be resolved.
pub fn current_head_sha(repo_path: impl AsRef<Path>) -> Result<String> {
    let repo = Repository::discover(repo_path.as_ref())?;
    let head = repo.head()?;
    let commit = head.peel_to_commit()?;
    Ok(commit.id().to_string())
}

/// Inspects `git status` via `libgit2` for the repository or worktree at `repo_path`.
pub fn git_status_snapshot(repo_path: impl AsRef<Path>) -> Result<GitStatusSnapshot> {
    let repo = Repository::discover(repo_path.as_ref())?;
    let head_ref = repo.head().ok();
    let branch = head_ref.as_ref().and_then(|r| {
        if r.is_branch() {
            r.shorthand().ok().map(str::to_string)
        } else {
            None
        }
    });
    let head_sha = head_ref
        .as_ref()
        .and_then(|r| r.peel_to_commit().ok().map(|c| c.id().to_string()));

    let mut opts = StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false)
        .renames_head_to_index(true);

    let statuses = repo.statuses(Some(&mut opts))?;
    let mut staged = Vec::new();
    let mut modified = Vec::new();
    let mut untracked = Vec::new();
    let mut conflicted = Vec::new();

    for entry in statuses.iter() {
        let Ok(path) = entry.path().map(str::to_string) else {
            continue;
        };
        let st = entry.status();
        if st.is_conflicted() {
            conflicted.push(path.clone());
        }
        if st.intersects(
            git2::Status::INDEX_NEW
                | git2::Status::INDEX_MODIFIED
                | git2::Status::INDEX_DELETED
                | git2::Status::INDEX_RENAMED
                | git2::Status::INDEX_TYPECHANGE,
        ) {
            staged.push(path.clone());
        }
        if st.intersects(
            git2::Status::WT_MODIFIED
                | git2::Status::WT_DELETED
                | git2::Status::WT_RENAMED
                | git2::Status::WT_TYPECHANGE,
        ) {
            modified.push(path.clone());
        }
        if st.is_wt_new() {
            untracked.push(path);
        }
    }

    let clean = staged.is_empty()
        && modified.is_empty()
        && untracked.is_empty()
        && conflicted.is_empty();

    Ok(GitStatusSnapshot {
        branch,
        head_sha,
        clean,
        staged,
        modified,
        untracked,
        conflicted,
    })
}

/// Resolves the repository's default integration branch (`main`, `master`, etc.) if present.
pub fn default_base_ref(repo_path: impl AsRef<Path>) -> Result<Option<String>> {
    let repo = Repository::discover(repo_path.as_ref())?;
    for candidate in ["main", "master", "origin/main", "origin/master"] {
        if repo.revparse_single(candidate).is_ok() {
            return Ok(Some(candidate.to_string()));
        }
    }
    if repo.head().is_ok() {
        return Ok(Some("HEAD".to_string()));
    }
    Ok(None)
}

/// Summary of changed files and unified diff relative to `base_ref` (including uncommitted changes if `include_workdir` is true).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffSummary {
    pub base_ref: String,
    pub head_sha: Option<String>,
    pub changed_files: Vec<String>,
    pub insertions: usize,
    pub deletions: usize,
    pub unified_diff: String,
}

/// Computes diff summary between `base_ref` (or `default_base_ref`) and `HEAD` (or working tree).
pub fn compute_diff(
    repo_path: impl AsRef<Path>,
    base_ref: Option<&str>,
    include_workdir: bool,
) -> Result<DiffSummary> {
    let repo = Repository::discover(repo_path.as_ref())?;
    let head_sha = try_head_sha(repo_path.as_ref())?;
    let resolved_base = match base_ref {
        Some(r) => r.to_string(),
        None => default_base_ref(repo_path.as_ref())?.unwrap_or_else(|| "HEAD".to_string()),
    };

    let base_tree = repo
        .revparse_single(&resolved_base)
        .ok()
        .and_then(|obj| obj.peel_to_tree().ok());
    let head_tree = repo
        .head()
        .ok()
        .and_then(|h| h.peel_to_tree().ok());

    let mut diff_opts = DiffOptions::new();
    diff_opts.include_untracked(include_workdir);
    diff_opts.recurse_untracked_dirs(include_workdir);

    let diff = if include_workdir {
        repo.diff_tree_to_workdir_with_index(base_tree.as_ref(), Some(&mut diff_opts))?
    } else {
        repo.diff_tree_to_tree(base_tree.as_ref(), head_tree.as_ref(), Some(&mut diff_opts))?
    };

    let stats = diff.stats()?;
    let insertions = stats.insertions();
    let deletions = stats.deletions();

    let mut changed = BTreeSet::new();
    for delta in diff.deltas() {
        if let Some(p) = delta.new_file().path().or_else(|| delta.old_file().path()) {
            changed.insert(p.to_string_lossy().to_string());
        }
    }

    let mut unified = String::new();
    diff.print(DiffFormat::Patch, |_delta, _hunk, line| {
        match line.origin() {
            '+' | '-' | ' ' => unified.push(line.origin()),
            _ => {}
        }
        if let Ok(s) = std::str::from_utf8(line.content()) {
            unified.push_str(s);
        }
        true
    })?;

    Ok(DiffSummary {
        base_ref: resolved_base,
        head_sha,
        changed_files: changed.into_iter().collect(),
        insertions,
        deletions,
        unified_diff: unified,
    })
}
