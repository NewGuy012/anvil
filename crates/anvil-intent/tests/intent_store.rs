use anvil_intent::{
    CreateTaskInput, FindingSeverity, FindingStatus, IntentStore, ListTasksFilter,
    OpenFindingInput, RecordVerifyRunInput, TaskMode, TaskStatus, TaskTier, UpdateTaskInput,
    route_task,
};
use tempfile::TempDir;

#[test]
fn task_lifecycle_persists_sqlite_and_jsonl_across_reopen() {
    let dir = TempDir::new().expect("create tempdir");
    let store = IntentStore::open(dir.path()).expect("open intent store");

    let quick_task = store
        .create_task(CreateTaskInput {
            id: Some("quick-fix".to_string()),
            title: "Fix typo in README".to_string(),
            description: "Correct spelling in header".to_string(),
            tier: Some(TaskTier::Quick),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec!["README builds cleanly".to_string()],
            owned_paths: vec!["README.md".to_string()],
        })
        .expect("create quick task");
    assert_eq!(quick_task.id, "quick-fix");
    assert_eq!(quick_task.tier, TaskTier::Quick);

    let arch_task = store
        .create_task(CreateTaskInput {
            id: None,
            title: "Design workspace SQLite schema".to_string(),
            description: "Cross-crate schema architecture".to_string(),
            tier: None,
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec!["WAL enabled".to_string(), "JSONL appended".to_string()],
            owned_paths: vec!["crates/anvil-intent/**".to_string()],
        })
        .expect("create auto-routed arch task");
    assert_eq!(arch_task.id, "ANV-1");
    assert_eq!(arch_task.tier, TaskTier::Arch);

    let updated = store
        .update_task(UpdateTaskInput {
            id: arch_task.id.clone(),
            status: Some(TaskStatus::InProgress),
            branch: Some(Some("anvil/ANV-1".to_string())),
            worktree_path: Some(Some(".anvil/worktrees/ANV-1".to_string())),
            ..Default::default()
        })
        .expect("update task");
    assert_eq!(updated.status, TaskStatus::InProgress);
    assert_eq!(updated.branch.as_deref(), Some("anvil/ANV-1"));

    // Reopen store from disk to verify persistence.
    let reopened = IntentStore::open(dir.path()).expect("reopen intent store");
    let listed = reopened
        .list_tasks(ListTasksFilter {
            tier: Some(TaskTier::Arch),
            ..Default::default()
        })
        .expect("list filtered tasks");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "ANV-1");

    let yaml_card = reopened.get_card_yaml("quick-fix").expect("get yaml card");
    let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml_card).expect("valid yaml card");
    assert_eq!(parsed["id"].as_str(), Some("quick-fix"));
    assert_eq!(parsed["scale_route"]["ceremony_bypassed"].as_bool(), Some(true));
    assert_eq!(parsed["scale_route"]["requires_plan"].as_bool(), Some(false));

    let events = reopened.read_events().expect("read events jsonl");
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].kind, "task_created");
    assert_eq!(events[1].kind, "task_created");
    assert_eq!(events[2].kind, "task_updated");
}

#[test]
fn scale_router_enforces_ceremony_and_mode_boundaries() {
    let quick = route_task(TaskTier::Quick, TaskMode::Implement);
    assert!(quick.ceremony_bypassed);
    assert!(!quick.requires_spec);
    assert!(!quick.requires_plan);
    assert!(!quick.requires_adversarial_review);
    assert!(quick.allows_mutations);

    let standard_ro = route_task(TaskTier::Standard, TaskMode::ReadOnly);
    assert!(!standard_ro.ceremony_bypassed);
    assert!(standard_ro.requires_plan);
    assert!(!standard_ro.allows_mutations);

    let arch = route_task(TaskTier::Arch, TaskMode::Implement);
    assert!(arch.requires_spec);
    assert!(arch.requires_plan);
    assert!(arch.requires_adversarial_review);
    assert!(arch.allows_mutations);
}

#[test]
fn stats_aggregates_verify_runs_and_findings_per_task() {
    let dir = TempDir::new().expect("create tempdir");
    let store = IntentStore::open(dir.path()).expect("open store");

    let t = store
        .create_task(CreateTaskInput {
            id: Some("T-1".to_string()),
            title: "Implement verifier".to_string(),
            description: "Build verify crate".to_string(),
            tier: Some(TaskTier::Standard),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec![],
            owned_paths: vec![],
        })
        .expect("create task");

    store
        .record_verify_run(RecordVerifyRunInput {
            task_id: Some(t.id.clone()),
            head_sha: "abc1234".to_string(),
            tree_blake3: "deadbeef".to_string(),
            clean_stamp: false,
            check_ok: true,
            clippy_ok: false,
            test_ok: true,
            anti_tautology_ok: true,
            tests_passed: 4,
            tests_failed: 0,
        })
        .expect("record failed verify");

    store
        .record_verify_run(RecordVerifyRunInput {
            task_id: Some(t.id.clone()),
            head_sha: "abc1234".to_string(),
            tree_blake3: "deadbeef".to_string(),
            clean_stamp: true,
            check_ok: true,
            clippy_ok: true,
            test_ok: true,
            anti_tautology_ok: true,
            tests_passed: 5,
            tests_failed: 0,
        })
        .expect("record clean verify");

    let f = store
        .open_finding(OpenFindingInput {
            task_id: Some(t.id.clone()),
            severity: FindingSeverity::High,
            file: "crates/anvil-verify/src/lib.rs".to_string(),
            line: Some(42),
            mechanism: "Did not invalidate stamp on edit".to_string(),
            repro_cmd: Some("cargo test -p anvil-verify".to_string()),
            reviewer_model: Some("claude".to_string()),
        })
        .expect("open finding");

    store
        .resolve_finding(
            &f.id,
            FindingStatus::Resolved,
            Some("def5678".to_string()),
            Some("Added blake3 tree digest".to_string()),
        )
        .expect("resolve finding");

    let stats = store.stats().expect("compute stats");
    assert_eq!(stats.total_tasks, 1);
    assert_eq!(stats.total_verify_runs, 2);
    assert_eq!(stats.clean_verify_runs, 1);
    assert_eq!(stats.total_findings, 1);
    assert_eq!(stats.open_findings, 0);
    assert_eq!(stats.resolved_findings, 1);
    assert_eq!(stats.tasks[0].verify_runs, 2);
    assert_eq!(stats.tasks[0].clean_verify_runs, 1);
    assert_eq!(stats.tasks[0].findings_resolved, 1);
}
