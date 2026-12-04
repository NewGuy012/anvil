//! Worktree cockpit, path leases, and destructive Git guard proxy for `anvil`.

pub mod diff;
pub mod error;
pub mod git_ops;
pub mod guard;
pub mod hooks;
pub mod worktree;

pub use diff::{
    DiffHunk, FileDiff, LineSnippet, apply_line_patch, compute_commit_diff, compute_lines_blake3,
    compute_merge_base_diff, diff_changed_line_ranges, hash_lines_slice, parse_unified_diff,
    read_lines_slice, resolve_merge_base_target,
};
pub use error::{GitError, Result};
pub use git_ops::{
    DiffSummary, GitHealthMetrics, GitStatusSnapshot, compute_diff, current_head_sha,
    default_base_ref, git_health_metrics, git_ls_files, git_status_snapshot, try_head_sha,
};
pub use guard::{
    GuardBlockedReport, GuardDecision, GuardExecOutcome, OVERRIDE_ENV_VAR, OverrideToken,
    active_override_token, check_git_command, execute_git_guard, issue_override_token,
};
pub use hooks::{hooks_install, hooks_uninstall};
pub use worktree::{
    LeaseMatcher, WorktreeLease, audit_markdown_and_governance, audit_snapshot_against_lease,
    audit_worktree_leases, check_path_lease, get_lease, resolve_task_root, worktree_close,
    worktree_exec, worktree_list, worktree_open, worktree_prune,
};
