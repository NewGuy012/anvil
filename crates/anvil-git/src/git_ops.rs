use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anvil_intent::validate_safe_token;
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

/// Runs `git` with `args` in `cwd` and returns the raw `Output`.
pub fn run_git_raw(cwd: &Path, args: &[&str]) -> Result<Output> {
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

/// Validates a Git ref token against empty strings, leading `-`, NUL bytes, and whitespace.
pub fn validate_git_ref(r: &str) -> Result<()> {
    validate_safe_token("git ref", r).map_err(|e| GitError::GitCommand(e.to_string()))
}

/// Finds the enclosing Git repository or worktree root using filesystem ancestor checks (zero subprocesses).
pub fn find_git_root_fast(start: &Path) -> Option<PathBuf> {
    let mut cur = start;
    while !cur.is_dir() {
        cur = cur.parent()?;
    }
    for anc in cur.ancestors() {
        if fs::symlink_metadata(anc.join(".git")).is_ok() {
            return Some(anc.to_path_buf());
        }
    }
    None
}

/// Resolves the main repository root when `repo_root` is an `.anvil/worktrees/<task_id>` checkout.
pub fn main_workspace_for_git_root(repo_root: &Path) -> PathBuf {
    let norm = repo_root.to_string_lossy().replace('\\', "/");
    if let Some((prefix, _)) = norm.rsplit_once("/.anvil/worktrees/")
        && !prefix.is_empty()
    {
        return PathBuf::from(prefix);
    }
    repo_root.to_path_buf()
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

/// Outcome and churn telemetry computed over recent Git history.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHealthMetrics {
    pub window_days: u64,
    pub commits_analyzed: usize,
    pub reverts: usize,
    pub revert_rate_pct: f64,
    pub fix_forward_48h: usize,
    pub fix_forward_rate_pct: f64,
    pub insertions: usize,
    pub deletions: usize,
    pub net_loc: isize,
}

struct CommitHealthRow {
    ts: i64,
    subject: String,
    insertions: usize,
    deletions: usize,
    files: Vec<String>,
}

/// Computes revert rate, 48h fix-forward churn, and net LOC over the last `window_days` of `HEAD`.
pub fn git_health_metrics(
    repo_path: impl AsRef<Path>,
    window_days: u64,
) -> Result<GitHealthMetrics> {
    let repo = repo_path.as_ref();
    if try_head_sha(repo)?.is_none() {
        return Ok(GitHealthMetrics {
            window_days,
            ..Default::default()
        });
    }

    let log_out = run_git_raw(
        repo,
        &[
            "log",
            "--first-parent",
            "--no-renames",
            "-n",
            "500",
            "--format=@@ANVIL@@%H%x09%ct%x09%s",
            "--numstat",
        ],
    )?;
    if !log_out.status.success() {
        return Err(GitError::GitCommand(
            String::from_utf8_lossy(&log_out.stderr).trim().to_string(),
        ));
    }

    let stdout = String::from_utf8_lossy(&log_out.stdout);
    let mut rows = Vec::new();
    let mut current: Option<CommitHealthRow> = None;

    for raw_line in stdout.lines() {
        if let Some(header) = raw_line.strip_prefix("@@ANVIL@@") {
            if let Some(prev) = current.take() {
                rows.push(prev);
            }
            let mut parts = header.splitn(3, '\t');
            let _sha = parts.next();
            let ts = parts
                .next()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let subject = parts.next().unwrap_or("").to_string();
            current = Some(CommitHealthRow {
                ts,
                subject,
                insertions: 0,
                deletions: 0,
                files: Vec::new(),
            });
        } else if let Some(ref mut cur) = current {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut cols = raw_line.splitn(3, '\t');
            let (Some(ins_s), Some(del_s), Some(path_s)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            cur.insertions += ins_s.parse::<usize>().unwrap_or(0);
            cur.deletions += del_s.parse::<usize>().unwrap_or(0);
            if !path_s.is_empty() {
                cur.files.push(path_s.to_string());
            }
        }
    }
    if let Some(last) = current.take() {
        rows.push(last);
    }

    if rows.is_empty() {
        return Ok(GitHealthMetrics {
            window_days,
            ..Default::default()
        });
    }

    let cutoff_ts = if window_days == 0 {
        i64::MIN
    } else {
        let window_secs = i64::try_from(window_days.saturating_mul(86_400)).unwrap_or(i64::MAX);
        rows[0].ts.saturating_sub(window_secs)
    };
    rows.retain(|r| r.ts >= cutoff_ts);

    let commits_analyzed = rows.len();
    let mut reverts = 0usize;
    let mut insertions = 0usize;
    let mut deletions = 0usize;
    let mut fix_forward_48h = 0usize;
    let mut last_file_ts: HashMap<String, i64> = HashMap::new();

    for row in rows.iter().rev() {
        insertions += row.insertions;
        deletions += row.deletions;

        let lower = row.subject.to_ascii_lowercase();
        let is_revert = lower.starts_with("revert \"")
            || lower.starts_with("revert:")
            || lower.contains("this reverts commit");
        if is_revert {
            reverts += 1;
        }

        let is_fix_msg = lower == "fix"
            || lower.starts_with("fix:")
            || lower.starts_with("fix(")
            || lower.starts_with("fix ")
            || lower.starts_with("hotfix")
            || lower.starts_with("fixup!")
            || lower.starts_with("bugfix");
        let touched_recently = row.files.iter().any(|f| {
            last_file_ts.get(f).is_some_and(|prev| {
                row.ts
                    .checked_sub(*prev)
                    .is_some_and(|delta| (0..=172_800).contains(&delta))
            })
        });
        if is_fix_msg && touched_recently {
            fix_forward_48h += 1;
        }
        for f in &row.files {
            last_file_ts.insert(f.clone(), row.ts);
        }
    }

    let denom = commits_analyzed.max(1) as f64;
    Ok(GitHealthMetrics {
        window_days,
        commits_analyzed,
        reverts,
        revert_rate_pct: (reverts as f64 / denom) * 100.0,
        fix_forward_48h,
        fix_forward_rate_pct: (fix_forward_48h as f64 / denom) * 100.0,
        insertions,
        deletions,
        net_loc: insertions as isize - deletions as isize,
    })
}
