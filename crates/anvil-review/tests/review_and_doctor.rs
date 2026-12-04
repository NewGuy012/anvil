use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use anvil_intent::{
    CreateTaskInput, FindingSeverity, FindingStatus, IntentStore, RecordVerifyRunInput, TaskMode,
    TaskTier,
};
use anvil_review::{
    doctor_check, finding_list, finding_open, finding_resolve, init_workspace, pr_bundle,
    task_close,
};
use tempfile::TempDir;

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

fn setup_healthy_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Anvil Reviewer"]);
    run_git(root, &["config", "user.email", "review@example.com"]);

    fs::write(root.join("AGENTS.md"), "# Anvil Rules\n\nKeep code clean.\n").unwrap();
    symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
    fs::create_dir_all(root.join(".agents/rules")).unwrap();
    fs::write(
        root.join(".agents/rules/rust-standards.md"),
        "---\ntrigger: glob\nglobs: \"**/*.rs\"\ndescription: Rust rules\n---\n# Rust\n",
    )
    .unwrap();
    fs::create_dir_all(root.join(".agents/skills/verify-branch")).unwrap();
    fs::write(
        root.join(".agents/skills/verify-branch/SKILL.md"),
        "---\nname: verify-branch\ndescription: Verify current branch\n---\n# Verify\n",
    )
    .unwrap();
    fs::write(
        root.join(".agents/mcp_config.json"),
        "{\"mcpServers\":{\"anvil\":{\"command\":\"./target/release/anvil\",\"args\":[\"mcp\"]}}}\n",
    )
    .unwrap();
    fs::write(root.join(".gitignore"), ".anvil/\n/target/\n").unwrap();
    fs::write(root.join("src_dummy.txt"), "v1\n").unwrap();

    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial"]);
    dir
}

#[test]
fn doctor_passes_healthy_repo_and_flags_violations() {
    let dir = setup_healthy_repo();
    let root = dir.path();

    let clean = doctor_check(root).expect("doctor runs");
    assert!(clean.ok, "expected clean doctor report, got errors={:?} warnings={:?}", clean.errors, clean.warnings);

    // Introduce violations: deprecated workflows dir, ${VAR} in mcp_config, rotting PLAN.md, missing trigger.
    fs::create_dir_all(root.join(".agents/workflows")).unwrap();
    fs::write(root.join("PLAN.md"), "# stale plan\n").unwrap();
    fs::write(
        root.join(".agents/rules/broken.md"),
        "---\ndescription: no trigger\n---\n# Broken\n",
    )
    .unwrap();
    fs::write(
        root.join(".agents/mcp_config.json"),
        "{\"mcpServers\":{\"bad\":{\"command\":\"${HOME}/bin/x\"}}}",
    )
    .unwrap();

    let dirty = doctor_check(root).expect("doctor detects issues");
    assert!(!dirty.ok);
    assert!(dirty.errors.iter().any(|e| e.check == "deprecated_workflows"));
    assert!(dirty.errors.iter().any(|e| e.check == "rule_trigger"));
    assert!(dirty.errors.iter().any(|e| e.check == "mcp_env_interpolation"));
    assert!(dirty.warnings.iter().any(|w| w.check == "rotting_plans"));

    // Fresh workspace scaffolded with `init_workspace` passes `doctor_check` with zero issues.
    let fresh = TempDir::new().unwrap();
    let init = init_workspace(fresh.path(), false).expect("init fresh workspace");
    assert!(!init.created.is_empty());
    let fresh_doc = doctor_check(fresh.path()).expect("doctor on initialized repo");
    assert!(fresh_doc.ok, "init should satisfy doctor: {fresh_doc:?}");
}

#[test]
fn findings_ledger_and_pr_bundle_exclude_transcript_and_emit_three_sections() {
    let dir = setup_healthy_repo();
    let root = dir.path();

    run_git(root, &["checkout", "-b", "feat-review"]);
    fs::write(root.join("src_dummy.txt"), "v1\nv2\n").unwrap();
    run_git(root, &["add", "src_dummy.txt"]);
    run_git(root, &["commit", "-m", "update dummy"]);

    let store = IntentStore::open(root).expect("open store");
    let task = store
        .create_task(CreateTaskInput {
            id: Some("REV-1".to_string()),
            title: "Add adversarial review ledger".to_string(),
            description: "Track findings and build transcript-free PR bundle".to_string(),
            tier: Some(TaskTier::Standard),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec!["Open findings reach zero".to_string()],
            owned_paths: vec![],
        })
        .expect("create task");

    let head = anvil_git::current_head_sha(root).unwrap();
    store
        .record_verify_run(RecordVerifyRunInput {
            task_id: Some(task.id.clone()),
            head_sha: head.clone(),
            tree_blake3: "abc".to_string(),
            clean_stamp: true,
            check_ok: true,
            clippy_ok: true,
            test_ok: true,
            anti_tautology_ok: true,
            tests_passed: 3,
            tests_failed: 0,
        })
        .expect("record verify");

    let f = finding_open(
        root,
        anvil_intent::OpenFindingInput {
            task_id: Some(task.id.clone()),
            severity: FindingSeverity::Medium,
            file: "src_dummy.txt".to_string(),
            line: Some(2),
            mechanism: "Missing validation on v2".to_string(),
            repro_cmd: Some("cargo test".to_string()),
            reviewer_model: Some("gpt-oss".to_string()),
            ..Default::default()
        },
    )
    .expect("open finding");
    assert_eq!(finding_list(root, Some(&task.id), true).unwrap().len(), 1);

    let resolved = finding_resolve(
        root,
        &f.id,
        FindingStatus::Resolved,
        None,
        Some("Validated v2".to_string()),
    )
    .expect("resolve finding");
    assert_eq!(resolved.resolved_sha.as_deref(), Some(head.as_str()));
    assert!(finding_list(root, Some(&task.id), true).unwrap().is_empty());

    let bundle = pr_bundle(root, Some(&task.id), Some("main")).expect("build pr bundle");
    assert_eq!(bundle.open_findings, 0);
    assert_eq!(bundle.changed_files, vec!["src_dummy.txt".to_string()]);
    assert!(bundle.insertions >= 1);
    assert!(bundle.markdown.contains("## Outcome"));
    assert!(bundle.markdown.contains("## Verification"));
    assert!(bundle.markdown.contains("## Risk"));

    // Gated close refuses when no live verify report file exists, and succeeds when forced.
    assert!(task_close(root, &task.id, "no verify json", false).is_err());
    let forced = task_close(root, &task.id, "forced proof", true).expect("forced close");
    assert_eq!(forced.status, anvil_intent::TaskStatus::Done);
}
