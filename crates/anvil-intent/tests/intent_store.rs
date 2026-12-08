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

    // 1. Fresh DB initializes WAL mode and stamps PRAGMA user_version = 3.
    let dir = TempDir::new().expect("tempdir");
    let store = IntentStore::open(dir.path()).expect("open store");
    store.quick_check().expect("quick_check clean");
    {
        let conn = rusqlite::Connection::open(dir.path().join(".anvil/state.db")).unwrap();
        let ver: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 3);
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
            guideline_checks: vec![],
            mermaid_diagram: Some("sequenceDiagram\nA->>B: review".to_string()),
            statechart_mermaid: Some("stateDiagram-v2\n[*] --> Active".to_string()),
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
    assert_eq!(
        completed.statechart_mermaid.as_deref(),
        Some("stateDiagram-v2\n[*] --> Active")
    );
    let fetched = store.get_review_job(&completed.id).expect("get review job");
    assert_eq!(
        fetched.statechart_mermaid.as_deref(),
        Some("stateDiagram-v2\n[*] --> Active")
    );

    let f = store
        .open_finding(OpenFindingInput {
            task_id: Some(task.id.clone()),
            severity: FindingSeverity::High,
            title: Some("Non-atomic read-then-write".to_string()),
            guideline_ref: Some("REVIEW.md: Robustness & security".to_string()),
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
    assert_eq!(f.title.as_deref(), Some("Non-atomic read-then-write"));
    assert_eq!(
        f.guideline_ref.as_deref(),
        Some("REVIEW.md: Robustness & security")
    );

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
    assert!(GlobMatcher::compile_one("{a,b}{c,d}{e,f}{g,h}{i,j}{k,l}{m,n}").is_err());

    let bounded_dir = TempDir::new().unwrap();
    let bounded_file = bounded_dir.path().join("big.txt");
    std::fs::write(&bounded_file, "abcdef").unwrap();
    assert!(anvil_intent::read_bounded_file(&bounded_file, 4, "big").is_err());
    #[cfg(unix)]
    {
        let sym = bounded_dir.path().join("sym.txt");
        std::os::unix::fs::symlink(&bounded_file, &sym).unwrap();
        assert!(anvil_intent::read_bounded_file(&sym, 64, "sym").is_err());
    }

    let glob_store = anvil_intent::IntentStore::open(bounded_dir.path()).unwrap();
    assert!(
        glob_store
            .create_task(anvil_intent::CreateTaskInput {
                title: "Bad glob".to_string(),
                owned_paths: vec!["src/[bad".to_string()],
                ..Default::default()
            })
            .is_err()
    );
    let ok_task = glob_store
        .create_task(anvil_intent::CreateTaskInput {
            title: "Good glob".to_string(),
            owned_paths: vec!["src/**".to_string()],
            ..Default::default()
        })
        .unwrap();
    assert!(
        glob_store
            .update_task(anvil_intent::UpdateTaskInput {
                id: ok_task.id,
                owned_paths: Some(vec!["src/{unclosed".to_string()]),
                ..Default::default()
            })
            .is_err()
    );
    assert!(
        glob_store
            .add_learning(anvil_intent::CreateLearningInput {
                path_glob: "crates/[bad".to_string(),
                pattern: "x".to_string(),
                rationale: "y".to_string(),
                source_finding_id: None,
            })
            .is_err()
    );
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

#[test]
fn verify_steps_and_worker_config_behave_safely() {
    use anvil_intent::{VerifyProfile, load_worker_config, parse_repo_policy_str};
    use std::str::FromStr;

    assert_eq!(
        VerifyProfile::from_str("quick").unwrap(),
        VerifyProfile::Quick
    );
    assert_eq!(
        VerifyProfile::from_str("standard").unwrap(),
        VerifyProfile::Standard
    );
    assert_eq!(
        VerifyProfile::from_str("release").unwrap(),
        VerifyProfile::Release
    );
    assert!(VerifyProfile::from_str("nightly").is_err());

    let policy = parse_repo_policy_str(
        r#"{
            "verify_steps": [
                {
                    "name": "smoke-ui",
                    "kind": "runtime",
                    "profiles": ["standard", "release"],
                    "artifact_paths": ["shots/ui.png"],
                    "benchmark": {
                        "metric_name": "p95_ms",
                        "unit": "ms",
                        "stdout_prefix": "BENCH_P95=",
                        "max_value": 250.0,
                        "max_regression_pct": 15.0
                    }
                },
                {
                    "name": "tlaplus-model",
                    "kind": "formal",
                    "profiles": ["release"],
                    "trigger_paths": ["src/consensus/**"]
                }
            ]
        }"#,
    )
    .unwrap();
    assert_eq!(policy.verify_steps.len(), 2);
    assert_eq!(policy.verify_steps[0].kind, "runtime");

    // Declarative policy must reject executable `command` inside verify_steps, duplicate names, and path traversal.
    assert!(
        parse_repo_policy_str(
            r#"{"verify_steps":[{"name":"bad","kind":"runtime","command":["sh","-c","id"]}]}"#
        )
        .is_err()
    );
    assert!(
        parse_repo_policy_str(
            r#"{"verify_steps":[{"name":"dup","kind":"runtime"},{"name":"dup","kind":"formal"}]}"#
        )
        .is_err()
    );
    assert!(
        parse_repo_policy_str(
            r#"{"verify_steps":[{"name":"esc","kind":"runtime","artifact_paths":["../out.png"]}]}"#
        )
        .is_err()
    );
    assert!(parse_repo_policy_str(r#"{"panel_agents":[],"auto_run_worker":true}"#).is_err());

    // WorkerConfig validates local `verify_commands` cleanly.
    let ws = TempDir::new().unwrap();
    std::fs::create_dir_all(ws.path().join(".anvil")).unwrap();
    std::fs::write(
        ws.path().join(".anvil/worker.json"),
        r#"{
            "auto_run_worker": false,
            "verify_commands": {
                "smoke-ui": { "command": ["/bin/sh", "-c", "echo ok"], "timeout_secs": 30 }
            }
        }"#,
    )
    .unwrap();
    let worker = load_worker_config(ws.path()).unwrap();
    assert_eq!(worker.verify_commands["smoke-ui"].timeout_secs, Some(30));

    std::fs::write(
        ws.path().join(".anvil/worker.json"),
        r#"{"verify_commands":{"empty":{"command":[]}}}"#,
    )
    .unwrap();
    assert!(load_worker_config(ws.path()).is_err());
    std::fs::write(
        ws.path().join(".anvil/worker.json"),
        r#"{"panel_agents":[{"name":"bad","command":"","timeout_secs":0}]}"#,
    )
    .unwrap();
    assert!(load_worker_config(ws.path()).is_err());
}

fn init_legacy_db(user_version: i64, sql: &str) -> (TempDir, std::path::PathBuf) {
    let ws = TempDir::new().unwrap();
    std::fs::create_dir_all(ws.path().join(".anvil")).unwrap();
    let db_path = ws.path().join(".anvil/state.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.pragma_update(None, "user_version", user_version)
        .unwrap();
    conn.execute_batch(sql).unwrap();
    (ws, db_path)
}

#[test]
fn feature_map_validates_schema_globs_verify_refs_and_resolves() {
    use anvil_intent::{parse_repo_policy_str, resolve_feature};

    let policy = parse_repo_policy_str(
        r#"{
            "verify_steps": [
                { "name": "auth-e2e", "kind": "runtime", "profiles": ["standard", "release"] }
            ],
            "features": {
                "auth": {
                    "description": "User authentication and session lease checks",
                    "paths": ["src/auth/**"],
                    "entry_points": ["login()"],
                    "user_flows": ["Enter credentials -> issue token"],
                    "verify_steps": ["auth-e2e"],
                    "runtime_evidence": ["auth-flow.png"]
                }
            }
        }"#,
    )
    .unwrap();
    assert_eq!(policy.features["auth"].verify_steps, vec!["auth-e2e"]);

    // Reject empty description, empty paths, invalid glob, and unknown verify_steps ref.
    assert!(
        parse_repo_policy_str(r#"{"features":{"a":{"description":"","paths":["src/**"]}}}"#)
            .is_err()
    );
    assert!(
        parse_repo_policy_str(r#"{"features":{"a":{"description":"ok","paths":[]}}}"#).is_err()
    );
    assert!(
        parse_repo_policy_str(r#"{"features":{"a":{"description":"ok","paths":["src/[bad"]}}}"#)
            .is_err()
    );
    assert!(
        parse_repo_policy_str(
            r#"{"features":{"a":{"description":"ok","paths":["src/**"],"verify_steps":["missing"]}}}"#
        )
        .is_err()
    );

    let ws = TempDir::new().unwrap();
    assert!(resolve_feature(ws.path(), "auth").is_err());
    std::fs::write(
        ws.path().join("anvil.json"),
        r#"{
            "features": {
                "auth": {
                    "description": "Login flow",
                    "paths": ["src/auth/**"],
                    "entry_points": ["login"],
                    "user_flows": ["sign in"]
                }
            }
        }"#,
    )
    .unwrap();
    let feat = resolve_feature(ws.path(), "auth").unwrap();
    assert_eq!(feat.description, "Login flow");
    assert_eq!(feat.paths, vec!["src/auth/**"]);
    let err = resolve_feature(ws.path(), "billing").unwrap_err();
    assert!(err.to_string().contains("auth"));
}

#[test]
fn trust_zones_elevate_critical_quick_tasks_and_gate_auto_merge() {
    use anvil_intent::{CreateTaskInput, IntentStore, TaskMode, TaskTier};

    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("anvil.json"),
        r#"{
            "trust_zones": {
                "critical_paths": ["src/auth/**"],
                "guarded_paths": ["src/ui/**"],
                "allow_auto_approve_guarded": false
            }
        }"#,
    )
    .unwrap();

    let store = IntentStore::open(dir.path()).unwrap();
    store
        .create_task(CreateTaskInput {
            id: Some("CRIT-1".to_string()),
            title: "Tiny auth tweak".to_string(),
            tier: Some(TaskTier::Quick),
            mode: Some(TaskMode::Implement),
            owned_paths: vec!["src/auth/token.rs".to_string()],
            ..Default::default()
        })
        .unwrap();
    let crit_card = store.get_card("CRIT-1").unwrap();
    assert_eq!(crit_card.scale_route.tier, TaskTier::Standard);
    assert_eq!(
        crit_card.scale_route.trust_zone.as_deref(),
        Some("critical")
    );
    assert!(!crit_card.scale_route.auto_merge_allowed);
    assert!(crit_card.scale_route.requires_adversarial_review);
    assert!(
        crit_card
            .scale_route
            .review_lenses
            .iter()
            .any(|l| l == "security")
    );
    assert!(
        store
            .get_card_yaml("CRIT-1")
            .unwrap()
            .contains("trust_zone: critical")
    );

    store
        .create_task(CreateTaskInput {
            id: Some("GUARD-1".to_string()),
            title: "UI spacing tweak".to_string(),
            tier: Some(TaskTier::Quick),
            mode: Some(TaskMode::Implement),
            owned_paths: vec!["src/ui/card.rs".to_string()],
            ..Default::default()
        })
        .unwrap();
    let guard_card = store.get_card("GUARD-1").unwrap();
    assert_eq!(
        guard_card.scale_route.trust_zone.as_deref(),
        Some("guarded")
    );
    assert!(!guard_card.scale_route.auto_merge_allowed);
    assert!(guard_card.scale_route.requires_adversarial_review);

    store
        .create_task(CreateTaskInput {
            id: Some("LEAF-1".to_string()),
            title: "Safe helper tweak".to_string(),
            tier: Some(TaskTier::Quick),
            mode: Some(TaskMode::Implement),
            owned_paths: vec!["src/util.rs".to_string()],
            ..Default::default()
        })
        .unwrap();
    let leaf_card = store.get_card("LEAF-1").unwrap();
    assert_eq!(leaf_card.scale_route.tier, TaskTier::Quick);
    assert!(leaf_card.scale_route.trust_zone.is_none());
    assert!(leaf_card.scale_route.auto_merge_allowed);

    // Standard/Arch tasks in guarded_paths never become auto_merge_allowed even when allow_auto_approve_guarded is true.
    std::fs::write(
        dir.path().join("anvil.json"),
        r#"{
            "trust_zones": {
                "critical_paths": ["src/auth/**"],
                "guarded_paths": ["src/ui/**"],
                "allow_auto_approve_guarded": true
            }
        }"#,
    )
    .unwrap();
    for (tid, tier) in [("STD-G", TaskTier::Standard), ("ARCH-G", TaskTier::Arch)] {
        store
            .create_task(CreateTaskInput {
                id: Some(tid.to_string()),
                title: "Guarded non-quick task".to_string(),
                tier: Some(tier),
                mode: Some(TaskMode::Implement),
                owned_paths: vec!["src/ui/card.rs".to_string()],
                ..Default::default()
            })
            .unwrap();
        let card = store.get_card(tid).unwrap();
        assert_eq!(card.scale_route.trust_zone.as_deref(), Some("guarded"));
        assert!(!card.scale_route.auto_merge_allowed);
    }

    // get_card must fail closed when anvil.json is malformed rather than silently dropping trust_zones.
    std::fs::write(dir.path().join("anvil.json"), r#"{"command": ["sh"]}"#).unwrap();
    assert!(store.get_card("CRIT-1").is_err());
}

#[test]
fn schema_v3_migrates_v2_findings_and_guideline_checks_safely() {
    use anvil_intent::{
        CompleteReviewJobInput, FindingSeverity, GuidelineCheck, GuidelineCheckStatus, IntentStore,
        OpenFindingInput, ReviewJobStatus, ReviewVerdict,
    };

    let legacy_ws = TempDir::new().unwrap();
    std::fs::create_dir_all(legacy_ws.path().join(".anvil")).unwrap();
    let db_path = legacy_ws.path().join(".anvil/state.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "user_version", 2i64).unwrap();
        conn.execute_batch(
            "CREATE TABLE counters (name TEXT PRIMARY KEY, value INTEGER NOT NULL);
             CREATE TABLE tasks (id TEXT PRIMARY KEY);
             CREATE TABLE findings (
                id TEXT PRIMARY KEY, task_id TEXT, severity TEXT NOT NULL,
                category TEXT NOT NULL DEFAULT 'bug', confidence TEXT NOT NULL DEFAULT 'high',
                file TEXT NOT NULL, line INTEGER, line_end INTEGER, mechanism TEXT NOT NULL,
                repro_cmd TEXT, reviewer_model TEXT, hunk_hash TEXT, suggested_patch TEXT,
                commit_sha TEXT, review_job_id TEXT, status TEXT NOT NULL, resolved_sha TEXT,
                resolution_note TEXT, created_at TEXT NOT NULL, resolved_at TEXT
             );
             CREATE TABLE review_jobs (
                id TEXT PRIMARY KEY, task_id TEXT, commit_sha TEXT, base_ref TEXT,
                review_type TEXT NOT NULL, panel_models_json TEXT NOT NULL DEFAULT '[]',
                agent_backend TEXT, status TEXT NOT NULL, verdict TEXT, effort_score INTEGER,
                risk_level TEXT, summary_md TEXT, walkthrough_layers_json TEXT NOT NULL DEFAULT '[]',
                mermaid_diagram TEXT, statechart_mermaid TEXT, nitpicks_json TEXT NOT NULL DEFAULT '[]',
                prompt_hash TEXT, error_msg TEXT, duration_ms INTEGER, created_at TEXT NOT NULL,
                finished_at TEXT
             );
             INSERT INTO findings (id, severity, file, line, mechanism, status, created_at)
             VALUES (
                'F-LEGACY',
                'high',
                'src/lib.rs',
                12,
                'Unbounded loop skips e.g. trailing bytes. Secondary details follow here.',
                'open',
                '2026-01-01T00:00:00Z'
             );
             INSERT INTO review_jobs (id, review_type, status, verdict, created_at)
             VALUES ('REV-LEGACY', 'standard', 'completed', 'pass', '2026-01-01T00:00:00Z');",
        )
        .unwrap();
    }

    // Read-only access on unmigrated v2 DB succeeds without upgrading schema.
    let ro = IntentStore::open_readonly(legacy_ws.path()).unwrap();
    let legacy_findings = ro.list_findings(None, true).unwrap();
    assert_eq!(legacy_findings.len(), 1);
    assert!(legacy_findings[0].title.is_none());
    assert!(legacy_findings[0].guideline_ref.is_none());
    assert_eq!(
        legacy_findings[0].display_title(),
        "Unbounded loop skips e.g. trailing bytes"
    );
    let legacy_jobs = ro.list_review_jobs(None, None).unwrap();
    assert_eq!(legacy_jobs.len(), 1);
    assert_eq!(legacy_jobs[0].status, ReviewJobStatus::Completed);
    assert!(legacy_jobs[0].guideline_checks.is_empty());
    drop(ro);

    // Writable open migrates to v3 and persists title, guideline_ref, and guideline_checks.
    let rw = IntentStore::open(legacy_ws.path()).unwrap();
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let ver: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ver, 3);
    drop(conn);

    let updated_job = rw
        .complete_review_job(CompleteReviewJobInput {
            id: "REV-LEGACY".to_string(),
            verdict: ReviewVerdict::Pass,
            effort_score: Some(2),
            risk_level: None,
            summary_md: Some("Migrated v3".to_string()),
            walkthrough_layers: vec![],
            guideline_checks: vec![GuidelineCheck {
                guideline: "REVIEW.md: Robustness & security".to_string(),
                status: GuidelineCheckStatus::Pass,
                note: "Verified error handling".to_string(),
            }],
            mermaid_diagram: None,
            statechart_mermaid: None,
            nitpicks: vec![],
            panel_models: None,
            agent_backend: None,
            prompt_hash: None,
            duration_ms: Some(15),
        })
        .unwrap();
    assert_eq!(updated_job.guideline_checks.len(), 1);
    assert_eq!(
        updated_job.guideline_checks[0].status,
        GuidelineCheckStatus::Pass
    );

    let opened = rw
        .open_finding(OpenFindingInput {
            severity: FindingSeverity::Medium,
            title: Some("  Check UTF-8 title clamping — café ☕  ".to_string()),
            guideline_ref: Some("REVIEW.md: Keep tests minimal".to_string()),
            file: "src/lib.rs".to_string(),
            line: Some(4),
            mechanism: "Full explanation".to_string(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        opened.title.as_deref(),
        Some("Check UTF-8 title clamping — café ☕")
    );
    assert_eq!(
        opened.guideline_ref.as_deref(),
        Some("REVIEW.md: Keep tests minimal")
    );
    assert_eq!(
        opened.display_title(),
        "Check UTF-8 title clamping — café ☕"
    );

    let blank_title = rw
        .open_finding(OpenFindingInput {
            severity: FindingSeverity::Low,
            title: Some("   ".to_string()),
            guideline_ref: Some(" ".to_string()),
            file: "src/lib.rs".to_string(),
            mechanism: "Single headline spanning café ☕ ".repeat(6),
            ..Default::default()
        })
        .unwrap();
    assert!(blank_title.title.is_none());
    assert!(blank_title.guideline_ref.is_none());
    assert!(blank_title.display_title().ends_with('…'));
    assert!(blank_title.display_title().chars().count() <= 96);
}

#[test]
fn schema_v1_to_v3_without_v3_columns_reads_and_migrates_safely() {
    use anvil_intent::{CompleteReviewJobInput, IntentStore, ReviewJobStatus, ReviewVerdict};

    let (v1_ws, db_path) = init_legacy_db(
        1,
        "CREATE TABLE counters (name TEXT PRIMARY KEY, value INTEGER NOT NULL);
         CREATE TABLE tasks (id TEXT PRIMARY KEY);
         CREATE TABLE findings (
            id TEXT PRIMARY KEY, task_id TEXT, severity TEXT NOT NULL,
            category TEXT NOT NULL DEFAULT 'bug', confidence TEXT NOT NULL DEFAULT 'high',
            file TEXT NOT NULL, line INTEGER, line_end INTEGER, mechanism TEXT NOT NULL,
            repro_cmd TEXT, reviewer_model TEXT, hunk_hash TEXT, suggested_patch TEXT,
            commit_sha TEXT, review_job_id TEXT, status TEXT NOT NULL, resolved_sha TEXT,
            resolution_note TEXT, created_at TEXT NOT NULL, resolved_at TEXT
         );
         CREATE TABLE review_jobs (
            id TEXT PRIMARY KEY, task_id TEXT, commit_sha TEXT, base_ref TEXT,
            review_type TEXT NOT NULL, panel_models_json TEXT NOT NULL DEFAULT '[]',
            agent_backend TEXT, status TEXT NOT NULL, verdict TEXT, effort_score INTEGER,
            risk_level TEXT, summary_md TEXT, walkthrough_layers_json TEXT NOT NULL DEFAULT '[]',
            mermaid_diagram TEXT, nitpicks_json TEXT NOT NULL DEFAULT '[]',
            prompt_hash TEXT, error_msg TEXT, duration_ms INTEGER, created_at TEXT NOT NULL,
            finished_at TEXT
         );
         INSERT INTO findings (id, severity, file, line, mechanism, status, created_at)
         VALUES ('F-V1', 'medium', 'src/lib.rs', 3, 'Legacy v1 finding', 'open', '2026-01-01T00:00:00Z');
         INSERT INTO review_jobs (id, review_type, status, verdict, created_at)
         VALUES ('REV-V1', 'standard', 'completed', 'pass', '2026-01-01T00:00:00Z');",
    );

    let ro = IntentStore::open_readonly(v1_ws.path()).unwrap();
    let f_list = ro.list_findings(None, true).unwrap();
    assert_eq!(f_list.len(), 1);
    assert_eq!(f_list[0].id, "F-V1");
    assert!(f_list[0].title.is_none());
    let j_list = ro.list_review_jobs(None, None).unwrap();
    assert_eq!(j_list.len(), 1);
    assert_eq!(j_list[0].status, ReviewJobStatus::Completed);
    assert!(j_list[0].statechart_mermaid.is_none());
    assert!(j_list[0].guideline_checks.is_empty());
    drop(ro);

    let rw = IntentStore::open(v1_ws.path()).unwrap();
    let migrated_job = rw.get_review_job("REV-V1").unwrap();
    assert!(migrated_job.statechart_mermaid.is_none());
    assert!(migrated_job.guideline_checks.is_empty());
    let updated = rw
        .complete_review_job(CompleteReviewJobInput {
            id: "REV-V1".to_string(),
            verdict: ReviewVerdict::Pass,
            effort_score: Some(2),
            risk_level: None,
            summary_md: Some("Migrated".to_string()),
            walkthrough_layers: vec![],
            guideline_checks: vec![],
            mermaid_diagram: None,
            statechart_mermaid: Some("stateDiagram-v2\n[*] --> Ready".to_string()),
            nitpicks: vec![],
            panel_models: None,
            agent_backend: None,
            prompt_hash: None,
            duration_ms: Some(12),
        })
        .unwrap();
    assert_eq!(
        updated.statechart_mermaid.as_deref(),
        Some("stateDiagram-v2\n[*] --> Ready")
    );
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let ver: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ver, 3);
}

#[test]
fn stop_hook_policy_and_safe_io_shell_primitives() {
    use anvil_intent::{
        StopHookMode, VerifyProfile, parse_repo_policy_str, shell_quote_posix, validate_safe_token,
        write_safe_under_root,
    };

    let default_policy = parse_repo_policy_str("{}").unwrap();
    assert_eq!(default_policy.stop_hook.mode, StopHookMode::Policy);
    assert_eq!(default_policy.stop_hook.profile, VerifyProfile::Quick);
    assert_eq!(default_policy.stop_hook.max_retries, 2);

    let custom = parse_repo_policy_str(
        r#"{"stop_hook":{"mode":"verify","profile":"standard","max_retries":3}}"#,
    )
    .unwrap();
    assert_eq!(custom.stop_hook.mode, StopHookMode::Verify);
    assert_eq!(custom.stop_hook.profile, VerifyProfile::Standard);
    assert_eq!(custom.stop_hook.max_retries, 3);

    assert!(parse_repo_policy_str(r#"{"stop_hook":{"max_retries":6}}"#).is_err());
    assert!(parse_repo_policy_str(r#"{"stop_hook":{"unknown":true}}"#).is_err());

    assert_eq!(
        shell_quote_posix("/opt/my's/anvil").unwrap(),
        "'/opt/my'\\''s/anvil'"
    );
    assert!(shell_quote_posix("bad\0arg").is_err());

    assert!(validate_safe_token("ref", "origin/main").is_ok());
    assert!(validate_safe_token("ref", "--exec").is_err());
    assert!(validate_safe_token("ref", "a b").is_err());

    let dir = TempDir::new().unwrap();
    write_safe_under_root(
        dir.path(),
        std::path::Path::new("nested/a.txt"),
        b"ok",
        false,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("nested/a.txt")).unwrap(),
        "ok"
    );

    #[cfg(unix)]
    {
        let outside = TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("linkdir")).unwrap();
        assert!(
            write_safe_under_root(
                dir.path(),
                std::path::Path::new("linkdir/escape.txt"),
                b"nope",
                false
            )
            .is_err()
        );
    }
}

#[test]
fn update_repo_policy_and_save_worker_config_preserve_sections_and_validate() {
    use anvil_intent::{
        StopHookMode, VerifyProfile, WorkerConfig, builtin_agent_preset, load_repo_policy,
        load_worker_config, save_worker_config, update_repo_policy,
    };

    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert!(update_repo_policy(root, |_| Ok(())).is_err());

    let initial = r#"{
  "markdown_guard": { "enabled": true, "allow_new_globs": ["README.md"], "governance_paths": [] },
  "features": {
    "core": { "description": "Core", "paths": ["src/**"], "entry_points": [], "user_flows": [] }
  }
}
"#;
    std::fs::write(root.join("anvil.json"), initial).unwrap();

    let updated = update_repo_policy(root, |p| {
        p.stop_hook.mode = StopHookMode::Verify;
        p.stop_hook.profile = VerifyProfile::Release;
        p.comment_guard.forbid_inline_comments = true;
        Ok(())
    })
    .unwrap();
    assert_eq!(updated.stop_hook.mode, StopHookMode::Verify);
    assert_eq!(updated.stop_hook.profile, VerifyProfile::Release);
    assert!(updated.comment_guard.forbid_inline_comments);

    let raw_after = std::fs::read_to_string(root.join("anvil.json")).unwrap();
    let parsed_val: serde_json::Value = serde_json::from_str(&raw_after).unwrap();
    assert!(parsed_val["features"]["core"].get("verify_steps").is_none());
    assert_eq!(
        load_repo_policy(root).unwrap().unwrap().stop_hook.mode,
        StopHookMode::Verify
    );

    assert!(
        update_repo_policy(root, |p| {
            p.stop_hook.max_retries = 9;
            Ok(())
        })
        .is_err()
    );

    let worker = WorkerConfig {
        auto_run_worker: true,
        panel_agents: vec![builtin_agent_preset("claude").expect("claude preset")],
        ..Default::default()
    };
    save_worker_config(root, &worker).unwrap();
    let loaded = load_worker_config(root).unwrap();
    assert!(loaded.auto_run_worker);
    assert_eq!(loaded.panel_agents.len(), 1);
    assert_eq!(loaded.panel_agents[0].name, "claude");
}
