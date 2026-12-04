use std::fs;
use std::path::{Path, PathBuf};

use anvil_intent::write_atomic;

use crate::error::{GitError, Result};
use crate::git_ops::run_git_stdout;

const MARKER_START: &str = "# >>> anvil-managed-hook >>>";
const MARKER_END: &str = "# <<< anvil-managed-hook <<<";

/// Resolves the Git hooks directory for `workspace_root`.
fn resolve_hooks_dir(workspace_root: &Path) -> Result<PathBuf> {
    let raw = run_git_stdout(workspace_root, &["rev-parse", "--git-path", "hooks"])?;
    let p = PathBuf::from(raw);
    Ok(if p.is_absolute() {
        p
    } else {
        workspace_root.join(p)
    })
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Installs non-destructive `anvil` Git hooks (`pre-commit`, `post-commit`, and optional `pre-push`).
pub fn hooks_install(
    workspace_root: impl AsRef<Path>,
    anvil_bin: Option<&Path>,
    with_pre_push: bool,
) -> Result<Vec<String>> {
    let root = workspace_root.as_ref();
    let dir = resolve_hooks_dir(root)?;
    fs::create_dir_all(&dir)?;

    let bin = anvil_bin
        .map(|p| sh_quote(&p.display().to_string()))
        .unwrap_or_else(|| "anvil".to_string());

    let pre_commit = format!(
        "{MARKER_START}\n\
case \"$PWD\" in\n  \
  */.anvil/worktrees/*)\n    \
    _anv_root=\"${{PWD%%/.anvil/worktrees/*}}\"\n    \
    _anv_rest=\"${{PWD#*/.anvil/worktrees/}}\"\n    \
    _anv_task=\"${{_anv_rest%%/*}}\"\n    \
    {bin} --workspace \"$_anv_root\" worktree audit -- \"$_anv_task\" || exit 1\n    \
    ;;\n\
esac\n\
{MARKER_END}"
    );

    let post_commit = format!(
        "{MARKER_START}\n\
_anv_sha=\"$(git rev-parse HEAD 2>/dev/null || true)\"\n\
_anv_branch=\"$(git symbolic-ref --short -q HEAD 2>/dev/null || true)\"\n\
_anv_subj=\"$(git log -1 --pretty=%s 2>/dev/null || true)\"\n\
_anv_root=\"$(git rev-parse --show-toplevel 2>/dev/null || pwd)\"\n\
case \"$_anv_root\" in\n  \
  */.anvil/worktrees/*) _anv_root=\"${{_anv_root%%/.anvil/worktrees/*}}\" ;;\n\
esac\n\
if [ -n \"$_anv_sha\" ]; then\n  \
  {bin} --workspace \"$_anv_root\" review enqueue --sha=\"$_anv_sha\" --branch=\"$_anv_branch\" --subject=\"$_anv_subj\" >/dev/null 2>&1 || true\n\
fi\n\
{MARKER_END}"
    );

    let mut installed = vec!["pre-commit".to_string(), "post-commit".to_string()];
    upsert_hook(&dir.join("pre-commit"), &pre_commit)?;
    upsert_hook(&dir.join("post-commit"), &post_commit)?;

    if with_pre_push {
        let pre_push = format!(
            "{MARKER_START}\n\
_anv_root=\"$(git rev-parse --show-toplevel 2>/dev/null || pwd)\"\n\
_anv_task=\"\"\n\
case \"$_anv_root\" in\n  \
  */.anvil/worktrees/*)\n    \
    _anv_task=\"${{_anv_root#*/.anvil/worktrees/}}\"\n    \
    _anv_task=\"${{_anv_task%%/*}}\"\n    \
    _anv_root=\"${{_anv_root%%/.anvil/worktrees/*}}\"\n    \
    ;;\n\
esac\n\
if [ -n \"$_anv_task\" ]; then\n  \
  {bin} --workspace \"$_anv_root\" verify --task=\"$_anv_task\" --status-only >/dev/null || {{\n    \
    echo \"anvil pre-push blocked: run 'anvil verify --task $_anv_task' on HEAD first\" >&2\n    \
    exit 1\n  \
  }}\n\
else\n  \
  {bin} --workspace \"$_anv_root\" verify --status-only >/dev/null || {{\n    \
    echo \"anvil pre-push blocked: run 'anvil verify' on HEAD first\" >&2\n    \
    exit 1\n  \
  }}\n\
fi\n\
{MARKER_END}"
        );
        upsert_hook(&dir.join("pre-push"), &pre_push)?;
        installed.push("pre-push".to_string());
    }

    Ok(installed)
}

/// Removes `anvil`-managed hook blocks while preserving user hook scripts.
pub fn hooks_uninstall(workspace_root: impl AsRef<Path>) -> Result<Vec<String>> {
    let dir = resolve_hooks_dir(workspace_root.as_ref())?;
    let mut removed = Vec::new();
    for name in ["pre-commit", "post-commit", "pre-push"] {
        let path = dir.join(name);
        if path.exists() && remove_hook_block(&path)? {
            removed.push(name.to_string());
        }
    }
    Ok(removed)
}

fn ensure_not_symlink(path: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(GitError::InvalidPath(
            path.display().to_string(),
            "hook file cannot be a symlink".to_string(),
        ));
    }
    Ok(())
}

fn upsert_hook(path: &Path, block: &str) -> Result<()> {
    ensure_not_symlink(path)?;
    let existing = if path.exists() {
        strip_block(&fs::read_to_string(path)?)
    } else {
        "#!/bin/sh\n".to_string()
    };
    let mut out = if existing.trim().is_empty() {
        "#!/bin/sh\n".to_string()
    } else {
        existing
    };
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(block);
    out.push('\n');
    write_atomic(path, out.as_bytes(), false)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn remove_hook_block(path: &Path) -> Result<bool> {
    ensure_not_symlink(path)?;
    let raw = fs::read_to_string(path)?;
    if !raw.contains(MARKER_START) {
        return Ok(false);
    }
    let stripped = strip_block(&raw);
    let meaningful = stripped
        .lines()
        .any(|l| !l.trim().is_empty() && !l.trim_start().starts_with("#!"));
    if meaningful {
        write_atomic(path, stripped.as_bytes(), false)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(true)
}

fn strip_block(raw: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in raw.lines() {
        if line.trim() == MARKER_START {
            inside = true;
            continue;
        }
        if line.trim() == MARKER_END {
            inside = false;
            continue;
        }
        if !inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}
