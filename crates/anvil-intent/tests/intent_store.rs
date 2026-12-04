use anvil_intent::{
    AttentionState, CreateTaskInput, FindingSeverity, FindingStatus, IntentStore, ListTasksFilter,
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
    assert!(yaml_card.contains("id: quick-fix\n"));
    assert!(yaml_card.contains("  ceremony_bypassed: true\n"));
    assert!(yaml_card.contains("  requires_plan: false\n"));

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
            ..Default::default()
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

    // Claims, optimistic revision, handoff, and gated close.
    let claimed = store
        .claim_task(&t.id, "agent-a", 60, true, false)
        .expect("claim task");
    assert_eq!(claimed.claimed_by.as_deref(), Some("agent-a"));
    assert!(store.claim_task(&t.id, "agent-b", 60, true, false).is_err());

    let handed = store
        .handoff_task(
            &t.id,
            "Ready for human review",
            AttentionState::NeedsHuman,
            Some("check API".into()),
        )
        .expect("handoff");
    assert!(handed.claimed_by.is_none());
    assert_eq!(handed.attention, AttentionState::NeedsHuman);
    assert!(
        store
            .update_task(UpdateTaskInput {
                id: t.id.clone(),
                expected_revision: Some(1),
                ..Default::default()
            })
            .is_err(),
        "stale revision must fail"
    );

    let closed = store
        .close_task(&t.id, Some("abc1234".into()), "cargo test green", false)
        .expect("close gated task");
    assert_eq!(closed.status, TaskStatus::Done);
    assert_eq!(closed.attention, AttentionState::None);
}

