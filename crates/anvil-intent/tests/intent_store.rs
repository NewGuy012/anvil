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

    // Verify `read_recent_events` on logs > 64 KiB both in the tail window and on large-event fallback.
    let big_pad = "x".repeat(5_000);
    for idx in 0..18 {
        reopened
            .record_commit_event(&format!("sha-{idx}"), Some("main"), &big_pad)
            .unwrap();
    }
    let recent_tail = reopened.read_recent_events(3).unwrap();
    assert_eq!(recent_tail.len(), 3);
    assert_eq!(recent_tail[0].payload["sha"], "sha-17");
    let recent_all = reopened.read_recent_events(20).unwrap();
    assert_eq!(recent_all.len(), 20);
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
fn review_jobs_comments_learnings_and_schema_version_work_end_to_end() {
    use anvil_intent::{
        CompleteReviewJobInput, CreateLearningInput, EnqueueReviewJobInput, FindingCategory,
        FindingConfidence, ReviewJobStatus, ReviewVerdict, RiskLevel, WalkthroughFile,
    };

    // 1. Fresh DB initializes WAL mode and stamps PRAGMA user_version = 1.
    let dir = TempDir::new().expect("tempdir");
    let store = IntentStore::open(dir.path()).expect("open store");
    store.quick_check().expect("quick_check clean");
    {
        let conn = rusqlite::Connection::open(dir.path().join(".anvil/state.db")).unwrap();
        let ver: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 1);
    }

    // 2. Full review_jobs, extended findings, comments, and learnings roundtrip.
    let _ = (FindingCategory::Bug, FindingConfidence::High);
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

#[test]
fn timestamp_rfc3339_and_glob_matcher_behave_accurately() {
    use anvil_intent::{GlobMatcher, Timestamp};

    let t_utc = Timestamp::parse_rfc3339("2024-02-29T23:59:60.123456Z").unwrap();
    assert_eq!(t_utc.format_hms(), "23:59:59");
    assert_eq!(t_utc.to_rfc3339(), "2024-02-29T23:59:59.123456Z");
    let roundtrip = Timestamp::parse_rfc3339(&t_utc.to_rfc3339()).unwrap();
    assert_eq!(roundtrip, t_utc);

    let t_off = Timestamp::parse_rfc3339("2026-12-04T15:00:00-08:00").unwrap();
    assert_eq!(t_off.format_hms(), "23:00:00");
    assert_eq!(t_off.add_secs(90).num_seconds_since(t_off), 90);

    assert!(Timestamp::parse_rfc3339("2025-02-29T00:00:00Z").is_err());
    assert!(Timestamp::parse_rfc3339("2026-13-01T00:00:00Z").is_err());

    let gm = GlobMatcher::compile(&[
        "crates/**".to_string(),
        "src/*.{rs,py}".to_string(),
        "[a-c]?.toml".to_string(),
    ])
    .unwrap();
    assert!(gm.is_match("crates/anvil-intent/src/lib.rs"));
    assert!(gm.is_match("./crates"));
    assert!(!gm.is_match("crates_other/lib.rs"));
    assert!(gm.is_match("src/main.rs"));
    assert!(gm.is_match("src/app.py"));
    assert!(!gm.is_match("src/nested/main.rs"));
    assert!(gm.is_match("a1.toml"));
    assert!(!gm.is_match("d1.toml"));
    assert!(GlobMatcher::compile_one("crates/[unclosed").is_err());
    assert!(GlobMatcher::compile_one("crates/{a,b").is_err());
}

#[test]
fn repo_policy_validates_schema_rejects_exec_keys_and_symlinks() {
    use anvil_intent::{load_repo_policy, parse_repo_policy_str};

    let empty_dir = TempDir::new().unwrap();
    assert!(load_repo_policy(empty_dir.path()).unwrap().is_none());

    let valid = parse_repo_policy_str(
        r#"{
            "markdown_guard": { "enabled": true, "allow_new_globs": ["docs/**"], "governance_paths": ["AGENTS.md"] },
            "comment_guard": { "forbid_suppressions": true, "forbid_skipped_tests": true },
            "structural_rules": [{
                "id": "no-anyhow",
                "files": ["crates/**"],
                "forbid_imports": ["anyhow"],
                "remediation": "Use thiserror."
            }]
        }"#,
    )
    .unwrap();
    assert!(valid.markdown_guard.enabled);
    assert_eq!(valid.structural_rules[0].id, "no-anyhow");

    // Reject executable keys, duplicate IDs, missing remediation, and bad globs.
    assert!(parse_repo_policy_str(r#"{"command": ["sh"]}"#).is_err());
    assert!(parse_repo_policy_str(r#"{"verify_commands": {}}"#).is_err());
    assert!(parse_repo_policy_str(r#"{"unknown_key": true}"#).is_err());
    assert!(
        parse_repo_policy_str(
            r#"{"structural_rules": [{"id": "dup", "files": ["**"], "forbid_imports": ["a"], "remediation": "x"}, {"id": "dup", "files": ["**"], "forbid_imports": ["b"], "remediation": "y"}]}"#
        )
        .is_err()
    );
    assert!(
        parse_repo_policy_str(
            r#"{"structural_rules": [{"id": "empty-rem", "files": ["**"], "forbid_imports": ["a"], "remediation": "  "}]}"#
        )
        .is_err()
    );
    assert!(parse_repo_policy_str(r#"{"markdown_guard": {"allow_new_globs": ["[bad"]}}"#).is_err());

    #[cfg(unix)]
    {
        let out = TempDir::new().unwrap();
        std::fs::write(out.path().join("p.json"), "{}").unwrap();
        let sym_ws = TempDir::new().unwrap();
        std::os::unix::fs::symlink(out.path().join("p.json"), sym_ws.path().join("anvil.json"))
            .unwrap();
        assert!(load_repo_policy(sym_ws.path()).is_err());
    }
}
