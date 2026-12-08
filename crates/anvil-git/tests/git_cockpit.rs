use std::fs;
use std::path::Path;
use std::process::Command;

use anvil_git::{
    DiffHunk, GitError, GuardDecision, GuardExecOutcome, apply_line_patch, audit_worktree_leases,
    check_git_command, check_path_lease, compute_commit_diff, compute_lines_blake3,
    compute_merge_base_diff, diff_changed_line_ranges, execute_git_guard, hooks_configure,
    hooks_install, hooks_status, hooks_uninstall, issue_override_token, read_lines_slice,
    worktree_close, worktree_exec, worktree_list, worktree_open, worktree_prune,
};
use anvil_intent::{CreateTaskInput, IntentStore, TaskMode, TaskTier};
use tempfile::TempDir;

fn init_test_repo() -> TempDir {
    let dir = TempDir::new().expect("create tempdir");
    let root = dir.path();
    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Anvil Test"]);
    run_git(root, &["config", "user.email", "anvil@example.com"]);

    fs::create_dir_all(root.join("crates/alpha/src")).unwrap();
    fs::create_dir_all(root.join("crates/beta/src")).unwrap();
    fs::write(root.join("README.md"), "# test\n").unwrap();
    fs::write(
        root.join("crates/alpha/src/lib.rs"),
        "pub fn alpha() -> i32 { 1 }\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/beta/src/lib.rs"),
        "pub fn beta() -> i32 { 2 }\n",
    )
    .unwrap();
    fs::write(root.join(".gitignore"), ".anvil/\n/target/\n").unwrap();

    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial commit"]);
    dir
}

fn run_git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn worktree_enforces_owned_paths_lease_and_audits_unleased_edits() {
    let repo = init_test_repo();
    let root = repo.path();
    let store = IntentStore::open(root).expect("open intent store");

    let task = store
        .create_task(CreateTaskInput {
            id: Some("alpha-task".to_string()),
            title: "Edit alpha only".to_string(),
            description: "Scoped edit".to_string(),
            tier: Some(TaskTier::Standard),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec![],
            owned_paths: vec!["crates/alpha/**".to_string()],
        })
        .expect("create task");

    let lease = worktree_open(
        root,
        &task.id,
        None,
        vec!["crates/alpha/**".to_string()],
        None,
    )
    .expect("open worktree");
    assert!(lease.worktree_path.exists());
    assert_eq!(worktree_list(root).unwrap().len(), 1);

    // Allowed write inside lease succeeds.
    let written = check_path_lease(root, &task.id, "crates/alpha/src/lib.rs")
        .expect("lease check inside owned_paths succeeds");
    fs::write(&written, b"pub fn alpha() -> i32 { 42 }\n").unwrap();
    assert!(written.exists());
    let audited = audit_worktree_leases(root, &task.id).expect("audit passes for owned path");
    assert_eq!(audited, vec!["crates/alpha/src/lib.rs".to_string()]);

    // Writing outside owned_paths fails immediately.
    let err = check_path_lease(root, &task.id, "crates/beta/src/lib.rs")
        .expect_err("path outside owned_paths must fail");
    assert!(matches!(err, GitError::PathLeaseViolation { .. }));

    // Path traversal outside worktree fails immediately.
    let traversal_err = check_path_lease(root, &task.id, "../../escape.txt")
        .expect_err("traversal outside worktree must fail");
    assert!(matches!(traversal_err, GitError::InvalidPath(_, _)));

    // Dangling symlink inside leased dir must not allow escaping the worktree.
    #[cfg(unix)]
    {
        let outside = repo.path().join("outside_secret.txt");
        std::os::unix::fs::symlink(
            &outside,
            lease.worktree_path.join("crates/alpha/src/link.rs"),
        )
        .unwrap();
        let sym_err = check_path_lease(root, &task.id, "crates/alpha/src/link.rs")
            .expect_err("dangling symlink path check must fail");
        assert!(matches!(sym_err, GitError::InvalidPath(_, _)));
        assert!(!outside.exists());
    }

    // Invalid task_id traversal must be rejected before touching .anvil/leases/.
    assert!(worktree_open(root, "../escape", None, vec![], None).is_err());
    assert!(anvil_git::get_lease(root, "..").is_err());

    // Worktree exec runs inside the worktree and enforces post-run lease audit.
    let code = worktree_exec(
        root,
        &task.id,
        &["git".into(), "status".into(), "--short".into()],
        true,
    )
    .expect("worktree exec on clean lease");
    assert_eq!(code, 0);

    // Even if an external tool edits an unleased file directly, audit detects it.
    fs::write(
        lease.worktree_path.join("crates/beta/src/lib.rs"),
        "dirty\n",
    )
    .unwrap();
    let audit_err =
        audit_worktree_leases(root, &task.id).expect_err("audit must reject unleased dirty file");
    assert!(matches!(audit_err, GitError::PathLeaseViolation { .. }));

    // Prune skips dirty worktree, then cleans up merged/done worktree.
    assert!(worktree_prune(root, true).unwrap().is_empty());
    worktree_close(root, &task.id, true).expect("close worktree");
    assert!(!lease.worktree_path.exists());
    assert!(worktree_list(root).unwrap().is_empty());

    // Hooks install/uninstall preserves existing user hook lines.
    let pre_commit = root.join(".git/hooks/pre-commit");
    fs::write(&pre_commit, "#!/bin/sh\necho user-hook\n").unwrap();
    let installed = hooks_install(root, None, true).expect("install hooks");
    assert_eq!(installed, vec!["pre-commit", "post-commit", "pre-push"]);
    let content = fs::read_to_string(&pre_commit).unwrap();
    assert!(content.contains("echo user-hook"));
    assert!(content.contains("anvil-managed-hook"));
    hooks_uninstall(root).expect("uninstall hooks");
    let after = fs::read_to_string(&pre_commit).unwrap();
    assert!(after.contains("echo user-hook"));
    assert!(!after.contains("anvil-managed-hook"));
}

