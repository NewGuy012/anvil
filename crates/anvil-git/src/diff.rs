use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anvil_intent::{read_bounded_bytes, read_bounded_file, write_atomic};
use serde::{Deserialize, Serialize};

const MAX_DIFF_FILE_BYTES: usize = 4 * 1024 * 1024;

use crate::error::{GitError, Result};
use crate::git_ops::{default_base_ref, git_ls_files, run_git_raw, try_head_sha, validate_git_ref};
use crate::worktree::{check_path_lease, get_lease, normalize_rel_path};

/// Single unified diff hunk with 1-based line coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub header: String,
    pub body: String,
}

/// Parsed per-file diff entry from unified git diff output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub status: char,
    pub hunks: Vec<DiffHunk>,
    pub raw_patch: String,
}

/// Source snippet extracted around a file line range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineSnippet {
    pub file: String,
    pub start_line: u32,
    pub end_line: u32,
    pub lines: Vec<(u32, String)>,
}

/// Parses standard unified `git diff` text into structured `FileDiff` entries.
pub fn parse_unified_diff(diff_text: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut current: Option<FileDiff> = None;
    let mut active_hunk: Option<DiffHunk> = None;

    let flush_hunk = |cur: &mut Option<FileDiff>, hunk: &mut Option<DiffHunk>| {
        if let (Some(file), Some(h)) = (cur.as_mut(), hunk.take()) {
            file.hunks.push(h);
        }
    };
    let flush_file =
        |out: &mut Vec<FileDiff>, cur: &mut Option<FileDiff>, hunk: &mut Option<DiffHunk>| {
            flush_hunk(cur, hunk);
            if let Some(f) = cur.take() {
                out.push(f);
            }
        };

    for line in diff_text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_file(&mut files, &mut current, &mut active_hunk);
            let mut parts = rest.split_whitespace();
            let a_path = parts
                .next()
                .map(|p| p.strip_prefix("a/").unwrap_or(p).to_string());
            let b_path = parts
                .next()
                .map(|p| p.strip_prefix("b/").unwrap_or(p).to_string())
                .unwrap_or_default();
            let mut f = FileDiff {
                path: b_path,
                old_path: a_path,
                status: 'M',
                hunks: Vec::new(),
                raw_patch: String::new(),
            };
            f.raw_patch.push_str(line);
            f.raw_patch.push('\n');
            current = Some(f);
            continue;
        }

        let Some(file) = current.as_mut() else {
            continue;
        };
        file.raw_patch.push_str(line);
        file.raw_patch.push('\n');

        if line.starts_with("new file mode ") || line == "--- /dev/null" {
            file.status = 'A';
            continue;
        }
        if line.starts_with("deleted file mode ") || line == "+++ /dev/null" {
            file.status = 'D';
            continue;
        }
        if let Some(from) = line.strip_prefix("rename from ") {
            file.status = 'R';
            file.old_path = Some(from.trim().to_string());
            continue;
        }
        if let Some(to) = line.strip_prefix("rename to ") {
            file.status = 'R';
            file.path = to.trim().to_string();
            continue;
        }
        if let Some(plus_path) = line.strip_prefix("+++ b/") {
            file.path = plus_path.trim().to_string();
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ ")
            && let Some((old_s, old_c, new_s, new_c)) = parse_hunk_header(rest)
        {
            flush_hunk(&mut current, &mut active_hunk);
            active_hunk = Some(DiffHunk {
                old_start: old_s,
                old_count: old_c,
                new_start: new_s,
                new_count: new_c,
                header: line.to_string(),
                body: String::new(),
            });
            continue;
        }
        if let Some(hunk) = active_hunk.as_mut() {
            hunk.body.push_str(line);
            hunk.body.push('\n');
        }
    }

    flush_file(&mut files, &mut current, &mut active_hunk);
    files
}

