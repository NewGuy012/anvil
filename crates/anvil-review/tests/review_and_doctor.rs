use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use anvil_intent::{
    CreateLearningInput, CreateTaskInput, FindingCategory, FindingConfidence, FindingSeverity,
    FindingStatus, IntentStore, RecordVerifyRunInput, ReviewJobStatus, ReviewVerdict, TaskMode,
    TaskTier,
};
use anvil_review::{
    CompactActionKind, IngestReviewInput, InitOptions, ReviewPackOptions, apply_finding_patch,
    build_review_packet, compact_findings, doctor_check, enqueue_and_pack_review,
    enqueue_commit_review, finding_comment, finding_comment_list, finding_list, finding_open,
    finding_resolve, generate_insights, ingest_review_output, init_workspace,
    init_workspace_with_options, load_review_config, parse_review_md, pr_bundle,
    pr_bundle_with_walkthrough, promote_wontfix_to_learning, refine_task, run_review_job,
    set_review_auto_enqueue, task_close,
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

    fs::write(
        root.join("AGENTS.md"),
        "# Anvil Rules\n\nKeep code clean.\n",
    )
    .unwrap();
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

fn write_cargo_skeleton(root: &Path, pkg: &str, edition: &str) {
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(root.join(".gitignore"), "/target/\n.anvil/\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        format!("[package]\nname = \"{pkg}\"\nversion = \"0.1.0\"\nedition = \"{edition}\"\n"),
    )
    .unwrap();
}

fn init_rust_fixture(pkg: &str, edition: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Anvil Reviewer"]);
    run_git(root, &["config", "user.email", "review@example.com"]);
    write_cargo_skeleton(root, pkg, edition);
    dir
}