#[test]
fn git_guard_blocks_destructive_ops_with_status_and_allows_valid_override() {
    let repo = init_test_repo();
    let root = repo.path();

    // Introduce real dirty state so git_status snapshot captures it accurately.
    fs::write(root.join("README.md"), "# modified\n").unwrap();
    fs::write(root.join("untracked.txt"), "unsaved\n").unwrap();

    for destructive in [
        vec!["reset", "--hard"],
        vec!["stash"],
        vec!["commit", "--amend", "-m", "rewrite"],
        vec!["clean", "-fd"],
        vec!["push", "--force", "origin", "main"],
        vec!["push", "-uf", "origin", "main"],
        vec!["push", "--delete", "origin", "main"],
        vec!["push", "origin", ":main"],
        vec!["-C", ".", "push", "+main:main"],
        vec!["-c", "alias.r=reset", "r"],
    ] {
        let args: Vec<String> = destructive.into_iter().map(str::to_string).collect();
        let outcome = execute_git_guard(root, &args, None).expect("guard executes");
        match outcome {
            GuardExecOutcome::Blocked(report) => {
                assert!(report.blocked);
                assert!(
                    report
                        .git_status
                        .modified
                        .contains(&"README.md".to_string())
                );
                assert!(
                    report
                        .git_status
                        .untracked
                        .contains(&"untracked.txt".to_string())
                );
            }
            GuardExecOutcome::Executed { .. } => {
                panic!("destructive command {:?} should have been blocked", args);
            }
        }
    }

    // Safe command passes through to git.
    let safe_args = vec!["status".to_string(), "--short".to_string()];
    let safe = execute_git_guard(root, &safe_args, None).expect("safe git status");
    match safe {
        GuardExecOutcome::Executed {
            exit_code, stdout, ..
        } => {
            assert_eq!(exit_code, 0);
            let out = String::from_utf8_lossy(&stdout);
            assert!(out.contains("README.md"));
        }
        GuardExecOutcome::Blocked(r) => panic!("safe command blocked: {r:?}"),
    }

    // Invalid token still blocks.
    let bad_override = check_git_command(root, &["stash".to_string()], Some("wrong-token"))
        .expect("check invalid token");
    assert!(matches!(bad_override, GuardDecision::Block(_)));

    // Valid short-lived human override token unlocks destructive command (only for workspace root).
    let token = issue_override_token(root, 60).expect("issue override token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(root.join(".anvil/override_token.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    let valid_override = check_git_command(root, &["stash".to_string()], Some(&token.token))
        .expect("check valid token");
    assert_eq!(valid_override, GuardDecision::AllowWithOverride);

    // Cross-flag, push --prune, and git config alias bypasses are blocked; safe alias passes.
    assert!(matches!(
        check_git_command(root, &["--list-cmds".into(), "reset".into()], None).unwrap(),
        GuardDecision::Block(_)
    ));
    assert!(matches!(
        check_git_command(
            root,
            &["push".into(), "--prune".into(), "origin".into()],
            None
        )
        .unwrap(),
        GuardDecision::Block(_)
    ));
    run_git(root, &["config", "alias.wipe", "reset --hard"]);
    run_git(root, &["config", "alias.shellpwn", "!echo pwn"]);
    run_git(root, &["config", "alias.st", "status"]);
    assert!(matches!(
        check_git_command(root, &["wipe".into()], None).unwrap(),
        GuardDecision::Block(_)
    ));
    assert!(matches!(
        check_git_command(root, &["shellpwn".into()], None).unwrap(),
        GuardDecision::Block(_)
    ));
    assert_eq!(
        check_git_command(root, &["st".into()], None).unwrap(),
        GuardDecision::Allow
    );
    // `--git-dir` forwarding catches destructive aliases defined in another git dir.
    let ext_git = TempDir::new().unwrap();
    run_git(ext_git.path(), &["init", "-b", "main"]);
    run_git(ext_git.path(), &["config", "alias.wipe", "reset --hard"]);
    let clean_dir = TempDir::new().unwrap();
    assert!(matches!(
        check_git_command(
            clean_dir.path(),
            &[
                "--git-dir".into(),
                ext_git.path().join(".git").to_string_lossy().into(),
                "wipe".into()
            ],
            None
        )
        .unwrap(),
        GuardDecision::Block(_)
    ));

    // Token planted in an external `-C` directory must not bypass workspace_root guard.
    let other_dir = TempDir::new().unwrap();
    let other_tok = issue_override_token(other_dir.path(), 60).unwrap();
    let cross_dir = check_git_command(
        root,
        &[
            "-C".into(),
            other_dir.path().to_string_lossy().into(),
            "stash".into(),
        ],
        Some(&other_tok.token),
    )
    .expect("check cross-dir token");
    assert!(matches!(cross_dir, GuardDecision::Block(_)));

    // Aliases carrying global flags or chaining to destructive ops must be blocked.
    run_git(root, &["config", "alias.sneaky", "-C . reset --hard"]);
    run_git(
        root,
        &["config", "alias.evilcfg", "-c core.fsmonitor=id status"],
    );
    run_git(root, &["config", "alias.chaina", "chainb"]);
    run_git(root, &["config", "alias.chainb", "reset --hard"]);
    for alias in ["sneaky", "evilcfg", "chaina"] {
        assert!(
            matches!(
                check_git_command(root, &[alias.into()], None).unwrap(),
                GuardDecision::Block(_)
            ),
            "alias `{alias}` must be blocked"
        );
    }

    // Symlinked override token file must be rejected/ignored.
    #[cfg(unix)]
    {
        let sym_tok = other_dir.path().join(".anvil/override_token.json");
        let bad_dir = TempDir::new().unwrap();
        let bad_tok_path = bad_dir.path().join(".anvil/override_token.json");
        fs::create_dir_all(bad_tok_path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&sym_tok, &bad_tok_path).unwrap();
        assert!(issue_override_token(bad_dir.path(), 60).is_err());
        assert!(matches!(
            check_git_command(
                bad_dir.path(),
                &["reset".into(), "--hard".into()],
                Some(&other_tok.token)
            )
            .unwrap(),
            GuardDecision::Block(_)
        ));
    }
}

#[test]
fn unified_diff_merge_base_hunk_hash_and_lease_checked_patch_application() {
    let repo = init_test_repo();
    let root = repo.path();
    let store = IntentStore::open(root).expect("open store");

    let task = store
        .create_task(CreateTaskInput {
            id: Some("PATCH-1".to_string()),
            title: "Test diff and patch helpers".to_string(),
            description: "Merge-base diff and safe patching".to_string(),
            tier: Some(TaskTier::Standard),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec![],
            owned_paths: vec!["crates/alpha/**".to_string()],
        })
        .unwrap();

    // Advance `main` with a commit on beta so merge-base differs from tip of `main`.
    run_git(root, &["checkout", "-b", "feat-patch"]);
    fs::write(
        root.join("crates/alpha/src/lib.rs"),
        "pub fn alpha() -> i32 {\n    let x = 1;\n    x + 1\n}\n",
    )
    .unwrap();
    run_git(root, &["add", "crates/alpha/src/lib.rs"]);
    run_git(root, &["commit", "-m", "feat alpha"]);
    let feat_sha = anvil_git::current_head_sha(root).unwrap();

    run_git(root, &["checkout", "main"]);
    fs::write(
        root.join("crates/beta/src/lib.rs"),
        "pub fn beta() -> i32 { 99 }\n",
    )
    .unwrap();
    run_git(root, &["add", "crates/beta/src/lib.rs"]);
    run_git(root, &["commit", "-m", "advance main"]);

    run_git(root, &["checkout", "feat-patch"]);
    let mb_files = compute_merge_base_diff(root, Some("main"), false, 2).expect("merge base diff");
    assert_eq!(mb_files.len(), 1);
    assert_eq!(mb_files[0].path, "crates/alpha/src/lib.rs");
    let ranges = diff_changed_line_ranges(&mb_files);
    assert!(ranges.contains_key("crates/alpha/src/lib.rs"));
    let _: &[DiffHunk] = &mb_files[0].hunks;

    let commit_files = compute_commit_diff(root, &feat_sha, 2).expect("commit diff");
    assert_eq!(commit_files.len(), 1);
    assert_eq!(commit_files[0].path, "crates/alpha/src/lib.rs");

    // Open worktree lease and test hunk digest + patch application.
    let lease = worktree_open(
        root,
        &task.id,
        None,
        vec!["crates/alpha/**".to_string()],
        None,
    )
    .unwrap();

    let snippet = read_lines_slice(
        &lease.worktree_path,
        "crates/alpha/src/lib.rs",
        2,
        Some(3),
        1,
    )
    .unwrap()
    .expect("snippet exists");
    assert_eq!(snippet.start_line, 1);
    assert_eq!(snippet.end_line, 4);
    assert!(read_lines_slice(&lease.worktree_path, "../escape", 1, None, 0).is_err());

    let digest = compute_lines_blake3(&lease.worktree_path, "crates/alpha/src/lib.rs", 2, Some(3))
        .unwrap()
        .expect("digest");

    // Stale hash fails with PatchConflict.
    let conflict = apply_line_patch(
        root,
        Some(&task.id),
        "crates/alpha/src/lib.rs",
        2,
        Some(3),
        Some("wrong-hash"),
        "    42",
    )
    .expect_err("wrong hunk hash must conflict");
    assert!(matches!(conflict, GitError::PatchConflict(_)));

    // Unleased file fails with PathLeaseViolation.
    let lease_err = apply_line_patch(
        root,
        Some(&task.id),
        "crates/beta/src/lib.rs",
        1,
        Some(1),
        None,
        "pub fn nope() {}",
    )
    .expect_err("unleased path must fail");
    assert!(matches!(lease_err, GitError::PathLeaseViolation { .. }));

    // Valid hash and leased path applies patch cleanly.
    apply_line_patch(
        root,
        Some(&task.id),
        "crates/alpha/src/lib.rs",
        2,
        Some(3),
        Some(&digest),
        "    let x = 10;\n    x * 2",
    )
    .expect("apply patch cleanly");
    let after_lines = read_lines_slice(
        &lease.worktree_path,
        "crates/alpha/src/lib.rs",
        1,
        Some(4),
        0,
    )
    .unwrap()
    .expect("patched snippet");
    assert_eq!(after_lines.lines[1].1, "    let x = 10;");
    assert_eq!(after_lines.lines[2].1, "    x * 2");

    // Lease JSON stores portable relative worktree_path while returning resolved usable path.
    let raw_lease = fs::read_to_string(root.join(".anvil/leases/PATCH-1.json")).unwrap();
    assert!(raw_lease.contains("\".anvil/worktrees/PATCH-1\""));

    // apply_line_patch fails closed if lease JSON is corrupt or missing while task records a worktree.
    fs::write(root.join(".anvil/leases/PATCH-1.json"), "{corrupt").unwrap();
    assert!(
        apply_line_patch(
            root,
            Some(&task.id),
            "crates/alpha/src/lib.rs",
            1,
            Some(1),
            None,
            "pub fn nope() {}",
        )
        .is_err()
    );
    fs::remove_file(root.join(".anvil/leases/PATCH-1.json")).unwrap();
    assert!(
        apply_line_patch(
            root,
            Some(&task.id),
            "crates/alpha/src/lib.rs",
            1,
            Some(1),
            None,
            "pub fn nope() {}",
        )
        .is_err()
    );

    // Installed post-commit hook dispatches `review enqueue`.
    hooks_install(root, None, false).unwrap();
    let post_commit = fs::read_to_string(root.join(".git/hooks/post-commit")).unwrap();
    assert!(post_commit.contains("review enqueue"));

    // apply_line_patch fails closed when lease file is absent and `.anvil/state.db` is unreadable/corrupt.
    fs::write(root.join(".anvil/state.db"), b"not sqlite").unwrap();
    assert!(
        apply_line_patch(
            root,
            Some(&task.id),
            "crates/alpha/src/lib.rs",
            1,
            Some(1),
            None,
            "pub fn nope() {}",
        )
        .is_err()
    );

    // Lease JSON traversing intermediate symlinks inside `.anvil/worktrees` is rejected.
    #[cfg(unix)]
    {
        let wt_parent = TempDir::new().unwrap();
        let sym_dir = root.join(".anvil/worktrees/symdir");
        std::os::unix::fs::symlink(wt_parent.path(), &sym_dir).unwrap();
        fs::create_dir_all(wt_parent.path().join("nested")).unwrap();
        fs::write(
            root.join(".anvil/leases/NEST-1.json"),
            serde_json::json!({
                "task_id": "NEST-1",
                "worktree_name": "NEST-1",
                "worktree_path": ".anvil/worktrees/symdir/nested",
                "branch": "anvil/NEST-1",
                "owned_paths": [],
                "created_at": "2026-01-01T00:00:00Z"
            })
            .to_string(),
        )
        .unwrap();
        assert!(worktree_list(root).is_err());
    }
}

#[test]
fn markdown_guard_blocks_unsolicited_md_and_governance_edit_flags_needs_human() {
    let repo = init_test_repo();
    let root = repo.path();

    fs::write(
        root.join("anvil.json"),
        serde_json::json!({
            "markdown_guard": {
                "enabled": true,
                "allow_new_globs": ["docs/architecture/**"],
                "governance_paths": ["AGENTS.md", "anvil.json"]
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(root.join("AGENTS.md"), "# Rules\n").unwrap();
    fs::create_dir_all(root.join("docs/architecture")).unwrap();
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "add policy and governance"]);

    let store = IntentStore::open(root).unwrap();
    let task = store
        .create_task(CreateTaskInput {
            id: Some("MD-1".to_string()),
            title: "Policy audit test".to_string(),
            owned_paths: vec!["**".to_string()],
            ..Default::default()
        })
        .unwrap();
    let lease = worktree_open(root, &task.id, None, vec!["**".to_string()], None).unwrap();

    // Unsolicited new Markdown file outside allow_new_globs and without exact literal lease fails audit.
    fs::write(lease.worktree_path.join("NOTES.md"), "# unsolicited\n").unwrap();
    let err = audit_worktree_leases(root, &task.id).unwrap_err();
    assert!(matches!(err, GitError::PolicyViolation { .. }), "got {err}");
    fs::remove_file(lease.worktree_path.join("NOTES.md")).unwrap();

    // New doc under allow_new_globs passes audit.
    fs::create_dir_all(lease.worktree_path.join("docs/architecture")).unwrap();
    fs::write(
        lease.worktree_path.join("docs/architecture/design.md"),
        "# Living doc\n",
    )
    .unwrap();
    audit_worktree_leases(root, &task.id).unwrap();

    // Editing a governance file flags the task as needs_human.
    fs::write(lease.worktree_path.join("AGENTS.md"), "# Modified rules\n").unwrap();
    audit_worktree_leases(root, &task.id).unwrap();
    let updated = store.get_task(&task.id).unwrap();
    assert_eq!(updated.attention, anvil_intent::AttentionState::NeedsHuman);
    assert!(
        updated
            .attention_msg
            .as_deref()
            .unwrap_or("")
            .contains("AGENTS.md")
    );
}

#[test]
fn git_health_metrics_computes_reverts_fix_forward_and_net_loc() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Anvil Telemetry"]);
    run_git(root, &["config", "user.email", "telemetry@example.com"]);

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "line1\nline2\nline3\n").unwrap();
    run_git(root, &["add", "src/a.rs"]);
    run_git(root, &["commit", "-m", "feat: initial a"]);

    fs::write(root.join("src/a.rs"), "line1\nfixed\nline3\nextra\n").unwrap();
    run_git(root, &["add", "src/a.rs"]);
    run_git(root, &["commit", "-m", "fix: edge case in a"]);

    fs::write(root.join("src/a.rs"), "line1\nline2\nline3\n").unwrap();
    run_git(root, &["add", "src/a.rs"]);
    run_git(root, &["commit", "-m", "Revert \"fix: edge case in a\""]);

    fs::write(root.join("src/b.rs"), "b1\nb2\nb3\nb4\n").unwrap();
    run_git(root, &["add", "src/b.rs"]);
    run_git(root, &["commit", "-m", "feat: add b"]);

    let metrics = anvil_git::git_health_metrics(root, 30).unwrap();
    assert_eq!(metrics.window_days, 30);
    assert_eq!(metrics.commits_analyzed, 4);
    assert_eq!(metrics.reverts, 1);
    assert!((metrics.revert_rate_pct - 25.0).abs() < 0.1);
    assert_eq!(metrics.fix_forward_48h, 1);
    assert!((metrics.fix_forward_rate_pct - 25.0).abs() < 0.1);
    assert_eq!(
        metrics.net_loc,
        metrics.insertions as isize - metrics.deletions as isize
    );
    assert_eq!(metrics.net_loc, 7);

    // Subjects beginning with "fixture..." must not count as 48h fix-forward, and u64::MAX window must not overflow.
    fs::write(root.join("src/a.rs"), "line1\nfixture change\n").unwrap();
    run_git(root, &["add", "src/a.rs"]);
    run_git(root, &["commit", "-m", "fixture setup for metrics"]);

    let max_window = anvil_git::git_health_metrics(root, u64::MAX).unwrap();
    assert_eq!(max_window.commits_analyzed, 5);
    assert_eq!(max_window.fix_forward_48h, 1);
}

#[test]
fn shell_git_guard_and_fast_lease_lookup_behave_accurately() {
    use anvil_git::{
        GuardDecision, check_shell_command_for_git, find_git_root_fast, find_lease_for_path,
    };

    let parent = TempDir::new().unwrap();
    let repo = parent.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-q"]);
    run_git(&repo, &["config", "user.name", "Test"]);
    run_git(&repo, &["config", "user.email", "t@example.com"]);
    fs::write(repo.join("README.md"), "hi\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-q", "-m", "init"]);

    assert_eq!(find_git_root_fast(&repo).as_deref(), Some(repo.as_path()));
    assert_eq!(find_git_root_fast(parent.path()), None);

    // Non-git commands, quoted strings, and safe builtins allow without creating `.anvil/`.
    for safe in [
        "cargo test --workspace",
        "git status && git diff",
        "echo \"git reset --hard\"",
        "git commit -m \"avoid git reset --hard\"",
        "git push origin main",
    ] {
        assert!(
            matches!(
                check_shell_command_for_git(&repo, safe, None).unwrap(),
                GuardDecision::Allow
            ),
            "expected Allow for: {safe}"
        );
    }
    assert!(!repo.join(".anvil").exists());

    // Destructive commands (chained cd, -C, env override, sh -c, subshell) block.
    for blocked in [
        "git reset --hard HEAD",
        "cd repo && git push --force origin main",
        "git -C repo clean -fd",
        "GIT_DIR=.git git status",
        "sh -c 'git stash'",
        "echo $(git reset --hard)",
    ] {
        let cwd = if blocked.contains("repo") {
            parent.path()
        } else {
            repo.as_path()
        };
        assert!(
            matches!(
                check_shell_command_for_git(cwd, blocked, None).unwrap(),
                GuardDecision::Block(_)
            ),
            "expected Block for: {blocked}"
        );
    }

    // Non-git directory ignores git reset without polluting `.anvil/`.
    let non_git = TempDir::new().unwrap();
    assert!(matches!(
        check_shell_command_for_git(non_git.path(), "git reset --hard", None).unwrap(),
        GuardDecision::Allow
    ));
    assert!(!non_git.path().join(".anvil").exists());

    // Fast lease lookup returns None without `.anvil/leases`, and matches inside an active worktree.
    assert!(
        find_lease_for_path(&repo, &repo.join("README.md"))
            .unwrap()
            .is_none()
    );
    let store = IntentStore::open(&repo).unwrap();
    store
        .create_task(CreateTaskInput {
            id: Some("ANV-L1".to_string()),
            title: "lease".to_string(),
            description: String::new(),
            tier: None,
            mode: None,
            acceptance_criteria: vec![],
            owned_paths: vec!["src/**".to_string()],
        })
        .unwrap();
    let lease = worktree_open(&repo, "ANV-L1", None, vec!["src/**".to_string()], None).unwrap();
    let found = find_lease_for_path(&repo, &lease.worktree_path.join("src/new.rs"))
        .unwrap()
        .expect("lease matched");
    assert_eq!(found.0.task_id, "ANV-L1");
    assert_eq!(found.1, "src/new.rs");
}