fn parse_hunk_header(rest: &str) -> Option<(usize, usize, usize, usize)> {
    let end_markers = rest.find(" @@")?;
    let span = &rest[..end_markers];
    let mut parts = span.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let (os, oc) = parse_range_pair(old_part)?;
    let (ns, nc) = parse_range_pair(new_part)?;
    Some((os, oc, ns, nc))
}

fn parse_range_pair(part: &str) -> Option<(usize, usize)> {
    let (s, c) = part.split_once(',').unwrap_or((part, "1"));
    Some((s.parse().ok()?, c.parse().ok()?))
}

/// Converts parsed `FileDiff` entries into inclusive 1-based new-file line ranges keyed by path.
pub fn diff_changed_line_ranges(files: &[FileDiff]) -> BTreeMap<String, Vec<(usize, usize)>> {
    let mut map: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
    for file in files {
        if file.status == 'D' {
            continue;
        }
        let ranges = map.entry(file.path.clone()).or_default();
        for hunk in &file.hunks {
            if hunk.new_count > 0 {
                ranges.push((hunk.new_start, hunk.new_start + hunk.new_count - 1));
            } else if hunk.new_start > 0 {
                ranges.push((hunk.new_start, hunk.new_start));
            }
        }
    }
    map
}

/// Resolves the merge-base commit between `base_ref` (or `default_base_ref`) and `HEAD`.
pub fn resolve_merge_base_target(
    repo_path: impl AsRef<Path>,
    base_ref: Option<&str>,
) -> Result<String> {
    let repo = repo_path.as_ref();
    if let Some(r) = base_ref {
        validate_git_ref(r)?;
    }
    let resolved_base = match base_ref {
        Some(r) => Some(r.to_string()),
        None => default_base_ref(repo)?,
    };
    let Some(base) = resolved_base else {
        return Ok("HEAD".to_string());
    };
    let mb = run_git_raw(repo, &["merge-base", &base, "HEAD"])?;
    if mb.status.success() {
        let sha = String::from_utf8_lossy(&mb.stdout).trim().to_string();
        if !sha.is_empty() {
            return Ok(sha);
        }
    }
    Ok(base)
}

