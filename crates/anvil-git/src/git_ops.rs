use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Output};

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};

const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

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
        for p in self.all_dirty_iter() {
            set.insert(p.to_string());
        }
        set.into_iter().collect()
    }

    /// Returns the count of unique dirty file paths without allocating String clones.
    pub fn dirty_count(&self) -> usize {
        self.all_dirty_iter().collect::<BTreeSet<&str>>().len()
    }

    fn all_dirty_iter(&self) -> impl Iterator<Item = &str> {
        self.staged
            .iter()
            .chain(self.modified.iter())
            .chain(self.untracked.iter())
            .chain(self.conflicted.iter())
            .map(String::as_str)
    }
}

pub(crate) fn run_git_raw(cwd: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new("git").args(args).current_dir(cwd).output()?)
}

pub(crate) fn run_git_stdout(cwd: &Path, args: &[&str]) -> Result<String> {
    let out = run_git_raw(cwd, args)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(GitError::GitCommand(format!(
            "git {} failed: {}",
            args.join(" "),
            stderr
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub(crate) fn validate_git_ref(r: &str) -> Result<()> {
    if r.is_empty() || r.starts_with('-') || r.contains('\0') {
        return Err(GitError::GitCommand(format!("invalid git ref: '{r}'")));
    }
    Ok(())
}

/// Lists tracked and non-ignored untracked repository files via `git ls-files`.
pub fn git_ls_files(repo_root: impl AsRef<Path>, only_untracked: bool) -> Result<Vec<String>> {
    let mut args = vec!["ls-files", "-z", "--others", "--exclude-standard"];
    if !only_untracked {
        args.push("--cached");
    }
    let out = run_git_raw(repo_root.as_ref(), &args)?;
    if !out.status.success() {
        return Err(GitError::GitCommand(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let mut files: Vec<String> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|b| !b.is_empty())
        .map(|b| String::from_utf8_lossy(b).replace('\\', "/"))
        .collect();
    files.sort();
    Ok(files)
}

fn ensure_git_repo(repo_path: &Path) -> Result<()> {
    run_git_stdout(repo_path, &["rev-parse", "--git-dir"]).map(|_| ())
}

/// Returns the current `HEAD` commit SHA, or `None` if `HEAD` is unborn.
pub fn try_head_sha(repo_path: impl AsRef<Path>) -> Result<Option<String>> {
    let repo = repo_path.as_ref();
    let out = run_git_raw(repo, &["rev-parse", "--verify", "-q", "HEAD"])?;
    if out.status.success() {
        let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Ok(if sha.is_empty() { None } else { Some(sha) });
    }
    ensure_git_repo(repo)?;
    Ok(None)
}

/// Returns the current `HEAD` commit SHA, failing if `HEAD` cannot be resolved.
pub fn current_head_sha(repo_path: impl AsRef<Path>) -> Result<String> {
    run_git_stdout(
        repo_path.as_ref(),
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )
}

/// Inspects `git status` for the repository or worktree at `repo_path`.
pub fn git_status_snapshot(repo_path: impl AsRef<Path>) -> Result<GitStatusSnapshot> {
    let repo = repo_path.as_ref();
    ensure_git_repo(repo)?;
    let head_sha = try_head_sha(repo)?;

    let branch_out = run_git_raw(repo, &["symbolic-ref", "--short", "-q", "HEAD"])?;
    let branch = if branch_out.status.success() {
        let b = String::from_utf8_lossy(&branch_out.stdout)
            .trim()
            .to_string();
        if b.is_empty() { None } else { Some(b) }
    } else {
        None
    };

    let out = run_git_raw(
        repo,
        &[
            "-c",
            "status.relativePaths=false",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
        ],
    )?;
    if !out.status.success() {
        return Err(GitError::GitCommand(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }

    let mut staged = Vec::new();
    let mut modified = Vec::new();
    let mut untracked = Vec::new();
    let mut conflicted = Vec::new();

    let mut parts = out.stdout.split(|b| *b == 0);
    while let Some(raw) = parts.next() {
        if raw.len() < 4 || raw[2] != b' ' {
            continue;
        }
        let x = raw[0] as char;
        let y = raw[1] as char;
        let path = String::from_utf8_lossy(&raw[3..]).into_owned();
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            let _ = parts.next(); // consume original path in `git status -z`
        }

        let is_conflicted = matches!(
            (x, y),
            ('D', 'D')
                | ('A', 'U')
                | ('U', 'D')
                | ('U', 'A')
                | ('D', 'U')
                | ('A', 'A')
                | ('U', 'U')
        );
        if is_conflicted {
            conflicted.push(path);
        } else if x == '?' && y == '?' {
            untracked.push(path);
        } else {
            if !matches!(x, ' ' | '!') {
                staged.push(path.clone());
            }
            if !matches!(y, ' ' | '!') {
                modified.push(path);
            }
        }
    }

    let clean =
        staged.is_empty() && modified.is_empty() && untracked.is_empty() && conflicted.is_empty();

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
    let repo = repo_path.as_ref();
    ensure_git_repo(repo)?;
    for candidate in ["main", "master", "origin/main", "origin/master"] {
        if run_git_raw(repo, &["rev-parse", "--verify", "-q", candidate])?
            .status
            .success()
        {
            return Ok(Some(candidate.to_string()));
        }
    }
    if try_head_sha(repo)?.is_some() {
        return Ok(Some("HEAD".to_string()));
    }
    Ok(None)
}

/// Summary of changed files and unified diff relative to `base_ref`.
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
    let repo = repo_path.as_ref();
    let head_sha = try_head_sha(repo)?;
    let resolved_base = match base_ref {
        Some(r) => {
            validate_git_ref(r)?;
            r.to_string()
        }
        None => default_base_ref(repo)?.unwrap_or_else(|| "HEAD".to_string()),
    };

    if !include_workdir && head_sha.is_none() {
        return Ok(DiffSummary {
            base_ref: resolved_base,
            head_sha: None,
            changed_files: Vec::new(),
            insertions: 0,
            deletions: 0,
            unified_diff: String::new(),
        });
    }

    let base_arg = format!("{resolved_base}^{{tree}}");
    let base_tree_out = run_git_raw(repo, &["rev-parse", "--verify", "-q", &base_arg])?;
    let base_tree = if base_tree_out.status.success() {
        String::from_utf8_lossy(&base_tree_out.stdout)
            .trim()
            .to_string()
    } else {
        EMPTY_TREE_OID.to_string()
    };

    let mut numstat_args = vec!["diff", "--numstat", "-z", &base_tree];
    let mut patch_args = vec!["diff", "--no-color", "--no-ext-diff", &base_tree];
    if !include_workdir {
        numstat_args.push("HEAD");
        patch_args.push("HEAD");
    }

    let numstat_out = run_git_raw(repo, &numstat_args)?;
    if !numstat_out.status.success() {
        return Err(GitError::GitCommand(
            String::from_utf8_lossy(&numstat_out.stderr)
                .trim()
                .to_string(),
        ));
    }

    let mut insertions = 0usize;
    let mut deletions = 0usize;
    let mut changed = BTreeSet::new();

    let mut parts = numstat_out.stdout.split(|b| *b == 0);
    while let Some(rec) = parts.next() {
        if rec.is_empty() {
            continue;
        }
        let line = String::from_utf8_lossy(rec);
        let mut fields = line.splitn(3, '\t');
        let (Some(ins_s), Some(del_s), Some(path_part)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        insertions += ins_s.parse::<usize>().unwrap_or(0);
        deletions += del_s.parse::<usize>().unwrap_or(0);
        let path = if path_part.is_empty() {
            let _old = parts.next();
            parts
                .next()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default()
        } else {
            path_part.to_string()
        };
        if !path.is_empty() {
            changed.insert(path);
        }
    }

    if include_workdir {
        changed.extend(git_ls_files(repo, true)?);
    }

    let patch_out = run_git_raw(repo, &patch_args)?;
    if !patch_out.status.success() {
        return Err(GitError::GitCommand(
            String::from_utf8_lossy(&patch_out.stderr)
                .trim()
                .to_string(),
        ));
    }
    let unified_diff = String::from_utf8_lossy(&patch_out.stdout).into_owned();

    Ok(DiffSummary {
        base_ref: resolved_base,
        head_sha,
        changed_files: changed.into_iter().collect(),
        insertions,
        deletions,
        unified_diff,
    })
}
