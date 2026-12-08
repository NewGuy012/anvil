use std::fs;
use std::path::{Path, PathBuf};

use anvil_intent::{read_bounded_file, reject_if_symlink, shell_quote_posix, write_atomic};

use crate::error::Result;
use crate::git_ops::run_git_stdout;

const MARKER_START: &str = "# >>> anvil-managed-hook >>>";
const MARKER_END: &str = "# <<< anvil-managed-hook <<<";
const MAX_HOOK_FILE_BYTES: usize = 256 * 1024;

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

/// Installation state of `anvil`-managed Git hooks under `.git/hooks/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HooksStatus {
    pub pre_commit: bool,
    pub post_commit: bool,
    pub pre_push: bool,
}

impl HooksStatus {
    pub fn core_installed(self) -> bool {
        self.pre_commit && self.post_commit
    }
}

/// Inspects whether `anvil`-managed hook blocks are installed in `.git/hooks/`.
pub fn hooks_status(workspace_root: impl AsRef<Path>) -> Result<HooksStatus> {
    let dir = resolve_hooks_dir(workspace_root.as_ref())?;
    if reject_if_symlink(&dir, "hooks directory")?.is_none() {
        return Ok(HooksStatus::default());
    }
    Ok(HooksStatus {
        pre_commit: has_anvil_hook(&dir.join("pre-commit"))?,
        post_commit: has_anvil_hook(&dir.join("post-commit"))?,
        pre_push: has_anvil_hook(&dir.join("pre-push"))?,
    })
}

fn has_anvil_hook(path: &Path) -> Result<bool> {
    let Some(raw) = read_bounded_file(path, MAX_HOOK_FILE_BYTES, "hook file")? else {
        return Ok(false);
    };
    Ok(raw.contains(MARKER_START))
}

fn format_anvil_bin(anvil_bin: Option<&Path>) -> Result<String> {
    match anvil_bin {
        Some(p) => Ok(shell_quote_posix(&p.display().to_string())?),
        None => Ok("anvil".to_string()),
    }
}

fn pre_commit_block(bin: &str) -> String {
    format!(
        "{MARKER_START}\n\
_anv_root=\"$(git rev-parse --show-toplevel 2>/dev/null || pwd)\"\n\
case \"$_anv_root\" in\n  \
  */.anvil/worktrees/*)\n    \
    _anv_task=\"${{_anv_root#*/.anvil/worktrees/}}\"\n    \
    _anv_task=\"${{_anv_task%%/*}}\"\n    \
    _anv_base=\"${{_anv_root%%/.anvil/worktrees/*}}\"\n    \
    {bin} --workspace \"$_anv_base\" worktree audit -- \"$_anv_task\" || exit 1\n    \
    ;;\n\
esac\n\
{MARKER_END}"
    )
}

fn post_commit_block(bin: &str) -> String {
    format!(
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
    )
}

fn pre_push_block(bin: &str) -> String {
    format!(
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
    )
}

/// Installs non-destructive `anvil` Git hooks (`pre-commit`, `post-commit`, and optional `pre-push`).
pub fn hooks_install(
    workspace_root: impl AsRef<Path>,
    anvil_bin: Option<&Path>,
    with_pre_push: bool,
) -> Result<Vec<String>> {
    let root = workspace_root.as_ref();
    let dir = resolve_hooks_dir(root)?;
    reject_if_symlink(&dir, "hooks directory")?;
    fs::create_dir_all(&dir)?;

    let bin = format_anvil_bin(anvil_bin)?;
    let mut installed = vec!["pre-commit".to_string(), "post-commit".to_string()];
    upsert_hook(&dir.join("pre-commit"), &pre_commit_block(&bin))?;
    upsert_hook(&dir.join("post-commit"), &post_commit_block(&bin))?;

    if with_pre_push {
        upsert_hook(&dir.join("pre-push"), &pre_push_block(&bin))?;
        installed.push("pre-push".to_string());
    }

    Ok(installed)
}

/// Independently installs or removes `anvil`-managed core (`pre-commit`/`post-commit`) and `pre-push` hooks.
pub fn hooks_configure(
    workspace_root: impl AsRef<Path>,
    anvil_bin: Option<&Path>,
    install_core: bool,
    install_pre_push: bool,
) -> Result<HooksStatus> {
    let root = workspace_root.as_ref();
    let dir = resolve_hooks_dir(root)?;
    reject_if_symlink(&dir, "hooks directory")?;
    if install_core || install_pre_push {
        fs::create_dir_all(&dir)?;
    }

    let bin = format_anvil_bin(anvil_bin)?;
    if install_core {
        upsert_hook(&dir.join("pre-commit"), &pre_commit_block(&bin))?;
        upsert_hook(&dir.join("post-commit"), &post_commit_block(&bin))?;
    } else {
        for name in ["pre-commit", "post-commit"] {
            let p = dir.join(name);
            if p.exists() {
                remove_hook_block(&p)?;
            }
        }
    }

    let pre_push_path = dir.join("pre-push");
    if install_pre_push {
        upsert_hook(&pre_push_path, &pre_push_block(&bin))?;
    } else if pre_push_path.exists() {
        remove_hook_block(&pre_push_path)?;
    }

    hooks_status(root)
}

/// Removes `anvil`-managed hook blocks while preserving user hook scripts.
pub fn hooks_uninstall(workspace_root: impl AsRef<Path>) -> Result<Vec<String>> {
    let dir = resolve_hooks_dir(workspace_root.as_ref())?;
    if reject_if_symlink(&dir, "hooks directory")?.is_none() {
        return Ok(Vec::new());
    }
    let mut removed = Vec::new();
    for name in ["pre-commit", "post-commit", "pre-push"] {
        let path = dir.join(name);
        if path.exists() && remove_hook_block(&path)? {
            removed.push(name.to_string());
        }
    }
    Ok(removed)
}

fn upsert_hook(path: &Path, block: &str) -> Result<()> {
    let existing = match read_bounded_file(path, MAX_HOOK_FILE_BYTES, "hook file")? {
        Some(raw) => strip_block(&raw),
        None => "#!/bin/sh\n".to_string(),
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
    let Some(raw) = read_bounded_file(path, MAX_HOOK_FILE_BYTES, "hook file")? else {
        return Ok(false);
    };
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