#[test]
fn hooks_configure_toggles_core_and_pre_push_independently_while_preserving_user_hooks() {
    let dir = init_test_repo();
    let root = dir.path();

    let pre_push = root.join(".git/hooks/pre-push");
    fs::write(&pre_push, "#!/bin/sh\necho user-pre-push\n").unwrap();

    let s0 = hooks_status(root).unwrap();
    assert!(!s0.core_installed());
    assert!(!s0.pre_push);

    let s1 = hooks_configure(root, None, true, true).unwrap();
    assert!(s1.pre_commit);
    assert!(s1.post_commit);
    assert!(s1.pre_push);
    let pre_push_raw = fs::read_to_string(&pre_push).unwrap();
    assert!(pre_push_raw.contains("echo user-pre-push"));
    assert!(pre_push_raw.contains("anvil-managed-hook"));

    let s2 = hooks_configure(root, None, true, false).unwrap();
    assert!(s2.core_installed());
    assert!(!s2.pre_push);
    let pre_push_after = fs::read_to_string(&pre_push).unwrap();
    assert!(pre_push_after.contains("echo user-pre-push"));
    assert!(!pre_push_after.contains("anvil-managed-hook"));

    let s3 = hooks_configure(root, None, false, false).unwrap();
    assert!(!s3.pre_commit);
    assert!(!s3.post_commit);
    assert!(!s3.pre_push);
}