/// Computes structured unified diffs between merge-base and `HEAD` (or working tree + untracked files).
pub fn compute_merge_base_diff(
    repo_path: impl AsRef<Path>,
    base_ref: Option<&str>,
    include_workdir: bool,
    context_lines: usize,
) -> Result<Vec<FileDiff>> {
    let repo = repo_path.as_ref();
    let head = try_head_sha(repo)?;
    if !include_workdir && head.is_none() {
        return Ok(Vec::new());
    }

    let target = if head.is_some() {
        resolve_merge_base_target(repo, base_ref)?
    } else {
        // Unborn repo with untracked files only.
        String::new()
    };

    let mut files = Vec::new();
    if !target.is_empty() {
        let ctx_flag = format!("-U{context_lines}");
        let mut args = vec!["diff", "--no-color", "--no-ext-diff", &ctx_flag, &target];
        if !include_workdir {
            args.push("HEAD");
        }
        let out = run_git_raw(repo, &args)?;
        if !out.status.success() {
            return Err(GitError::GitCommand(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        files.extend(parse_unified_diff(&String::from_utf8_lossy(&out.stdout)));
    }

    if include_workdir {
        for rel in git_ls_files(repo, true)? {
            if rel.starts_with(".anvil/") || rel.starts_with("target/") {
                continue;
            }
            if files.iter().any(|f| f.path == rel) {
                continue;
            }
            let Ok(safe_rel) = normalize_rel_path(repo, Path::new(&rel)) else {
                continue;
            };
            let abs = repo.join(&safe_rel);
            if let Ok(Some(bytes)) =
                read_bounded_bytes(&abs, MAX_DIFF_FILE_BYTES, "untracked diff file")
                && let Ok(text) = String::from_utf8(bytes)
            {
                files.push(synthesize_added_file_diff(&rel, &text));
            }
        }
    }

    Ok(files)
}

/// Computes structured unified diffs introduced by a single commit SHA.
pub fn compute_commit_diff(
    repo_path: impl AsRef<Path>,
    commit_sha: &str,
    context_lines: usize,
) -> Result<Vec<FileDiff>> {
    let repo = repo_path.as_ref();
    validate_git_ref(commit_sha)?;
    let ctx_flag = format!("-U{context_lines}");
    let parent_ref = format!("{commit_sha}^");
    let has_parent = run_git_raw(repo, &["rev-parse", "--verify", "-q", &parent_ref])?
        .status
        .success();

    let out = if has_parent {
        run_git_raw(
            repo,
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                &ctx_flag,
                &parent_ref,
                commit_sha,
            ],
        )?
    } else {
        run_git_raw(
            repo,
            &[
                "diff-tree",
                "--root",
                "-p",
                "--no-color",
                "--no-ext-diff",
                &ctx_flag,
                commit_sha,
            ],
        )?
    };
    if !out.status.success() {
        return Err(GitError::GitCommand(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(parse_unified_diff(&String::from_utf8_lossy(&out.stdout)))
}

fn synthesize_added_file_diff(rel: &str, content: &str) -> FileDiff {
    let line_count = content.lines().count();
    let mut body = String::new();
    for line in content.lines() {
        body.push('+');
        body.push_str(line);
        body.push('\n');
    }
    let header = format!("@@ -0,0 +1,{line_count} @@");
    let raw_patch = format!(
        "diff --git a/{rel} b/{rel}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel}\n{header}\n{body}"
    );
    FileDiff {
        path: rel.to_string(),
        old_path: None,
        status: 'A',
        hunks: if line_count > 0 {
            vec![DiffHunk {
                old_start: 0,
                old_count: 0,
                new_start: 1,
                new_count: line_count,
                header,
                body,
            }]
        } else {
            Vec::new()
        },
        raw_patch,
    }
}

/// Computes a deterministic `blake3` digest over 1-based inclusive slices `[start_line..=end_line]`.
pub fn hash_lines_slice(lines: &[&str], start_line: u32, end_line: Option<u32>) -> Option<String> {
    if start_line == 0 {
        return None;
    }
    let end = end_line.unwrap_or(start_line).max(start_line);
    let start_idx = (start_line as usize).saturating_sub(1);
    let end_idx = (end as usize).min(lines.len());
    if start_idx >= lines.len() || start_idx >= end_idx {
        return None;
    }
    let mut hasher = blake3::Hasher::new();
    for line in &lines[start_idx..end_idx] {
        hasher.update(line.trim_end_matches('\r').as_bytes());
        hasher.update(b"\n");
    }
    Some(hasher.finalize().to_hex().to_string())
}

/// Computes a deterministic `blake3` digest over 1-based inclusive file lines `[start_line..=end_line]`.
pub fn compute_lines_blake3(
    root: impl AsRef<Path>,
    rel_path: &str,
    start_line: u32,
    end_line: Option<u32>,
) -> Result<Option<String>> {
    if start_line == 0 {
        return Ok(None);
    }
    let root = root.as_ref();
    let rel = normalize_rel_path(root, Path::new(rel_path))?;
    let abs = root.join(rel);
    let Some(content) = read_bounded_file(&abs, MAX_DIFF_FILE_BYTES, "source file")? else {
        return Ok(None);
    };
    let lines: Vec<&str> = content.lines().collect();
    Ok(hash_lines_slice(&lines, start_line, end_line))
}

/// Reads 1-based numbered source lines around `[start_line..=end_line]` safely inside `root`.
pub fn read_lines_slice(
    root: impl AsRef<Path>,
    rel_path: &str,
    start_line: u32,
    end_line: Option<u32>,
    context: u32,
) -> Result<Option<LineSnippet>> {
    if start_line == 0 {
        return Ok(None);
    }
    let root = root.as_ref();
    let rel = normalize_rel_path(root, Path::new(rel_path))?;
    let abs = root.join(rel);
    let Some(content) = read_bounded_file(&abs, MAX_DIFF_FILE_BYTES, "source file")? else {
        return Ok(None);
    };
    let all_lines: Vec<&str> = content.lines().collect();
    if all_lines.is_empty() {
        return Ok(None);
    }
    let end = end_line.unwrap_or(start_line).max(start_line);
    let win_start = start_line.saturating_sub(context).max(1);
    let win_end = (end.saturating_add(context)).min(all_lines.len() as u32);
    if win_start > win_end {
        return Ok(None);
    }
    let mut lines = Vec::new();
    for ln in win_start..=win_end {
        if let Some(txt) = all_lines.get((ln - 1) as usize) {
            lines.push((ln, (*txt).to_string()));
        }
    }
    Ok(Some(LineSnippet {
        file: rel_path.to_string(),
        start_line: win_start,
        end_line: win_end,
        lines,
    }))
}

/// Replaces 1-based inclusive lines `[line_start..=line_end]` with `replacement`, checking leases and optional `hunk_hash`.
pub fn apply_line_patch(
    workspace_root: impl AsRef<Path>,
    task_id: Option<&str>,
    rel_path: &str,
    line_start: u32,
    line_end: Option<u32>,
    expected_hunk_hash: Option<&str>,
    replacement: &str,
) -> Result<PathBuf> {
    if line_start == 0 {
        return Err(GitError::PatchConflict(
            "line_start must be >= 1".to_string(),
        ));
    }
    let root = workspace_root.as_ref();
    let abs_target = match task_id {
        Some(tid) => match get_lease(root, tid) {
            Ok(_) => check_path_lease(root, tid, rel_path)?,
            Err(GitError::WorktreeNotFound(_)) => {
                // Only fall back to workspace root when the task has no recorded worktree lease.
                let store = anvil_intent::IntentStore::open_readonly(root)?;
                match store.get_task(tid) {
                    Ok(task) if task.worktree_path.is_some() => {
                        return Err(GitError::WorktreeNotFound(tid.to_string()));
                    }
                    Ok(_) | Err(anvil_intent::IntentError::TaskNotFound(_)) => {}
                    Err(e) => return Err(e.into()),
                }
                let rel = normalize_rel_path(root, Path::new(rel_path))?;
                root.join(rel)
            }
            Err(e) => return Err(e),
        },
        None => {
            let rel = normalize_rel_path(root, Path::new(rel_path))?;
            root.join(rel)
        }
    };
    let Some(original) = read_bounded_file(&abs_target, MAX_DIFF_FILE_BYTES, "patch target")?
    else {
        return Err(GitError::PatchConflict(format!(
            "target file '{rel_path}' does not exist"
        )));
    };
    let end = line_end.unwrap_or(line_start).max(line_start);
    if let Some(expected) = expected_hunk_hash {
        let orig_lines: Vec<&str> = original.lines().collect();
        let actual = hash_lines_slice(&orig_lines, line_start, Some(end));
        if actual.as_deref() != Some(expected) {
            return Err(GitError::PatchConflict(format!(
                "hunk hash mismatch at {rel_path}:{line_start}-{end}; run `anvil finding compact` first"
            )));
        }
    }

    let trailing_nl = original.ends_with('\n');
    let mut lines: Vec<String> = original.lines().map(str::to_string).collect();
    let start_idx = (line_start - 1) as usize;
    let end_idx = end as usize;
    if start_idx >= lines.len() || end_idx > lines.len() {
        return Err(GitError::PatchConflict(format!(
            "line range {line_start}..={end} out of bounds for {rel_path} ({} lines)",
            lines.len()
        )));
    }

    let rep_lines: Vec<String> = if replacement.is_empty() {
        Vec::new()
    } else {
        replacement
            .lines()
            .map(|l| l.trim_end_matches('\r').to_string())
            .collect()
    };
    lines.splice(start_idx..end_idx, rep_lines);

    let mut next = lines.join("\n");
    if trailing_nl && !next.is_empty() {
        next.push('\n');
    }
    write_atomic(&abs_target, next.as_bytes(), false)?;
    Ok(abs_target)
}