#[test]
fn review_jobs_comments_learnings_and_legacy_migration_work_end_to_end() {
    use anvil_intent::{
        CompleteReviewJobInput, CreateLearningInput, EnqueueReviewJobInput, FindingCategory,
        FindingConfidence, ReviewJobStatus, ReviewVerdict, RiskLevel, WalkthroughFile,
    };

    // 1. Seed a legacy SQLite DB without the new findings columns or review tables.
    let legacy_dir = TempDir::new().expect("legacy tempdir");
    let anvil_dir = legacy_dir.path().join(".anvil");
    std::fs::create_dir_all(&anvil_dir).unwrap();
    {
        let conn = rusqlite::Connection::open(anvil_dir.join("state.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE counters (name TEXT PRIMARY KEY, value INTEGER NOT NULL);
             CREATE TABLE tasks (
                id TEXT PRIMARY KEY, title TEXT NOT NULL, description TEXT NOT NULL,
                tier TEXT NOT NULL, mode TEXT NOT NULL, status TEXT NOT NULL,
                acceptance_criteria_json TEXT NOT NULL, worktree_path TEXT, branch TEXT,
                owned_paths_json TEXT NOT NULL, last_verified_sha TEXT, last_verify_passed INTEGER,
                verify_runs INTEGER NOT NULL DEFAULT 0, findings_opened INTEGER NOT NULL DEFAULT 0,
                findings_resolved INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE verify_runs (
                id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, head_sha TEXT NOT NULL,
                tree_blake3 TEXT NOT NULL, clean_stamp INTEGER NOT NULL, check_ok INTEGER NOT NULL,
                clippy_ok INTEGER NOT NULL, test_ok INTEGER NOT NULL, anti_tautology_ok INTEGER NOT NULL,
                tests_passed INTEGER NOT NULL, tests_failed INTEGER NOT NULL, created_at TEXT NOT NULL
             );
             CREATE TABLE findings (
                id TEXT PRIMARY KEY, task_id TEXT, severity TEXT NOT NULL, file TEXT NOT NULL,
                line INTEGER, mechanism TEXT NOT NULL, repro_cmd TEXT, reviewer_model TEXT,
                status TEXT NOT NULL, resolved_sha TEXT, resolution_note TEXT,
                created_at TEXT NOT NULL, resolved_at TEXT
             );
             INSERT INTO findings VALUES (
                'F-1', NULL, 'high', 'src/lib.rs', 10, 'Legacy bug', NULL, 'claude',
                'open', NULL, NULL, '2026-01-01T00:00:00Z', NULL
             );",
        )
        .unwrap();
    }

    // Read-only store reads legacy DB without failing or creating tables.
    let ro = IntentStore::open_readonly(legacy_dir.path()).expect("open readonly legacy");
    let legacy_findings = ro.list_findings(None, true).expect("read legacy findings");
    assert_eq!(legacy_findings.len(), 1);
    assert_eq!(legacy_findings[0].category, FindingCategory::Bug);
    assert_eq!(legacy_findings[0].confidence, FindingConfidence::High);
    assert!(ro.list_review_jobs(None, None).unwrap().is_empty());
    assert_eq!(ro.stats().unwrap().pending_reviews, 0);

    // Writable open migrates schema seamlessly.
    let migrated = IntentStore::open(legacy_dir.path()).expect("migrate legacy store");
    let after_mig = migrated.get_finding("F-1").expect("get migrated finding");
    assert_eq!(after_mig.mechanism, "Legacy bug");

    // 2. Full review_jobs, extended findings, comments, and learnings roundtrip.
    let dir = TempDir::new().expect("tempdir");
    let store = IntentStore::open(dir.path()).expect("open store");
    let task = store
        .create_task(CreateTaskInput {
            id: Some("REV-X".to_string()),
            title: "Build review engine".to_string(),
            description: "Cross-crate review pipeline".to_string(),
            tier: Some(TaskTier::Arch),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec![],
            owned_paths: vec!["crates/**".to_string()],
        })
        .unwrap();

    let job1 = store
        .enqueue_review_job(EnqueueReviewJobInput {
            task_id: Some(task.id.clone()),
            commit_sha: Some("1111111".to_string()),
            base_ref: Some("main".to_string()),
            review_type: "panel".to_string(),
            panel_models: vec!["gemini".to_string(), "claude".to_string()],
            agent_backend: None,
            prompt_hash: Some("hash1".to_string()),
        })
        .expect("enqueue job1");
    assert_eq!(job1.status, ReviewJobStatus::Pending);

    let job2 = store
        .enqueue_review_job(EnqueueReviewJobInput {
            task_id: Some(task.id.clone()),
            commit_sha: Some("2222222".to_string()),
            base_ref: Some("main".to_string()),
            review_type: "panel".to_string(),
            panel_models: vec!["gemini".to_string()],
            ..Default::default()
        })
        .expect("enqueue job2");

    let superseded = store
        .supersede_pending_reviews(Some(&task.id), Some(&job2.id))
        .expect("supersede old pending");
    assert_eq!(superseded, 1);
    assert_eq!(
        store.get_review_job(&job1.id).unwrap().status,
        ReviewJobStatus::Superseded
    );

    let running = store
        .mark_review_job_running(&job2.id, Some("antigravity"))
        .expect("mark running");
    assert_eq!(running.status, ReviewJobStatus::Running);

    let completed = store
        .complete_review_job(CompleteReviewJobInput {
            id: job2.id.clone(),
            verdict: ReviewVerdict::Fail,
            effort_score: Some(4),
            risk_level: Some(RiskLevel::High),
            summary_md: Some("Found potential race condition.".to_string()),
            walkthrough_layers: vec![WalkthroughFile {
                path: "crates/anvil-intent/src/store.rs".to_string(),
                layer: "Data/Store".to_string(),
                summary: "Adds review_jobs table".to_string(),
            }],
            mermaid_diagram: Some("sequenceDiagram\nA->>B: review".to_string()),
            nitpicks: vec!["Consider helper rename".to_string()],
            panel_models: None,
            agent_backend: None,
            prompt_hash: Some("hash2".to_string()),
            duration_ms: Some(1250),
        })
        .expect("complete review job");
    assert_eq!(completed.status, ReviewJobStatus::Completed);
    assert_eq!(completed.effort_score, Some(4));
    assert_eq!(completed.risk_level, Some(RiskLevel::High));
    assert_eq!(completed.walkthrough_layers.len(), 1);

    let f = store
        .open_finding(OpenFindingInput {
            task_id: Some(task.id.clone()),
            severity: FindingSeverity::High,
            file: "crates/anvil-intent/src/store.rs".to_string(),
            line: Some(120),
            line_end: Some(125),
            category: Some(FindingCategory::Concurrency),
            confidence: Some(FindingConfidence::High),
            mechanism: "Non-atomic read-then-write".to_string(),
            repro_cmd: Some("cargo test -p anvil-intent".to_string()),
            reviewer_model: Some("gemini+claude".to_string()),
            hunk_hash: Some("blake3abc".to_string()),
            suggested_patch: Some("let tx = conn.transaction()?;".to_string()),
            commit_sha: Some("2222222".to_string()),
            review_job_id: Some(job2.id.clone()),
        })
        .expect("open rich finding");
    assert_eq!(f.category, FindingCategory::Concurrency);
    assert_eq!(f.line_end, Some(125));

    let reanchored = store
        .reanchor_finding(&f.id, Some(124), Some(129), Some("blake3def".to_string()))
        .expect("reanchor finding");
    assert_eq!(reanchored.line, Some(124));
    assert_eq!(reanchored.hunk_hash.as_deref(), Some("blake3def"));

    let comment = store
        .add_finding_comment(&f.id, "developer", "Wrapped in transaction now.")
        .expect("add comment");
    assert_eq!(comment.author, "developer");
    assert_eq!(store.list_finding_comments(&f.id).unwrap().len(), 1);

    let learning = store
        .add_learning(CreateLearningInput {
            path_glob: "crates/anvil-intent/**".to_string(),
            pattern: "unwrap_or_default on read_events".to_string(),
            rationale: "Intentional fallback in TUI fast refresh".to_string(),
            source_finding_id: Some(f.id.clone()),
        })
        .expect("add learning");
    assert!(learning.active);
    store.increment_learning_hit(&learning.id).unwrap();
    assert_eq!(store.list_learnings(true).unwrap()[0].hit_count, 1);

    let stats = store.stats().unwrap();
    assert_eq!(stats.completed_reviews, 1);
    assert_eq!(stats.active_learnings, 1);

    store.deactivate_learning(&learning.id).unwrap();
    assert!(store.list_learnings(true).unwrap().is_empty());
    assert_eq!(store.list_learnings(false).unwrap().len(), 1);

    // Path traversal rejection in open_finding + concurrent IMMEDIATE writes + quick_check integrity.
    for bad in ["../escape.rs", "/etc/passwd", "dir/../../secret"] {
        assert!(
            store
                .open_finding(OpenFindingInput {
                    severity: FindingSeverity::Low,
                    file: bad.to_string(),
                    mechanism: "invalid path".to_string(),
                    ..Default::default()
                })
                .is_err()
        );
    }

    let handles: Vec<_> = (0..4)
        .map(|idx| {
            let root = dir.path().to_path_buf();
            std::thread::spawn(move || {
                let s = IntentStore::open(&root).unwrap();
                s.create_task(CreateTaskInput {
                    title: format!("Concurrent task {idx}"),
                    ..Default::default()
                })
                .unwrap();
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(store.list_tasks(Default::default()).unwrap().len(), 5);
    assert!(store.quick_check().is_ok());
    std::fs::write(dir.path().join(".anvil/state.db"), b"not a sqlite file").unwrap();
    assert!(
        IntentStore::open_readonly(dir.path())
            .unwrap()
            .quick_check()
            .is_err()
    );
}
