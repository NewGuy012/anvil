use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use anvil_git::{
    diff_changed_line_ranges, git_ls_files, parse_unified_diff, resolve_merge_base_target,
};
use anvil_intent::{read_bounded_bytes, safe_rel_path};

use crate::error::{Result, VerifyError};

pub(crate) const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;

pub(crate) const IGNORED_DIRS: &[&str] = &[
    ".anvil",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".ruff_cache",
    ".mypy_cache",
    "node_modules",
];

#[derive(Clone, Default)]
pub(crate) struct DiffScope {
    pub changed_ranges: BTreeMap<String, Vec<(usize, usize)>>,
    pub newly_added: BTreeSet<String>,
}

pub(crate) fn has_ignored_dir(rel: &str) -> bool {
    let norm = rel.replace('\\', "/");
    let dir_part = norm.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    dir_part
        .split('/')
        .any(|seg| !seg.is_empty() && IGNORED_DIRS.contains(&seg))
}

pub(crate) fn is_python_source(rel: &str) -> bool {
    rel.ends_with(".py") || rel.ends_with(".pyi")
}

pub(crate) fn is_ts_js_source(rel: &str) -> bool {
    [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"]
        .iter()
        .any(|ext| rel.ends_with(ext))
}

pub(crate) fn read_safe_source(root: &Path, rel_path: &str) -> Result<Option<String>> {
    let Ok(safe_rel) = safe_rel_path(root, Path::new(rel_path)) else {
        return Ok(None);
    };
    let abs = root.join(&safe_rel);
    let Some(bytes) = read_bounded_bytes(&abs, MAX_SOURCE_BYTES, "source file")? else {
        return Ok(None);
    };
    Ok(String::from_utf8(bytes).ok())
}

pub(crate) fn line_in_ranges(line: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.is_empty() || ranges.iter().any(|(s, e)| line >= *s && line <= *e)
}

pub(crate) fn range_overlaps(start: usize, end: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.is_empty() || ranges.iter().any(|(s, e)| start <= *e && end >= *s)
}

pub(crate) fn collect_diff_scope(
    repo_root: &Path,
    base_ref: Option<&str>,
    scan_all: bool,
) -> Result<DiffScope> {
    if let Some(r) = base_ref
        && (r.is_empty()
            || r.starts_with('-')
            || r.contains('\0')
            || r.chars().any(char::is_whitespace))
    {
        return Err(VerifyError::Command(format!("invalid base_ref `{r}`")));
    }

    let diff_target = resolve_merge_base_target(repo_root, base_ref)?;
    let mut changed_ranges: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
    let mut newly_added = BTreeSet::new();

    if !diff_target.is_empty() {
        let diff_out = Command::new("git")
            .args(["diff", "-U0", &diff_target])
            .current_dir(repo_root)
            .output()?;
        if diff_out.status.success() {
            let parsed = parse_unified_diff(&String::from_utf8_lossy(&diff_out.stdout));
            for (path, file_ranges) in diff_changed_line_ranges(&parsed) {
                if !has_ignored_dir(&path) {
                    changed_ranges.insert(path, file_ranges);
                }
            }
        }

        let added_out = Command::new("git")
            .args(["diff", "--name-only", "--diff-filter=A", &diff_target])
            .current_dir(repo_root)
            .output()?;
        if added_out.status.success() {
            for line in String::from_utf8_lossy(&added_out.stdout).lines() {
                let p = line.trim().replace('\\', "/");
                if !p.is_empty() && !has_ignored_dir(&p) {
                    newly_added.insert(p);
                }
            }
        }
    }

    for rel in git_ls_files(repo_root, true)? {
        if !has_ignored_dir(&rel) {
            newly_added.insert(rel.clone());
            changed_ranges.entry(rel).or_default().push((1, usize::MAX));
        }
    }

    if scan_all {
        for rel in git_ls_files(repo_root, false)? {
            if !has_ignored_dir(&rel) {
                changed_ranges.insert(rel, vec![(1, usize::MAX)]);
            }
        }
    }

    Ok(DiffScope {
        changed_ranges,
        newly_added,
    })
}