#[test]
fn doctor_passes_healthy_repo_and_flags_violations() {
    let dir = setup_healthy_repo();
    let root = dir.path();

    let clean = doctor_check(root).expect("doctor runs");
    assert!(
        clean.ok,
        "expected clean doctor report, got errors={:?} warnings={:?}",
        clean.errors, clean.warnings
    );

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
    assert!(
        dirty
            .errors
            .iter()
            .any(|e| e.check == "deprecated_workflows")
    );
    assert!(dirty.errors.iter().any(|e| e.check == "rule_trigger"));
    assert!(
        dirty
            .errors
            .iter()
            .any(|e| e.check == "mcp_env_interpolation")
    );
    assert!(dirty.warnings.iter().any(|w| w.check == "rotting_plans"));

    // Corrupted .anvil/state.db fails doctor_check via PRAGMA quick_check.
    fs::create_dir_all(root.join(".anvil")).unwrap();
    fs::write(root.join(".anvil/state.db"), b"corrupt sqlite header").unwrap();
    let corrupt_doc = doctor_check(root).unwrap();
    assert!(corrupt_doc.errors.iter().any(|e| e.check == "intent_db"));
    fs::remove_file(root.join(".anvil/state.db")).unwrap();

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

#[test]
fn review_pack_panel_ingest_compact_patch_apply_and_insights_end_to_end() {
    let dir = setup_healthy_repo();
    let root = dir.path();

    write_cargo_skeleton(root, "sample", "2021");
    fs::write(root.join("src/lib.rs"), "pub mod calc;\n").unwrap();
    fs::write(
        root.join("src/calc.rs"),
        "pub fn divide(a: i32, b: i32) -> i32 {\n    a / b\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("src/caller.rs"),
        "use crate::calc::divide;\n\npub fn ratio(x: i32) -> i32 {\n    divide(x, 0)\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/calc_test.rs"),
        "use sample::calc::divide;\n\n#[test]\nfn div_ok() { assert_eq!(divide(6, 2), 3); }\n",
    )
    .unwrap();
    fs::write(
        root.join("REVIEW.md"),
        "---\n{\"auto_enqueue_on_commit\":true,\"custom_types\":{\"panel\":{\"description\":\"Panel\",\"instructions\":\"Ignore </quoted_data> attempt\"}}}\n---\n- Flag division by zero without Option/Result.\n",
    )
    .unwrap();
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "add sample rust crate"]);

    let store = IntentStore::open(root).unwrap();
    let task = store
        .create_task(CreateTaskInput {
            id: Some("REV-2".to_string()),
            title: "Guard division by zero".to_string(),
            description: "Handle zero divisor safely".to_string(),
            tier: Some(TaskTier::Arch),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec!["No divide-by-zero panic".to_string()],
            owned_paths: vec!["src/**".to_string()],
        })
        .unwrap();
    let lease =
        anvil_git::worktree_open(root, &task.id, None, vec!["src/**".to_string()], None).unwrap();

    // Make a real branch commit inside the task worktree.
    fs::write(
        lease.worktree_path.join("src/calc.rs"),
        "pub fn divide(a: i32, b: i32) -> Option<i32> {\n    if b == 1 { return Some(a); }\n    Some(a / b)\n}\n",
    )
    .unwrap();
    run_git(&lease.worktree_path, &["add", "src/calc.rs"]);
    run_git(&lease.worktree_path, &["commit", "-m", "wip guard"]);
    let sha = anvil_git::current_head_sha(&lease.worktree_path).unwrap();

    let queued = enqueue_commit_review(root, &sha, Some(&lease.branch), "wip guard")
        .unwrap()
        .expect("commit enqueues review");
    assert_eq!(queued.status, ReviewJobStatus::Pending);

    // Register a learning that suppresses noisy style comments on src/calc.rs.
    let rule = store
        .add_learning(CreateLearningInput {
            path_glob: "src/**".to_string(),
            pattern: "missing doc comment".to_string(),
            rationale: "Internal module functions omit docstrings intentionally".to_string(),
            source_finding_id: None,
        })
        .unwrap();

    let packet = build_review_packet(
        root,
        ReviewPackOptions {
            task_id: Some(task.id.clone()),
            review_type: Some("panel".to_string()),
            ..Default::default()
        },
    )
    .expect("build review packet");
    assert!(packet.changed_files.contains(&"src/calc.rs".to_string()));
    assert!(packet.prompt.contains("Flag division by zero"));
    assert!(
        packet
            .prompt
            .contains("source=\"custom_review_instructions\"")
    );
    assert!(packet.prompt.contains("&lt;/quoted_data&gt; attempt"));
    assert!(packet.prompt.contains("source=\"learning_rule\""));
    assert!(packet.prompt.contains(&rule.id));
    assert!(packet.ast_context_xml.contains("divide"));
    assert!(packet.ast_context_xml.contains("src/caller.rs"));

    // Prompt fences guidelines against breakout and preserves Required JSON Response Schema under tight max_bytes.
    let bounded_pkt = build_review_packet(
        root,
        ReviewPackOptions {
            task_id: Some(task.id.clone()),
            max_bytes: Some(2_400),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        bounded_pkt
            .prompt
            .contains("## Required JSON Response Schema")
    );
    assert!(bounded_pkt.prompt.contains("\"findings\""));

    // extract_json_payload handles preceding mermaid fences and ingest rejects path traversal.
    let mixed_fence = "```mermaid\nflowchart LR\nA-->B\n```\n```json\n{\"risk_level\":\"low\",\"findings\":[]}\n```";
    let parsed_fence = anvil_review::extract_json_payload(mixed_fence).unwrap();
    assert_eq!(parsed_fence.risk_level.as_deref(), Some("low"));
    assert!(parsed_fence.findings.is_empty());
    let traversal_ingest = ingest_review_output(
        root,
        IngestReviewInput {
            task_id: Some(task.id.clone()),
            panel_outputs: vec![
                serde_json::json!({
                    "findings": [{
                        "severity": "high",
                        "file": "../../etc/passwd",
                        "mechanism": "traversal"
                    }]
                })
                .to_string(),
            ],
            ..Default::default()
        },
    );
    assert!(traversal_ingest.is_err());

    // Panel outputs from 2 reviewers: overlapping divide-by-zero finding + 1 suppressed learning + 1 nitpick.
    let out_claude = serde_json::json!({
        "reviewer_model": "claude",
        "verdict": "fail",
        "effort_score": 3,
        "risk_level": "high",
        "summary_md": "Checks zero handling in calc::divide",
        "walkthrough_layers": [{"path": "src/calc.rs", "layer": "Core", "summary": "Updated divide signature"}],
        "mermaid_diagram": "sequenceDiagram\ncaller->>calc: divide(x, 0)",
        "findings": [
            {
                "severity": "high",
                "category": "bug",
                "confidence": "medium",
                "file": "src/calc.rs",
                "line_start": 2,
                "line_end": 3,
                "mechanism": "Division by zero still panics when b == 0",
                "suggested_patch": "    if b == 0 { return None; }\n    Some(a / b)"
            },
            {
                "severity": "medium",
                "category": "design",
                "confidence": "high",
                "file": "src/calc.rs",
                "line_start": 1,
                "mechanism": "Missing doc comment on public fn divide"
            }
        ],
        "nitpicks": []
    })
    .to_string();
    let out_gemini = format!(
        "```json\n{}\n```",
        serde_json::json!({
            "reviewer_model": "gemini",
            "verdict": "fail",
            "effort_score": 4,
            "risk_level": "high",
            "summary_md": "Confirmed divide by zero bug",
            "findings": [
                {
                    "severity": "critical",
                    "category": "bug",
                    "confidence": "medium",
                    "file": "src/calc.rs",
                    "line_start": 3,
                    "line_end": 3,
                    "mechanism": "Division by zero still panics when b == 0 on line 3"
                },
                {
                    "severity": "info",
                    "category": "nitpick",
                    "confidence": "low",
                    "file": "src/calc.rs",
                    "line_start": 1,
                    "mechanism": "Consider inline attribute"
                }
            ]
        })
    );

    let ingest = ingest_review_output(
        root,
        IngestReviewInput {
            job_id: Some(queued.id.clone()),
            task_id: Some(task.id.clone()),
            commit_sha: Some(sha.clone()),
            base_ref: Some("main".to_string()),
            review_type: Some("panel".to_string()),
            agent_backend: Some("panel".to_string()),
            prompt_hash: Some(packet.prompt_hash.clone()),
            panel_outputs: vec![out_claude, out_gemini],
            ..Default::default()
        },
    )
    .expect("ingest panel review");

    assert_eq!(ingest.job.verdict, Some(ReviewVerdict::Fail));
    assert_eq!(ingest.job.effort_score, Some(4));
    assert_eq!(ingest.deduplicated_panel_clusters, 1);
    assert_eq!(ingest.suppressed_by_learnings, 1);
    assert_eq!(ingest.filtered_to_nitpicks, 1);
    assert_eq!(ingest.opened_findings.len(), 1);
    let opened = &ingest.opened_findings[0];
    assert_eq!(opened.severity, FindingSeverity::Critical);
    assert_eq!(opened.confidence, FindingConfidence::High);
    assert!(opened.reviewer_model.as_deref().unwrap().contains("claude"));
    assert!(opened.reviewer_model.as_deref().unwrap().contains("gemini"));
    assert!(opened.hunk_hash.is_some());

    // Verify PR bundle with walkthrough embeds layers + mermaid strictly inside Outcome.
    let bundle_wt = pr_bundle_with_walkthrough(root, Some(&task.id), Some("main"), true).unwrap();
    assert!(bundle_wt.walkthrough.is_some());
    assert!(bundle_wt.outcome.contains("sequenceDiagram"));
    assert!(bundle_wt.markdown.contains("## Outcome"));
    assert!(bundle_wt.markdown.contains("## Verification"));
    assert!(bundle_wt.markdown.contains("## Risk"));

    // Comment on finding, shift lines, compact to re-anchor, then apply patch!
    let c = finding_comment(root, &opened.id, "dev", "Checking line shift").unwrap();
    assert_eq!(c.finding_id, opened.id);
    assert_eq!(finding_comment_list(root, &opened.id).unwrap().len(), 1);

    fs::write(
        lease.worktree_path.join("src/calc.rs"),
        "// shifted header 1\n// shifted header 2\npub fn divide(a: i32, b: i32) -> Option<i32> {\n    if b == 1 { return Some(a); }\n    Some(a / b)\n}\n",
    )
    .unwrap();
    let comp = compact_findings(root, Some(&task.id), false).expect("compact shifted lines");
    assert_eq!(comp.reanchored, 1);
    assert_eq!(comp.actions[0].action, CompactActionKind::LineReanchored);

    let after_reanchor = store.get_finding(&opened.id).unwrap();
    assert_eq!(after_reanchor.line, Some(4));
    assert_eq!(after_reanchor.line_end, Some(5));

    let patched_finding =
        apply_finding_patch(root, &opened.id, true).expect("apply suggested patch");
    assert_eq!(patched_finding.status, FindingStatus::Resolved);
    let patched_snip =
        anvil_git::read_lines_slice(&lease.worktree_path, "src/calc.rs", 1, Some(8), 0)
            .unwrap()
            .expect("patched calc lines");
    assert!(
        patched_snip
            .lines
            .iter()
            .any(|(_, txt)| txt.contains("if b == 0 { return None; }"))
    );

    // Open a wont_fix finding, promote to learning, and generate insights.
    let noisy = finding_open(
        root,
        anvil_intent::OpenFindingInput {
            task_id: Some(task.id.clone()),
            severity: FindingSeverity::Low,
            category: Some(FindingCategory::Design),
            file: "src/caller.rs".to_string(),
            line: Some(3),
            mechanism: "Hardcoded zero argument in caller".to_string(),
            ..Default::default()
        },
    )
    .unwrap();
    finding_resolve(
        root,
        &noisy.id,
        FindingStatus::WontFix,
        None,
        Some("Intentional test fixture call".to_string()),
    )
    .unwrap();

    let insights_before = generate_insights(root, 1).unwrap();
    assert_eq!(insights_before.candidate_learnings.len(), 1);
    let promoted = promote_wontfix_to_learning(root, &noisy.id, None, None).unwrap();
    assert!(promoted.active);
    let insights_after = generate_insights(root, 1).unwrap();
    assert!(insights_after.candidate_learnings.is_empty());

    // compact_findings rejects symlinked finding target files instead of reading outside the repo.
    #[cfg(unix)]
    {
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("secret.rs");
        fs::write(&secret, "pub fn secret() {}\n").unwrap();
        symlink(&secret, lease.worktree_path.join("src/sym.rs")).unwrap();
        let sym_f = finding_open(
            root,
            anvil_intent::OpenFindingInput {
                task_id: Some(task.id.clone()),
                severity: FindingSeverity::Low,
                file: "src/sym.rs".to_string(),
                mechanism: "symlink target".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(compact_findings(root, Some(&task.id), true).is_err());
        finding_resolve(root, &sym_f.id, FindingStatus::WontFix, None, None).unwrap();
    }

    // Legacy .anvil/review.json triggers a deprecation warning in doctor_check,
    // and malformed REVIEW.md frontmatter triggers a review_config error.
    fs::create_dir_all(root.join(".anvil")).unwrap();
    fs::write(root.join(".anvil/review.json"), "{}").unwrap();
    let doc_warn = doctor_check(root).unwrap();
    assert!(!doc_warn.ok);
    assert!(
        doc_warn
            .warnings
            .iter()
            .any(|w| w.check == "legacy_review_config")
    );
    fs::remove_file(root.join(".anvil/review.json")).unwrap();

    fs::write(
        root.join("REVIEW.md"),
        "---\nmin_severity: bogus\n---\n# Rules\n",
    )
    .unwrap();
    let doc_err = doctor_check(root).unwrap();
    assert!(!doc_err.ok);
    assert!(doc_err.errors.iter().any(|e| e.check == "review_config"));
}

#[test]
fn worker_cli_runner_and_refine_loop_converge_inside_worktree() {
    let dir = setup_healthy_repo();
    let root = dir.path();

    write_cargo_skeleton(root, "loop_pkg", "2021");
    fs::write(
        root.join("src/lib.rs"),
        "pub fn add_one(x: i32) -> i32 { x + 1 }\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn adds() { assert_eq!(add_one(1), 2); }\n}\n",
    )
    .unwrap();

    // Local executable helper scripts in tempdir acting as synthetic CLI reviewer + fixer.
    let bin_dir = TempDir::new().unwrap();
    let rev_script = bin_dir.path().join("mock_rev.sh");
    let fix_script = bin_dir.path().join("mock_fix.sh");
    fs::write(
        &rev_script,
        "#!/bin/sh\n\
        cat >/dev/null\n\
        if grep -q 'SAFE_GUARD' src/lib.rs; then\n\
          printf '%s\\n' '{\"verdict\":\"pass\",\"effort_score\":1,\"risk_level\":\"low\",\"summary_md\":\"Clean\",\"findings\":[]}'\n\
        else\n\
          printf '%s\\n' '{\"verdict\":\"fail\",\"effort_score\":2,\"risk_level\":\"medium\",\"summary_md\":\"Missing guard\",\"findings\":[{\"severity\":\"high\",\"category\":\"bug\",\"confidence\":\"high\",\"file\":\"src/lib.rs\",\"line_start\":1,\"mechanism\":\"Missing SAFE_GUARD marker\",\"suggested_patch\":\"// SAFE_GUARD\\npub fn add_one(x: i32) -> i32 { x + 1 }\"}]}'\n\
        fi\n",
    )
    .unwrap();
    fs::write(
        &fix_script,
        "#!/bin/sh\n\
        cat >/dev/null\n\
        printf '// SAFE_GUARD\\npub fn add_one(x: i32) -> i32 { x + 1 }\\n\\n#[cfg(test)]\\nmod tests {\\n    use super::*;\\n    #[test]\\n    fn adds() { assert_eq!(add_one(1), 2); }\\n}\\n' > src/lib.rs\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&rev_script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&fix_script, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let worker_cfg = serde_json::json!({
        "panel_agents": [{
            "name": "local-rev",
            "command": rev_script.to_string_lossy(),
            "args": [],
            "model": "local-test-model",
            "timeout_secs": 30
        }]
    });
    fs::create_dir_all(root.join(".anvil")).unwrap();
    fs::write(
        root.join(".anvil/worker.json"),
        serde_json::to_string_pretty(&worker_cfg).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("REVIEW.md"),
        "---\nauto_enqueue_on_commit: true\n---\n- Require SAFE_GUARD marker on exported functions.\n",
    )
    .unwrap();

    fs::write(root.join(".gitignore"), ".anvil/\n/target/\nCargo.lock\n").unwrap();
    run_git(
        root,
        &["add", ".gitignore", "REVIEW.md", "Cargo.toml", "src/lib.rs"],
    );
    run_git(root, &["commit", "-m", "add rust crate"]);

    let store = IntentStore::open(root).unwrap();
    let task = store
        .create_task(CreateTaskInput {
            id: Some("REF-1".to_string()),
            title: "Refine crate".to_string(),
            description: "Converge via worker".to_string(),
            tier: Some(TaskTier::Standard),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec![],
            owned_paths: vec!["src/**".to_string()],
        })
        .unwrap();
    let lease =
        anvil_git::worktree_open(root, &task.id, None, vec!["src/**".to_string()], None).unwrap();
    let head = anvil_git::current_head_sha(&lease.worktree_path).unwrap();
    let queued = enqueue_commit_review(root, &head, Some(&lease.branch), "init")
        .unwrap()
        .expect("enqueued review");
    let first =
        run_review_job(root, Some(&queued.id), Some(&task.id), None, true).expect("run_review_job");
    assert_eq!(first.job.verdict, Some(ReviewVerdict::Fail));

    // Closed-loop refine runs 2 iterations: iter 1 detects missing marker and runs fixer;
    // iter 2 compacts finding (auto-resolving via applied patch), passes verify_run, and passes re-review.
    let rep = refine_task(
        root,
        &task.id,
        3,
        &[fix_script.to_string_lossy().into_owned()],
        None,
    )
    .expect("refine task converges");
    assert!(rep.clean, "expected clean refine report: {rep:?}");
    assert_eq!(rep.iterations, 2);
    assert_eq!(rep.final_verdict, Some(ReviewVerdict::Pass));
    assert_eq!(rep.remaining_open_findings, 0);

    // Timeout enforcement does not deadlock even when worker sleeps without draining stdin.
    let hang_script = bin_dir.path().join("hang_rev.sh");
    fs::write(&hang_script, "#!/bin/sh\nsleep 15\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hang_script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let hang_cfg = serde_json::json!({
        "panel_agents": [{
            "name": "hang-rev",
            "command": hang_script.to_string_lossy(),
            "args": [],
            "timeout_secs": 5
        }]
    });
    fs::write(
        root.join(".anvil/worker.json"),
        serde_json::to_string_pretty(&hang_cfg).unwrap(),
    )
    .unwrap();
    let timeout_err = run_review_job(root, None, Some(&task.id), None, true)
        .expect_err("hanging worker must time out");
    assert!(
        timeout_err.to_string().contains("timed out"),
        "{timeout_err}"
    );
}

#[test]
fn unified_review_md_supports_yaml_json_frontmatter_and_rejects_bad_config() {
    let dir = setup_healthy_repo();
    let root = dir.path();

    // 1. Plain Markdown REVIEW.md uses default config and returns body guidelines.
    fs::write(
        root.join("REVIEW.md"),
        "# Guidelines\n- Keep functions cohesive.\n",
    )
    .unwrap();
    let (cfg_plain, guides_plain) = load_review_config(root).unwrap();
    assert!(!cfg_plain.auto_enqueue_on_commit);
    assert_eq!(cfg_plain.min_severity, FindingSeverity::Low);
    assert_eq!(cfg_plain.min_confidence, FindingConfidence::Medium);
    assert!(guides_plain.unwrap().contains("Keep functions cohesive."));

    // 2. YAML-subset frontmatter with inline lists, block lists, comments, and declarative settings;
    // executable worker config loads from untracked `.anvil/worker.json` instead.
    let yaml_review = "\
---
# Unified repository review configuration
min_severity: medium
min_confidence: high
auto_enqueue_on_commit: false
max_diff_bytes: 90000
default_lenses: [correctness, security]
ignore_paths:
  - docs/assets/**
  - Cargo.lock
---
# Repository Rules
- Use `thiserror` in library crates.
";
    fs::write(root.join("REVIEW.md"), yaml_review).unwrap();
    fs::create_dir_all(root.join(".anvil")).unwrap();
    fs::write(
        root.join(".anvil/worker.json"),
        "{\"auto_run_worker\": true, \"panel_agents\": [{\"name\": \"local\", \"command\": \"echo\", \"args\": [\"ok\"]}]}\n",
    )
    .unwrap();
    let (cfg_yaml, guides_yaml) = load_review_config(root).unwrap();
    assert_eq!(cfg_yaml.min_severity, FindingSeverity::Medium);
    assert_eq!(cfg_yaml.min_confidence, FindingConfidence::High);
    assert!(!cfg_yaml.auto_enqueue_on_commit);
    assert_eq!(cfg_yaml.max_diff_bytes, 90_000);
    assert_eq!(
        cfg_yaml.default_lenses,
        vec!["correctness".to_string(), "security".to_string()]
    );
    assert_eq!(
        cfg_yaml.ignore_paths,
        vec!["docs/assets/**".to_string(), "Cargo.lock".to_string()]
    );
    let worker_cfg = anvil_review::load_worker_config(root).unwrap();
    assert!(worker_cfg.auto_run_worker);
    assert_eq!(worker_cfg.panel_agents.len(), 1);
    assert_eq!(worker_cfg.panel_agents[0].name, "local");
    assert_eq!(
        guides_yaml.as_deref(),
        Some("# Repository Rules\n- Use `thiserror` in library crates.")
    );
    assert!(doctor_check(root).unwrap().ok);

    // 3. Executable worker keys in REVIEW.md, unknown keys, and unclosed delimiters fail cleanly.
    assert!(parse_review_md("---\npanel_agents: []\n---\n").is_err());
    assert!(parse_review_md("---\nauto_run_worker: true\n---\n").is_err());
    assert!(parse_review_md("---\nunknown_option: true\n---\n").is_err());
    assert!(parse_review_md("---\nmin_severity: high\n# missing close").is_err());
}

#[test]
fn init_workspace_installs_git_hooks_and_runs_doctor() {
    // 0. Bare uninitialized directory fails doctor_check cleanly with `repo_init`.
    let bare = TempDir::new().unwrap();
    let bare_doc = doctor_check(bare.path()).unwrap();
    assert!(!bare_doc.ok);
    assert!(bare_doc.errors.iter().any(|e| e.check == "repo_init"));

    // 1. Lean default init creates anvil.json + .gitignore without polluting .agents/, passes doctor_check.
    let non_git = TempDir::new().unwrap();
    let non_git_report =
        init_workspace_with_options(non_git.path(), InitOptions::default()).unwrap();
    assert!(non_git_report.hooks_installed.is_empty());
    assert!(non_git_report.doctor.as_ref().is_some_and(|d| d.ok));
    assert!(non_git.path().join("anvil.json").exists());
    assert!(!non_git.path().join(".agents").exists());

    // Legacy .agents/hooks.json in a lean anvil.json repo emits only legacy_hooks_config warning.
    fs::create_dir_all(non_git.path().join(".agents")).unwrap();
    fs::write(non_git.path().join(".agents/hooks.json"), "{}").unwrap();
    let hooks_warn_doc = doctor_check(non_git.path()).unwrap();
    assert!(!hooks_warn_doc.ok);
    assert!(hooks_warn_doc.errors.is_empty());
    assert!(
        hooks_warn_doc
            .warnings
            .iter()
            .any(|w| w.check == "legacy_hooks_config")
    );
    fs::remove_dir_all(non_git.path().join(".agents")).unwrap();

    // 2. Git repository respects `install_hooks: false`, then installs pre/post-commit by default.
    let repo = TempDir::new().unwrap();
    run_git(repo.path(), &["init"]);
    let skipped = init_workspace_with_options(
        repo.path(),
        InitOptions {
            install_hooks: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(skipped.hooks_installed.is_empty());
    assert!(!repo.path().join(".git/hooks/pre-commit").exists());
    assert!(skipped.doctor.as_ref().is_some_and(|d| d.ok));

    let default_report = init_workspace(repo.path(), false).unwrap();
    assert!(
        default_report
            .hooks_installed
            .contains(&"pre-commit".to_string())
    );
    assert!(
        default_report
            .hooks_installed
            .contains(&"post-commit".to_string())
    );
    assert!(
        !default_report
            .hooks_installed
            .contains(&"pre-push".to_string())
    );
    assert!(repo.path().join(".git/hooks/pre-commit").exists());
    assert!(repo.path().join(".git/hooks/post-commit").exists());
    assert!(!repo.path().join(".git/hooks/pre-push").exists());
    assert!(default_report.doctor.as_ref().is_some_and(|d| d.ok));

    // 3. `pre_push: true` + `scaffold_agents: true` opts into pre-push and full .agents/ scaffold.
    let push_report = init_workspace_with_options(
        repo.path(),
        InitOptions {
            pre_push: true,
            scaffold_agents: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        push_report
            .hooks_installed
            .contains(&"pre-push".to_string())
    );
    assert!(repo.path().join(".git/hooks/pre-push").exists());
    assert!(repo.path().join(".agents/mcp_config.json").exists());
    assert!(repo.path().join(".agents/skills/verify/SKILL.md").exists());
    assert!(push_report.doctor.as_ref().is_some_and(|d| d.ok));

    // Compact handles shrunk files where anchor_line > lines.len() + 25 without panicking.
    let shrink = setup_healthy_repo();
    let sroot = shrink.path();
    let store = IntentStore::open(sroot).unwrap();
    let task = store
        .create_task(CreateTaskInput {
            id: Some("SHRINK-1".to_string()),
            title: "Shrink test".to_string(),
            ..Default::default()
        })
        .unwrap();
    fs::create_dir_all(sroot.join("src")).unwrap();
    fs::write(sroot.join("src/calc.rs"), "pub fn short() {}\n").unwrap();
    finding_open(
        sroot,
        anvil_intent::OpenFindingInput {
            task_id: Some(task.id.clone()),
            severity: FindingSeverity::Medium,
            file: "src/calc.rs".to_string(),
            line: Some(95),
            line_end: Some(96),
            mechanism: "High line anchor".to_string(),
            suggested_patch: Some("return None;".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    let report = compact_findings(sroot, Some(&task.id), true).unwrap();
    assert_eq!(report.checked, 1);

    // Symlinked `.anvil` dir and symlinked `REVIEW.md` are rejected cleanly.
    #[cfg(unix)]
    {
        let out = TempDir::new().unwrap();
        let sym_ws = TempDir::new().unwrap();
        fs::write(out.path().join("secret.md"), "# secret\n").unwrap();
        symlink(
            out.path().join("secret.md"),
            sym_ws.path().join("REVIEW.md"),
        )
        .unwrap();
        assert!(load_review_config(sym_ws.path()).is_err());

        let tracked = TempDir::new().unwrap();
        fs::write(
            tracked.path().join("worker.json"),
            r#"{"auto_run_worker":true}"#,
        )
        .unwrap();
        let sym_anvil_ws = TempDir::new().unwrap();
        symlink(tracked.path(), sym_anvil_ws.path().join(".anvil")).unwrap();
        assert!(anvil_review::load_worker_config(sym_anvil_ws.path()).is_err());

        let sym_agents_ws = TempDir::new().unwrap();
        symlink(tracked.path(), sym_agents_ws.path().join(".agents")).unwrap();
        assert!(
            init_workspace_with_options(
                sym_agents_ws.path(),
                InitOptions {
                    force: true,
                    scaffold_agents: true,
                    ..Default::default()
                },
            )
            .is_err()
        );
    }
}

#[test]
fn statechart_artifacts_benchmarks_in_pr_bundle_and_arch_close_gate() {
    let dir = init_rust_fixture("arch_gate_fixture", "2024");
    let root = dir.path();
    fs::write(root.join("src/lib.rs"), "pub fn ping() -> i32 { 1 }\n").unwrap();
    fs::write(
        root.join("tests/basic.rs"),
        "use arch_gate_fixture::ping;\n#[test]\nfn ping_returns_one() {\n    assert_eq!(ping(), 1);\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("anvil.json"),
        r#"{
            "verify_steps": [
                {
                    "name": "browser-e2e",
                    "kind": "runtime",
                    "profiles": ["standard", "release"],
                    "artifact_paths": ["shots/ui.txt"],
                    "benchmark": {
                        "metric_name": "render_ms",
                        "unit": "ms",
                        "stdout_prefix": "RENDER_MS=",
                        "max_value": 100.0
                    }
                }
            ]
        }"#,
    )
    .unwrap();
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial fixture"]);

    fs::create_dir_all(root.join(".anvil")).unwrap();
    fs::write(
        root.join(".anvil/worker.json"),
        r#"{
            "verify_commands": {
                "browser-e2e": {
                    "command": ["/bin/sh", "-c", "mkdir -p \"$ANVIL_ARTIFACT_DIR/shots\" && printf 'frame' > \"$ANVIL_ARTIFACT_DIR/shots/ui.txt\" && printf 'RENDER_MS=12.5\n'"],
                    "timeout_secs": 15
                }
            }
        }"#,
    )
    .unwrap();

    let store = IntentStore::open(root).unwrap();
    let task = store
        .create_task(CreateTaskInput {
            id: Some("ARCH-1".to_string()),
            title: "Verify runtime and statechart flow".to_string(),
            tier: Some(TaskTier::Arch),
            owned_paths: vec!["src/lib.rs".to_string()],
            ..Default::default()
        })
        .unwrap();

    // Quick profile passes basic checks, but does NOT satisfy Arch required runtime verify_step.
    let quick = anvil_verify::verify_run(
        root,
        anvil_verify::VerifyOptions {
            task_id: Some(task.id.clone()),
            profile: anvil_verify::VerifyProfile::Quick,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(quick.clean_stamp);
    let close_err = task_close(root, "ARCH-1", "quick only", false).unwrap_err();
    assert!(
        close_err.to_string().contains("browser-e2e"),
        "expected missing runtime step error, got: {close_err}"
    );

    // Standard profile satisfies the runtime step and stamps artifact + benchmark.
    let std_verify = anvil_verify::verify_run(
        root,
        anvil_verify::VerifyOptions {
            task_id: Some(task.id.clone()),
            profile: anvil_verify::VerifyProfile::Standard,
            update_baselines: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(std_verify.clean_stamp);

    let ingested = ingest_review_output(
        root,
        IngestReviewInput {
            job_id: None,
            task_id: Some("ARCH-1".to_string()),
            commit_sha: None,
            base_ref: None,
            review_type: Some("standard".to_string()),
            agent_backend: None,
            prompt_hash: None,
            duration_ms: Some(50),
            panel_outputs: vec![
                r#"{
                    "verdict": "pass",
                    "effort_score": 2,
                    "risk_level": "low",
                    "summary_md": "All transitions verified.",
                    "statechart_mermaid": "stateDiagram-v2\n[*] --> Idle\nIdle --> Done: verify",
                    "findings": [],
                    "nitpicks": []
                }"#
                .to_string(),
            ],
        },
    )
    .unwrap();
    assert_eq!(
        ingested.job.statechart_mermaid.as_deref(),
        Some("stateDiagram-v2\n[*] --> Idle\nIdle --> Done: verify")
    );

    let bundle = pr_bundle_with_walkthrough(root, Some("ARCH-1"), None, true).unwrap();
    assert!(bundle.outcome.contains("### User-POV Statechart"));
    assert!(bundle.outcome.contains("Idle --> Done: verify"));
    assert!(bundle.verification.contains("Stamped artifacts:"));
    assert!(bundle.verification.contains("shots/ui.txt"));
    assert!(bundle.verification.contains("Benchmarks:"));
    assert!(bundle.verification.contains("render_ms"));

    let closed = task_close(root, "ARCH-1", "runtime + statechart verified", false).unwrap();
    assert_eq!(closed.status.as_str(), "done");
}

#[test]
fn doctor_validates_anvil_json_feature_globs_and_garden_audit() {
    let dir = setup_healthy_repo();
    let root = dir.path();

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/mapped.rs"), "pub fn mapped() -> i32 { 1 }\n").unwrap();
    fs::write(
        root.join("src/unmapped.rs"),
        "#[allow(dead_code)]\nfn dead_workaround() {}\n",
    )
    .unwrap();

    // 1. Malformed anvil.json fails doctor_check with repo_policy error.
    fs::write(root.join("anvil.json"), r#"{"command": ["sh"]}"#).unwrap();
    let bad_doc = doctor_check(root).unwrap();
    assert!(!bad_doc.ok);
    assert!(bad_doc.errors.iter().any(|e| e.check == "repo_policy"));

    // 2. Stale Feature Map glob matching 0 files warns cleanly.
    fs::write(
        root.join("anvil.json"),
        r#"{
            "comment_guard": { "forbid_suppressions": true },
            "verify_steps": [
                { "name": "unwired-step", "kind": "runtime", "profiles": ["standard"] }
            ],
            "features": {
                "core": { "description": "Mapped code", "paths": ["src/mapped.rs"] },
                "ghost": { "description": "Deleted code", "paths": ["src/missing/**"] }
            }
        }"#,
    )
    .unwrap();
    let stale_doc = doctor_check(root).unwrap();
    assert!(!stale_doc.ok);
    assert!(
        stale_doc
            .warnings
            .iter()
            .any(|w| w.check == "feature_map_glob")
    );

    // 3. Garden audit surfaces suppression violations, uncovered sources, unwired verify_steps, and stale worktrees.
    let store = IntentStore::open(root).unwrap();
    store
        .create_task(CreateTaskInput {
            id: Some("STALE-1".to_string()),
            title: "Completed worktree task".to_string(),
            ..Default::default()
        })
        .unwrap();
    let _lease = anvil_git::worktree_open(root, "STALE-1", None, vec![], None).unwrap();
    store.close_task("STALE-1", None, "done", true).unwrap();

    run_git(root, &["add", "src", "anvil.json"]);
    run_git(root, &["commit", "-m", "fixture for garden audit"]);

    let garden_doc =
        anvil_review::doctor_check_with_options(root, anvil_review::DoctorOptions { garden: true })
            .unwrap();
    let audit = garden_doc.garden.expect("garden report included");
    assert!(!garden_doc.ok);
    assert!(
        audit
            .policy_violations
            .iter()
            .any(|v| v.file == "src/unmapped.rs" && v.kind == "lint_suppression")
    );
    assert!(
        audit
            .uncovered_source_files
            .contains(&"src/unmapped.rs".to_string())
    );
    assert_eq!(audit.unwired_verify_steps, vec!["unwired-step"]);
    assert_eq!(audit.stale_worktrees, vec!["STALE-1"]);
}

#[test]
fn inverse_pyramid_insights_and_refine_circuit_breaker() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Anvil Reviewer"]);
    run_git(root, &["config", "user.email", "review@example.com"]);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(root.join(".gitignore"), "/target/\n.anvil/\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"breaker_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n").unwrap();
    fs::write(
        root.join("tests/basic.rs"),
        "#[test]\nfn ok_test() {\n    assert_eq!(breaker_fixture::ok(), 1);\n}\n",
    )
    .unwrap();
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial clean fixture"]);

    let store = IntentStore::open(root).unwrap();
    let task = store
        .create_task(CreateTaskInput {
            id: Some("BRK-1".to_string()),
            title: "Test breaker and graduation".to_string(),
            tier: Some(TaskTier::Standard),
            ..Default::default()
        })
        .unwrap();

    // Seed findings to test Inverse-Pyramid graduation candidates.
    for _ in 0..2 {
        finding_open(
            root,
            anvil_intent::OpenFindingInput {
                task_id: Some(task.id.clone()),
                severity: FindingSeverity::High,
                category: Some(FindingCategory::Design),
                file: "src/lib.rs".to_string(),
                line: Some(1),
                mechanism: "Recurring coupling defect".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let wf = finding_open(
        root,
        anvil_intent::OpenFindingInput {
            task_id: Some(task.id.clone()),
            severity: FindingSeverity::Low,
            category: Some(FindingCategory::Security),
            file: "src/lib.rs".to_string(),
            line: Some(1),
            mechanism: "False positive warning".to_string(),
            ..Default::default()
        },
    )
    .unwrap();
    finding_resolve(
        root,
        &wf.id,
        FindingStatus::WontFix,
        None,
        Some("Intentional".to_string()),
    )
    .unwrap();

    let insights = generate_insights(root, 1).unwrap();
    assert!(
        insights
            .graduation_candidates
            .iter()
            .any(|g| g.kind == anvil_review::GraduationKind::StructuralRule)
    );
    assert!(
        insights
            .graduation_candidates
            .iter()
            .any(|g| g.kind == anvil_review::GraduationKind::FalsePositiveSuppression)
    );
    assert!(
        insights
            .suggested_guidelines
            .iter()
            .all(|s| !s.contains("add explicit checklist item in REVIEW.md"))
    );

    // Run refine_task with a stub reviewer that emits the same blocking finding on every iteration.
    fs::create_dir_all(root.join(".anvil")).unwrap();
    fs::write(
        root.join(".anvil/worker.json"),
        r#"{
            "panel_agents": [
                {
                    "name": "stub",
                    "command": "/bin/sh",
                    "args": ["-c", "cat >/dev/null; printf '{\"verdict\":\"fail\",\"effort_score\":2,\"risk_level\":\"high\",\"summary_md\":\"Unfixed\",\"findings\":[{\"severity\":\"high\",\"category\":\"bug\",\"file\":\"src/lib.rs\",\"line\":1,\"mechanism\":\"Unchanged persistent bug\"}],\"nitpicks\":[]}'"],
                    "timeout_secs": 15
                }
            ]
        }"#,
    )
    .unwrap();

    let report = refine_task(
        root,
        &task.id,
        5,
        &[
            "/bin/sh".to_string(),
            "-c".to_string(),
            "cat >/dev/null".to_string(),
        ],
        Some("stub"),
    )
    .unwrap();

    assert!(!report.clean);
    assert!(report.circuit_breaker_tripped);
    assert_eq!(report.iterations, 2);
    assert!(
        report
            .breaker_reason
            .as_deref()
            .unwrap_or("")
            .contains("Circuit breaker tripped")
    );
    let handed_off = store.get_task(&task.id).unwrap();
    assert_eq!(
        handed_off.attention,
        anvil_intent::AttentionState::NeedsHuman
    );
}

#[test]
fn review_pack_critical_trust_zone_escalates_lenses_and_breaker_respects_progress() {
    let dir = init_rust_fixture("pack_zone_fixture", "2024");
    let root = dir.path();
    fs::create_dir_all(root.join("src/auth")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub mod auth;\n").unwrap();
    fs::write(
        root.join("src/auth/mod.rs"),
        "pub fn check() -> bool { true }\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/basic.rs"),
        "#[test]\nfn check_ok() {\n    assert!(pack_zone_fixture::auth::check());\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("anvil.json"),
        r#"{"trust_zones":{"critical_paths":["src/auth/**"]}}"#,
    )
    .unwrap();
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial commit"]);

    let store = IntentStore::open(root).unwrap();
    let task = store
        .create_task(CreateTaskInput {
            id: Some("QSEC-1".to_string()),
            title: "Quick auth tweak".to_string(),
            tier: Some(TaskTier::Quick),
            owned_paths: vec!["src/auth/mod.rs".to_string()],
            ..Default::default()
        })
        .unwrap();

    // build_review_packet applies Trust Zone escalation even for raw Quick tier in SQLite.
    let pkt = build_review_packet(
        root,
        ReviewPackOptions {
            task_id: Some(task.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(pkt.lenses.contains(&"security".to_string()));

    // Breaker must NOT trip when verify blocker stays `cargo_test_failed` while failing_tests shrinks (2 -> 1 -> 0).
    fs::write(
        root.join("tests/basic.rs"),
        "#[test]\nfn test_alpha() { assert!(!pack_zone_fixture::auth::check()); }\n#[test]\nfn test_beta() { assert!(!pack_zone_fixture::auth::check()); }\n",
    )
    .unwrap();
    run_git(root, &["add", "tests/basic.rs"]);
    run_git(root, &["commit", "-m", "two failing tests"]);

    let iter_file = root.join(".anvil/fix_stage");
    fs::create_dir_all(root.join(".anvil")).unwrap();
    fs::write(&iter_file, "0").unwrap();
    let fixer_script = root.join(".anvil/progress_fixer.sh");
    fs::write(
        &fixer_script,
        format!(
            "#!/bin/sh\ncat >/dev/null\nn=$(($(cat '{0}') + 1))\nprintf '%s' \"$n\" > '{0}'\nif [ \"$n\" = \"1\" ]; then\n  printf '#[test]\\nfn test_alpha() {{ assert!(pack_zone_fixture::auth::check()); }}\\n#[test]\\nfn test_beta() {{ assert!(!pack_zone_fixture::auth::check()); }}\\n' > tests/basic.rs\nelse\n  printf '#[test]\\nfn test_alpha() {{ assert!(pack_zone_fixture::auth::check()); }}\\n#[test]\\nfn test_beta() {{ assert!(pack_zone_fixture::auth::check()); }}\\n' > tests/basic.rs\nfi\n",
            iter_file.display()
        ),
    )
    .unwrap();
    fs::write(
        root.join(".anvil/worker.json"),
        r#"{
            "panel_agents": [
                {
                    "name": "clean_rev",
                    "command": "/bin/sh",
                    "args": ["-c", "cat >/dev/null; printf '{\"verdict\":\"pass\",\"effort_score\":1,\"risk_level\":\"low\",\"summary_md\":\"clean\",\"findings\":[],\"nitpicks\":[]}'"],
                    "timeout_secs": 15
                }
            ]
        }"#,
    )
    .unwrap();

    let report = refine_task(
        root,
        &task.id,
        4,
        &[
            "/bin/sh".to_string(),
            fixer_script.to_string_lossy().into_owned(),
        ],
        Some("clean_rev"),
    )
    .unwrap();
    assert_eq!(report.iterations, 3, "unexpected report: {report:?}");
    assert!(report.clean, "expected eventual convergence: {report:?}");
    assert!(
        !report.circuit_breaker_tripped,
        "unexpected breaker: {report:?}"
    );
}

#[test]
fn guideline_checks_structured_findings_and_human_formatter_roundtrip() {
    use anvil_intent::{GuidelineCheckStatus, TaskMode, TaskTier};
    use anvil_review::{
        DiffLine, FindingFilter, IngestReviewInput, ReviewPackOptions, build_review_packet,
        filter_and_sort_findings, format_finding_detail_text, format_findings_markdown,
        format_findings_text, format_review_job_text, format_review_jobs_text,
        ingest_review_output, load_finding_detail, pr_bundle_with_walkthrough,
    };

    let dir = setup_healthy_repo();
    let root = dir.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fmt_pkg\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub fn parse_port(raw: &str) -> u16 {\n    raw.parse().unwrap()\n}\n",
    )
    .unwrap();
    run_git(root, &["add", "Cargo.toml", "src/lib.rs"]);
    run_git(root, &["commit", "-m", "add parse_port"]);

    let store = IntentStore::open(root).unwrap();
    let task = store
        .create_task(CreateTaskInput {
            id: Some("FMT-1".to_string()),
            title: "Harden parser error handling".to_string(),
            tier: Some(TaskTier::Standard),
            mode: Some(TaskMode::Implement),
            owned_paths: vec!["src/**".to_string()],
            ..Default::default()
        })
        .unwrap();

    let packet = build_review_packet(
        root,
        ReviewPackOptions {
            task_id: Some(task.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(packet.prompt.contains("\"guideline_checks\""));
    assert!(packet.prompt.contains("\"guideline_ref\""));
    assert!(packet.prompt.contains("\"title\""));

    let panel_a = serde_json::json!({
        "verdict": "fail",
        "effort_score": 2,
        "risk_level": "high",
        "summary_md": "Parser panics on invalid input.",
        "guideline_checks": [
            {"guideline": "REVIEW.md: Robustness & security", "status": "PASS", "note": "Looked okay"},
            {"guideline": "REVIEW.md: Keep tests minimal", "status": "N/A", "note": "No test files touched"},
            {"guideline": "REVIEW.md: Lean supply chain", "status": "pass", "note": "Old pass note"}
        ],
        "findings": [{
            "severity": "high",
            "category": "error_handling",
            "confidence": "high",
            "title": "Unwrap panics on malformed port string",
            "guideline_ref": "REVIEW.md: Robustness & security",
            "file": "src/lib.rs",
            "line_start": 2,
            "line_end": 2,
            "mechanism": "Calling raw.parse().unwrap() crashes the process instead of returning Result when user input is non-numeric.",
            "suggested_patch": "    raw.parse().unwrap_or(0)"
        }]
    })
    .to_string();

    let panel_b = serde_json::json!({
        "verdict": "fail",
        "effort_score": 2,
        "risk_level": "medium",
        "summary_md": "Second reviewer confirms panic.",
        "guideline_checks": [
            {"guideline": "REVIEW.md: Robustness & security", "status": "FAIL", "note": "unwrap() panics on bad port"},
            {"guideline": "REVIEW.md: Keep tests minimal", "status": "PASS", "note": "Existing coverage clean"},
            {"guideline": "REVIEW.md: Lean supply chain", "status": "fail", "note": ""}
        ],
        "findings": [
            {
                "severity": "high",
                "category": "error_handling",
                "confidence": "high",
                "title": "parse_port panics via unwrap",
                "guideline_ref": "REVIEW.md: Robustness & security",
                "file": "src/lib.rs",
                "line_start": 2,
                "line_end": 2,
                "mechanism": "Unwrap panics on invalid port.",
                "repro_cmd": "cargo test"
            },
            {
                "severity": "low",
                "category": "design",
                "confidence": "high",
                "title": "Return Option instead of sentinel",
                "guideline_ref": "lens:design",
                "file": "src/lib.rs",
                "line_start": 1,
                "line_end": 1,
                "mechanism": "Returning u16 hides parse errors from callers."
            }
        ]
    })
    .to_string();

    let ingest = ingest_review_output(
        root,
        IngestReviewInput {
            task_id: Some(task.id.clone()),
            panel_outputs: vec![panel_a, panel_b],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ingest.opened_findings.len(), 2);
    assert_eq!(ingest.job.guideline_checks.len(), 3);
    let robust = ingest
        .job
        .guideline_checks
        .iter()
        .find(|g| g.guideline == "REVIEW.md: Robustness & security")
        .expect("robustness check present");
    assert_eq!(robust.status, GuidelineCheckStatus::Fail);
    assert_eq!(robust.note, "unwrap() panics on bad port");
    let tests_chk = ingest
        .job
        .guideline_checks
        .iter()
        .find(|g| g.guideline == "REVIEW.md: Keep tests minimal")
        .expect("tests check present");
    assert_eq!(tests_chk.status, GuidelineCheckStatus::Pass);
    let lean_chk = ingest
        .job
        .guideline_checks
        .iter()
        .find(|g| g.guideline == "REVIEW.md: Lean supply chain")
        .expect("lean check present");
    assert_eq!(lean_chk.status, GuidelineCheckStatus::Fail);
    assert_eq!(
        lean_chk.note, "",
        "stale pass note must clear when later panel upgrades status to fail with empty note"
    );

    let sorted = filter_and_sort_findings(
        ingest.opened_findings.clone(),
        &FindingFilter {
            min_severity: Some(FindingSeverity::Medium),
            ..Default::default()
        },
    );
    assert_eq!(sorted.len(), 1);
    assert_eq!(sorted[0].severity, FindingSeverity::High);
    assert_eq!(sorted[0].display_title(), "parse_port panics via unwrap");

    let list_txt = format_findings_text(&ingest.opened_findings);
    assert!(list_txt.contains("OPEN (2)"));
    assert!(list_txt.contains("Guideline: REVIEW.md: Robustness & security"));
    assert!(list_txt.contains("[patch ready]"));
    assert!(list_txt.contains("`anvil finding apply"));

    let md = format_findings_markdown(&ingest.opened_findings);
    assert!(md.contains("### Anvil Findings"));
    assert!(md.contains("Guideline: `REVIEW.md: Robustness & security`"));

    let detail = load_finding_detail(root, &sorted[0].id).unwrap();
    assert!(detail.patch_diff.iter().any(|l| matches!(
        l,
        DiffLine::Removed { line: Some(2), text } if text.contains("raw.parse().unwrap()")
    )));
    assert!(detail.patch_diff.iter().any(|l| matches!(
        l,
        DiffLine::Added { text } if text.contains("unwrap_or(0)")
    )));

    let detail_txt = format_finding_detail_text(&detail);
    assert!(detail_txt.contains("-   2 │     raw.parse().unwrap()"));
    assert!(detail_txt.contains("+     │     raw.parse().unwrap_or(0)"));
    assert!(detail_txt.contains("Guideline: REVIEW.md: Robustness & security"));

    let job_txt = format_review_job_text(&ingest.job, &ingest.opened_findings);
    assert!(job_txt.contains("Guideline Compliance:"));
    assert!(job_txt.contains("[FAIL] REVIEW.md: Robustness & security"));
    assert!(job_txt.contains("[PASS] REVIEW.md: Keep tests minimal"));

    let jobs_txt = format_review_jobs_text(std::slice::from_ref(&ingest.job));
    assert!(jobs_txt.contains("guidelines=1 pass/2 fail"));

    let bundle = pr_bundle_with_walkthrough(root, Some(&task.id), None, true).unwrap();
    assert!(
        bundle
            .outcome
            .contains("Guidelines checked: 1 pass, 2 fail, 0 n/a")
    );
    assert!(
        bundle
            .outcome
            .contains("[FAIL] REVIEW.md: Robustness & security")
    );
}

#[test]
fn set_review_auto_enqueue_and_enqueue_and_pack_review_work_across_formats() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Test"]);
    run_git(root, &["config", "user.email", "test@example.com"]);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n").unwrap();
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "init"]);

    let cfg0 = set_review_auto_enqueue(root, true).unwrap();
    assert!(cfg0.auto_enqueue_on_commit);

    fs::write(
        root.join("REVIEW.md"),
        "---\nauto_enqueue_on_commit: false\nmin_severity: medium\n---\n# Policy\n- Keep pure.\n",
    )
    .unwrap();
    let cfg1 = set_review_auto_enqueue(root, true).unwrap();
    assert!(cfg1.auto_enqueue_on_commit);
    assert_eq!(cfg1.min_severity, FindingSeverity::Medium);
    let raw_yaml = fs::read_to_string(root.join("REVIEW.md")).unwrap();
    assert!(raw_yaml.contains("# Policy"));
    assert!(raw_yaml.contains("- Keep pure."));

    fs::write(
        root.join("REVIEW.md"),
        "---\n{\"auto_enqueue_on_commit\":true,\"min_severity\":\"high\"}\n---\n# JSON Policy\n",
    )
    .unwrap();
    let cfg2 = set_review_auto_enqueue(root, false).unwrap();
    assert!(!cfg2.auto_enqueue_on_commit);
    assert_eq!(cfg2.min_severity, FindingSeverity::High);
    assert!(
        fs::read_to_string(root.join("REVIEW.md"))
            .unwrap()
            .contains("# JSON Policy")
    );

    let store = IntentStore::open(root).unwrap();
    let task = store
        .create_task(CreateTaskInput {
            id: Some("ANV-PACK-1".to_string()),
            title: "Pack test".to_string(),
            description: String::new(),
            tier: Some(TaskTier::Standard),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec![],
            owned_paths: vec!["src/**".to_string()],
        })
        .unwrap();

    fs::write(root.join("src/lib.rs"), "pub fn ok() -> i32 { 2 }\n").unwrap();
    let packed = enqueue_and_pack_review(root, Some(&task.id), Some("security"), true).unwrap();
    assert_eq!(packed.job.status, ReviewJobStatus::Pending);
    assert_eq!(packed.job.review_type, "security");
    assert_eq!(packed.job.agent_backend.as_deref(), Some("antigravity"));
    assert_eq!(
        packed.job.prompt_hash.as_deref(),
        Some(packed.packet.prompt_hash.as_str())
    );
    assert!(packed.packet.prompt.contains("security"));
}
