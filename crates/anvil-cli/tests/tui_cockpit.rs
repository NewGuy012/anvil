#![cfg(feature = "tui")]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use anvil_cli::tui::{
    app::{App, Tab},
    handle_key_event, ui,
};
use anvil_git::worktree_open;
use anvil_intent::{
    AttentionState, CreateTaskInput, FindingSeverity, FindingStatus, IntentStore, OpenFindingInput,
    RecordVerifyRunInput, TaskMode, TaskStatus, TaskTier,
};
use anvil_verify::{CheckSummary, StampStatus, VerifyLanguage, VerifyReport, VerifyStep};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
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

fn init_supervised_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Anvil TUI Test"]);
    run_git(root, &["config", "user.email", "tui@example.com"]);

    fs::write(root.join("AGENTS.md"), "# Anvil\n\nKeep code clean.\n").unwrap();
    symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
    fs::create_dir_all(root.join(".agents/rules")).unwrap();
    fs::write(
        root.join(".agents/rules/rust-standards.md"),
        "---\ntrigger: glob\nglobs: \"**/*.rs\"\n---\n# Rust\n",
    )
    .unwrap();
    fs::create_dir_all(root.join(".agents/skills/verify-branch")).unwrap();
    fs::write(
        root.join(".agents/skills/verify-branch/SKILL.md"),
        "---\nname: verify-branch\ndescription: Verify branch\n---\n# Verify\n",
    )
    .unwrap();
    fs::write(
        root.join(".agents/mcp_config.json"),
        "{\"mcpServers\":{\"anvil\":{\"command\":\"./target/release/anvil\"}}}\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/owned.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(root.join("src/other.rs"), "pub fn other() {}\n").unwrap();
    fs::write(root.join(".gitignore"), ".anvil/\n/target/\n").unwrap();

    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial"]);
    dir
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn tui_command_center_renders_all_tabs_and_executes_supervision_actions() {
    let repo = init_supervised_repo();
    let root = repo.path();
    let store = IntentStore::open(root).expect("open store");

    let task = store
        .create_task(CreateTaskInput {
            id: Some("SUP-1".to_string()),
            title: "Supervise worktree and findings".to_string(),
            description: "Human command center verification".to_string(),
            tier: Some(TaskTier::Standard),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec!["Lease stays clean".to_string()],
            owned_paths: vec!["src/owned.rs".to_string()],
        })
        .expect("create task");

    let lease = worktree_open(root, &task.id, None, vec!["src/owned.rs".to_string()], None)
        .expect("open worktree");
    // Dirty an unleased path inside the worktree to confirm TUI surfaces the lease alert.
    fs::write(
        lease.worktree_path.join("src/other.rs"),
        "pub fn violation() {}\n",
    )
    .unwrap();

    let head = anvil_git::current_head_sha(root).unwrap();
    store
        .record_verify_run(RecordVerifyRunInput {
            task_id: Some(task.id.clone()),
            head_sha: head,
            tree_blake3: "deadbeef".to_string(),
            clean_stamp: true,
            check_ok: true,
            clippy_ok: true,
            test_ok: true,
            anti_tautology_ok: true,
            tests_passed: 4,
            tests_failed: 0,
        })
        .expect("record verify");

    let finding = store
        .open_finding(OpenFindingInput {
            task_id: Some(task.id.clone()),
            severity: FindingSeverity::High,
            file: "src/owned.rs".to_string(),
            line: Some(1),
            mechanism: "Missing bounds check".to_string(),
            repro_cmd: Some("cargo test".to_string()),
            reviewer_model: Some("claude".to_string()),
            suggested_patch: Some("pub fn ok() { let _checked = true; }".to_string()),
            ..Default::default()
        })
        .expect("open finding");
    let _ = anvil_review::ingest_review_output(
        root,
        anvil_review::IngestReviewInput {
            task_id: Some(task.id.clone()),
            review_type: Some("standard".to_string()),
            panel_outputs: vec![
                serde_json::json!({
                    "verdict": "pass_with_nitpicks",
                    "effort_score": 2,
                    "risk_level": "low",
                    "summary_md": "Walkthrough summary for SUP-1",
                    "walkthrough_layers": [{"path": "src/owned.rs", "layer": "Core", "summary": "Checked"}],
                    "mermaid_diagram": "flowchart LR\nA-->B",
                    "findings": []
                })
                .to_string(),
            ],
            ..Default::default()
        },
    )
    .expect("ingest walkthrough");

    let mut app = App::new(root.to_path_buf()).expect("init app");
    let backend = TestBackend::new(140, 40);
    let mut terminal = Terminal::new(backend).expect("create test terminal");

    // 1. Tasks tab renders tasks, next-step decision card, and plain-English activity.
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let overview_txt = buffer_text(&terminal);
    assert!(overview_txt.contains("anvil"));
    assert!(overview_txt.contains("Next Step"));
    assert!(overview_txt.contains("BLOCKED — OUTSIDE ALLOWED FILES"));
    assert!(overview_txt.contains("SUP-1"));
    assert!(overview_txt.contains("Supervise worktree and findings"));
    assert!(overview_txt.contains("Task created"));
    assert!(!overview_txt.contains("task_created"));

    // 2. Toggle mode (RO/RW) and cycle status directly via keybindings.
    handle_key_event(&mut app, key(KeyCode::Char('m')));
    assert_eq!(store.get_task("SUP-1").unwrap().mode, TaskMode::ReadOnly);
    handle_key_event(&mut app, key(KeyCode::Char('s')));
    assert_eq!(
        store.get_task("SUP-1").unwrap().status,
        TaskStatus::InReview
    );

    // 3. Switch to Workspaces tab and verify human-readable scope alert + git safety unlock.
    handle_key_event(&mut app, key(KeyCode::Char('2')));
    assert_eq!(app.tab, Tab::Worktrees);
    handle_key_event(&mut app, key(KeyCode::Char('o')));
    assert!(app.active_override.is_some());
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let wt_txt = buffer_text(&terminal);
    assert!(wt_txt.contains("Workspace & Git Safety"));
    assert!(wt_txt.contains("OUTSIDE ALLOWED FILES"));
    assert!(wt_txt.contains("outside allowed files (src/owned.rs)"));
    assert!(!wt_txt.contains("[\"src/owned.rs\"]"));
    assert!(wt_txt.contains("Temporarily unlocked"));
    assert!(wt_txt.contains("export ANVIL_GIT_OVERRIDE_TOKEN="));

    // 4. Switch to Checks tab.
    handle_key_event(&mut app, key(KeyCode::Char('3')));
    assert_eq!(app.tab, Tab::Verify);
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let verify_txt = buffer_text(&terminal);
    assert!(verify_txt.contains("Check Results"));
    assert!(verify_txt.contains("Compile"));
    assert!(verify_txt.contains("What Passed"));

    // 5. Switch to Review tab (defaults to open issues): check code hunk + patch preview, comment (`c`), summary (`L`), resolve (`x`), and history toggle (`f`).
    handle_key_event(&mut app, key(KeyCode::Char('4')));
    assert_eq!(app.tab, Tab::Findings);
    assert!(app.findings_open_only);
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let findings_txt = buffer_text(&terminal);
    assert!(findings_txt.contains(&finding.id));
    assert!(findings_txt.contains("Review Issues (open · all tasks)"));
    assert!(findings_txt.contains("Selected Issue"));
    assert!(findings_txt.contains("Missing bounds check"));
    assert!(findings_txt.contains("Issue Details & Fix"));
    assert!(findings_txt.contains("+ pub fn ok() { let _checked = true; }"));
    assert!(findings_txt.contains("[l] Mute rule"));

    // Add comment via `c` modal.
    handle_key_event(&mut app, key(KeyCode::Char('c')));
    for ch in "Will patch".chars() {
        handle_key_event(&mut app, key(KeyCode::Char(ch)));
    }
    handle_key_event(&mut app, key(KeyCode::Enter));
    assert_eq!(store.list_finding_comments(&finding.id).unwrap().len(), 1);

    // Toggle summary view via `L` and verify diagram + layer summary render.
    handle_key_event(&mut app, key(KeyCode::Char('L')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let wt_view = buffer_text(&terminal);
    assert!(wt_view.contains("Walkthrough summary for SUP-1"));
    assert!(wt_view.contains("flowchart LR"));
    handle_key_event(&mut app, key(KeyCode::Char('L')));

    handle_key_event(&mut app, key(KeyCode::Char('x')));
    let resolved = store.list_findings(Some("SUP-1"), true).unwrap();
    assert!(resolved.is_empty(), "finding should be resolved");
    let all_f = store.list_findings(Some("SUP-1"), false).unwrap();
    assert_eq!(all_f[0].status, FindingStatus::Resolved);

    // Default open-only filter shows calm all-clear state; pressing `f` shows resolved item calmly.
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let clear_txt = buffer_text(&terminal);
    assert!(clear_txt.contains("All clear — 0 open issues (1 in history)."));
    assert!(clear_txt.contains("ALL CLEAR"));

    handle_key_event(&mut app, key(KeyCode::Char('f')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let history_txt = buffer_text(&terminal);
    assert!(history_txt.contains("✓ [HIGH]"));
    assert!(history_txt.contains("FIXED"));
    assert!(!history_txt.contains("[a] Apply fix"));

    // 6. Switch to Ship & PR tab.
    handle_key_event(&mut app, key(KeyCode::Char('5')));
    assert_eq!(app.tab, Tab::DoctorPr);
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let doc_txt = buffer_text(&terminal);
    assert!(doc_txt.contains("ALL"));
    assert!(doc_txt.contains("Ready to Ship?"));
    assert!(doc_txt.contains("## Outcome"));

    // 7. Create a new task through the interactive New Task modal (`n`).
    handle_key_event(&mut app, key(KeyCode::Char('1')));
    handle_key_event(&mut app, key(KeyCode::Char('n')));
    for ch in "Harden CLI".chars() {
        handle_key_event(&mut app, key(KeyCode::Char(ch)));
    }
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&terminal).contains("Create New Task"));
    handle_key_event(&mut app, key(KeyCode::Enter));
    assert!(
        store
            .list_tasks(Default::default())
            .unwrap()
            .iter()
            .any(|t| t.title == "Harden CLI")
    );

    // 8. Help overlay and quit (`?`, `Esc`, `q`).
    handle_key_event(&mut app, key(KeyCode::Char('?')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&terminal).contains("Shortcuts & Workflow"));
    handle_key_event(&mut app, key(KeyCode::Esc));
    handle_key_event(&mut app, key(KeyCode::Char('q')));
    assert!(app.should_quit);
}

#[test]
fn tui_approve_and_request_changes_enforce_gates_and_render_compact_layout() {
    let repo = init_supervised_repo();
    let root = repo.path();
    let store = IntentStore::open(root).expect("open store");

    let task = store
        .create_task(CreateTaskInput {
            id: Some("APR-1".to_string()),
            title: "Ready for human review".to_string(),
            description: "Check approval and change request gates".to_string(),
            tier: Some(TaskTier::Standard),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec!["Clean HEAD stamp".to_string()],
            owned_paths: vec!["src/owned.rs".to_string()],
        })
        .expect("create task");
    store
        .update_task(anvil_intent::UpdateTaskInput {
            id: task.id.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        })
        .unwrap();

    let mut app = App::new(root.to_path_buf()).expect("init app");
    let mut compact = Terminal::new(TestBackend::new(90, 26)).expect("compact terminal");

    // Attempting to approve while unverified must fail cleanly and leave task unclosed.
    handle_key_event(&mut app, key(KeyCode::Char('A')));
    assert!(app.banner_is_error);
    assert_ne!(store.get_task("APR-1").unwrap().status, TaskStatus::Done);

    // Request changes (`R`) hands task back to agent with NeedsAgent attention.
    handle_key_event(&mut app, key(KeyCode::Char('R')));
    for ch in "Add edge test".chars() {
        handle_key_event(&mut app, key(KeyCode::Char(ch)));
    }
    handle_key_event(&mut app, key(KeyCode::Enter));
    let after_reject = store.get_task("APR-1").unwrap();
    assert_eq!(after_reject.status, TaskStatus::InProgress);
    assert_eq!(after_reject.attention, AttentionState::NeedsAgent);
    assert_eq!(after_reject.handoff_note.as_deref(), Some("Add edge test"));

    // Emit a real clean HEAD verification report matching current HEAD + tree blake3.
    let head = anvil_git::current_head_sha(root).unwrap();
    let tree_hash = anvil_verify::compute_tree_blake3(root, &head).unwrap();
    store
        .record_verify_run(RecordVerifyRunInput {
            task_id: Some("APR-1".to_string()),
            head_sha: head.clone(),
            tree_blake3: tree_hash.clone(),
            clean_stamp: true,
            check_ok: true,
            clippy_ok: true,
            test_ok: true,
            anti_tautology_ok: true,
            tests_passed: 3,
            tests_failed: 0,
        })
        .unwrap();
    let verify_dir = root.join(".anvil/verify");
    fs::create_dir_all(&verify_dir).unwrap();
    let step = |kind: &str, label: &str, cmd: &str| VerifyStep {
        language: VerifyLanguage::Typescript,
        kind: kind.to_string(),
        label: label.to_string(),
        command: cmd.to_string(),
        passed: true,
    };
    let report = VerifyReport {
        task_id: Some("APR-1".to_string()),
        target_root: root.display().to_string(),
        head_sha: head,
        stamped_head: Some("HEAD".to_string()),
        tree_blake3: tree_hash,
        clean_stamp: true,
        stamp_status: StampStatus::Clean,
        timestamp: task.created_at,
        checks: CheckSummary {
            scope: "typescript".to_string(),
            languages: vec![VerifyLanguage::Typescript],
            check_ok: true,
            clippy_ok: true,
            test_ok: true,
            anti_tautology_ok: true,
            tests_passed: 3,
            steps: vec![
                step("format", "Format (Bun)", "bun fmt --no-script"),
                step("typecheck", "Typecheck (Bun)", "bun check --no-script"),
                step(
                    "lint",
                    "Linter (Bun)",
                    "bun lint --no-script --max-warnings=0",
                ),
                step("test", "Tests (Bun)", "bun test"),
            ],
            ..Default::default()
        },
        verified_facts: vec!["All checks passed".to_string()],
        inferences: vec![],
        unverified_assumptions: vec![],
        profile: Default::default(),
        artifacts: vec![],
        benchmarks: vec![],
        blocker: None,
    };
    fs::write(
        verify_dir.join("APR-1.json"),
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .unwrap();
    app.refresh().unwrap();

    for tab_key in ['2', '3', '4', '5', '1'] {
        handle_key_event(&mut app, key(KeyCode::Char(tab_key)));
        compact.draw(|f| ui::render(f, &app)).unwrap();
        if tab_key == '3' {
            let txt = buffer_text(&compact);
            assert!(txt.contains("Format (Bun)"));
            assert!(txt.contains("Typecheck (Bun)"));
        }
    }

    // Now approving via `A` closes the task cleanly and shows APPROVED on Overview.
    handle_key_event(&mut app, key(KeyCode::Char('A')));
    assert!(
        !app.banner_is_error,
        "unexpected error: {}",
        app.banner_message
    );
    assert_eq!(store.get_task("APR-1").unwrap().status, TaskStatus::Done);
    compact.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&compact).contains("APPROVED"));
}

#[test]
fn tui_uninitialized_repo_prompts_and_initializes_on_uppercase_i() {
    let dir = TempDir::new().unwrap();
    run_git(dir.path(), &["init"]);
    run_git(dir.path(), &["config", "user.name", "Anvil Test"]);
    run_git(dir.path(), &["config", "user.email", "anvil@example.com"]);

    let mut app = App::new(dir.path().to_path_buf()).unwrap();
    assert!(app.needs_init);

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let before = buffer_text(&terminal);
    assert!(before.contains("SETUP NEEDED"), "{before}");
    assert!(before.contains("Set up repo"), "{before}");
    assert!(before.contains("How Anvil Works"), "{before}");

    handle_key_event(&mut app, key(KeyCode::Char('I')));
    assert!(
        !app.banner_is_error,
        "unexpected error: {}",
        app.banner_message
    );
    assert!(!app.needs_init);
    assert!(dir.path().join("anvil.json").exists());
    assert!(!dir.path().join(".agents").exists());
    assert!(dir.path().join(".git/hooks/pre-commit").exists());
    assert!(dir.path().join(".git/hooks/post-commit").exists());
    assert!(app.doctor_report.as_ref().is_some_and(|d| d.ok));

    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let after = buffer_text(&terminal);
    assert!(!after.contains("SETUP NEEDED"), "{after}");
    assert!(after.contains("NO TASK SELECTED"), "{after}");
}

#[test]
fn tui_findings_tab_renders_full_mechanism_inline_diff_guideline_and_task_scope() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    run_git(root, &["init"]);
    run_git(root, &["config", "user.name", "Anvil Test"]);
    run_git(root, &["config", "user.email", "anvil@example.com"]);
    fs::write(root.join(".gitignore"), ".anvil/\n").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub fn parse_it(raw: &str) -> u16 {\n    raw.parse().unwrap()\n}\n",
    )
    .unwrap();
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "init"]);

    let store = IntentStore::open(root).unwrap();
    store
        .create_task(CreateTaskInput {
            id: Some("TASK-OLD".to_string()),
            title: "Earlier task".to_string(),
            tier: Some(TaskTier::Quick),
            mode: Some(TaskMode::Implement),
            ..Default::default()
        })
        .unwrap();
    store
        .create_task(CreateTaskInput {
            id: Some("TASK-NEW".to_string()),
            title: "Active parser task".to_string(),
            tier: Some(TaskTier::Standard),
            mode: Some(TaskMode::Implement),
            ..Default::default()
        })
        .unwrap();

    store
        .open_finding(OpenFindingInput {
            task_id: Some("TASK-OLD".to_string()),
            severity: FindingSeverity::Low,
            title: Some("Older low finding".to_string()),
            guideline_ref: Some("REVIEW.md: Concise comments".to_string()),
            file: "src/lib.rs".to_string(),
            line: Some(1),
            mechanism: "Minor naming detail on older task.".to_string(),
            ..Default::default()
        })
        .unwrap();

    let long_mech = format!(
        "Paragraph start describing unwrap crash risk across parser boundaries. {}\nTRAILING_MECHANISM_MARKER",
        "detail ".repeat(45)
    );
    let ingest = anvil_review::ingest_review_output(
        root,
        anvil_review::IngestReviewInput {
            task_id: Some("TASK-NEW".to_string()),
            panel_outputs: vec![
                serde_json::json!({
                    "verdict": "fail",
                    "effort_score": 2,
                    "risk_level": "high",
                    "summary_md": "Parser unwrap needs error handling.",
                    "guideline_checks": [
                        {"guideline": "REVIEW.md: Robustness & security", "status": "fail", "note": "unwrap() panics on bad input"},
                        {"guideline": "REVIEW.md: Lean supply chain", "status": "pass", "note": "No new deps"}
                    ],
                    "findings": [{
                        "severity": "critical",
                        "category": "error_handling",
                        "confidence": "high",
                        "title": "Unwrap panics on non-numeric port",
                        "guideline_ref": "REVIEW.md: Robustness & security",
                        "file": "src/lib.rs",
                        "line_start": 2,
                        "line_end": 2,
                        "mechanism": long_mech,
                        "suggested_patch": "    raw.parse().unwrap_or(0)"
                    }]
                })
                .to_string(),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ingest.opened_findings.len(), 1);

    let mut app = App::new(root.to_path_buf()).unwrap();
    // Selected task 0 is TASK-NEW (newest-first).
    assert_eq!(
        app.selected_task_ref().map(|t| t.id.as_str()),
        Some("TASK-NEW")
    );
    assert_eq!(app.open_findings_count(), 2);

    let backend = TestBackend::new(130, 42);
    let mut terminal = Terminal::new(backend).unwrap();
    handle_key_event(&mut app, key(KeyCode::Char('4')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let txt = buffer_text(&terminal);

    // Decision card shows concise headline & guideline; detail pane puts What's Wrong, Suggested Fix, and Code Context before compact Details & Comments.
    assert!(txt.contains("Unwrap panics on non-numeric port"), "{txt}");
    assert!(txt.contains("REVIEW.md: Robustness & security"), "{txt}");
    assert!(txt.contains("What's Wrong"), "{txt}");
    assert!(txt.contains("TRAILING_MECHANISM_MARKER"), "{txt}");
    assert!(txt.contains("-     raw.parse().unwrap()"), "{txt}");
    assert!(txt.contains("+     raw.parse().unwrap_or(0)"), "{txt}");
    assert!(txt.contains("Older low finding"), "{txt}");
    assert!(
        !txt.contains("Parser unwrap needs error handling."),
        "single-issue view should not dump full parent review summary: {txt}"
    );
    let fix_pos = txt.find("Suggested Fix").expect("Suggested Fix heading");
    let ctx_pos = txt.find("Code Context").expect("Code Context heading");
    let meta_pos = txt
        .find("Details & Comments")
        .expect("Details & Comments heading");
    assert!(fix_pos < ctx_pos && ctx_pos < meta_pos, "{txt}");

    // Toggle task scope (`t`) hides TASK-OLD's finding in Tab 4 while keeping global badge count accurate.
    handle_key_event(&mut app, key(KeyCode::Char('J')));
    assert!(app.detail_scroll > 0);
    handle_key_event(&mut app, key(KeyCode::Char('t')));
    assert!(app.findings_task_only);
    assert_eq!(
        app.detail_scroll, 0,
        "toggling [t] must reset detail_scroll"
    );
    assert_eq!(app.findings.len(), 1);
    assert_eq!(app.open_findings_count(), 2);
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let scoped_txt = buffer_text(&terminal);
    assert!(
        scoped_txt.contains("Review Issues (open · TASK-NEW)"),
        "{scoped_txt}"
    );
    assert!(!scoped_txt.contains("Older low finding"), "{scoped_txt}");

    // Compact 90x24 terminal must keep DecisionCard summary (`display_title()`) visible even with long secondary metadata.
    let compact_backend = TestBackend::new(90, 24);
    let mut compact_term = Terminal::new(compact_backend).unwrap();
    compact_term.draw(|f| ui::render(f, &app)).unwrap();
    let compact_txt = buffer_text(&compact_term);
    assert!(
        compact_txt.contains("Unwrap panics on non-numeric port"),
        "summary clipped on 90x24: {compact_txt}"
    );

    // Enqueue a newer Pending review job on TASK-OLD and verify Summary (`L`) stays scoped to TASK-NEW's Completed job.
    store
        .enqueue_review_job(anvil_intent::EnqueueReviewJobInput {
            task_id: Some("TASK-OLD".to_string()),
            review_type: "standard".to_string(),
            ..Default::default()
        })
        .unwrap();
    app.refresh().unwrap();

    // Summary view (`L`) resets scroll and renders Project Rules Checked checklist, then `j` scrolls detail without changing selected_finding.
    handle_key_event(&mut app, key(KeyCode::Char('J')));
    handle_key_event(&mut app, key(KeyCode::Char('L')));
    assert_eq!(
        app.detail_scroll, 0,
        "toggling [L] must reset detail_scroll"
    );
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let wt_txt = buffer_text(&terminal);
    assert!(wt_txt.contains("Changed Files (1 review)"), "{wt_txt}");
    assert!(wt_txt.contains("Project Rules Checked"), "{wt_txt}");
    assert!(
        wt_txt.contains("Parser unwrap needs error handling."),
        "{wt_txt}"
    );
    assert!(wt_txt.contains("✕ FAIL"), "{wt_txt}");
    assert!(wt_txt.contains("✓ PASS"), "{wt_txt}");

    let sel_before = app.selected_finding;
    handle_key_event(&mut app, key(KeyCode::Char('j')));
    assert_eq!(app.selected_finding, sel_before);
    assert!(
        app.detail_scroll > 0,
        "j in summary view should scroll detail pane"
    );
}

#[test]
fn tui_long_finding_path_preserves_filename_in_narrow_sidebar() {
    let repo = init_supervised_repo();
    let root = repo.path();
    let store = IntentStore::open(root).expect("open store");
    store
        .open_finding(OpenFindingInput {
            severity: FindingSeverity::High,
            title: Some("Slice panic on shrink".to_string()),
            file: "crates/anvil-review/src/compact.rs".to_string(),
            line: Some(298),
            line_end: Some(307),
            mechanism: "Slice start exceeds end.".to_string(),
            ..Default::default()
        })
        .unwrap();

    let mut app = App::new(root.to_path_buf()).unwrap();
    handle_key_event(&mut app, key(KeyCode::Char('4')));
    let backend = TestBackend::new(110, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let txt = buffer_text(&terminal);
    assert!(
        txt.contains("…/compact.rs:298-307"),
        "filename and line range should stay visible in narrow sidebar: {txt}"
    );
}

#[test]
fn tui_exposes_manual_workflows_across_all_five_tabs() {
    let repo = init_supervised_repo();
    let root = repo.path();
    fs::write(
        root.join("anvil.json"),
        "{\"markdown_guard\":{\"enabled\":true,\"allow_new_globs\":[\"README.md\"],\"governance_paths\":[]}}\n",
    )
    .unwrap();
    fs::write(
        root.join("REVIEW.md"),
        "---\nauto_enqueue_on_commit: false\n---\n# Policy\n- Keep clean.\n",
    )
    .unwrap();
    let store = IntentStore::open(root).expect("open store");
    store
        .create_task(CreateTaskInput {
            id: Some("MAN-1".to_string()),
            title: "Original title".to_string(),
            description: String::new(),
            tier: Some(TaskTier::Quick),
            mode: Some(TaskMode::Implement),
            acceptance_criteria: vec![],
            owned_paths: vec!["src/owned.rs".to_string()],
        })
        .unwrap();

    let mut app = App::new(root.to_path_buf()).expect("init app");
    let mut terminal = Terminal::new(TestBackend::new(130, 38)).unwrap();

    // Tab 1: Edit task [e], Claim task [y], Preview AST ctx pack [p].
    handle_key_event(&mut app, key(KeyCode::Char('e')));
    handle_key_event(&mut app, key(KeyCode::Tab)); // tier
    handle_key_event(&mut app, key(KeyCode::Right)); // Quick -> Standard
    handle_key_event(&mut app, key(KeyCode::Right)); // Standard -> Arch
    handle_key_event(&mut app, key(KeyCode::Tab)); // mode
    handle_key_event(&mut app, key(KeyCode::Tab)); // owned_paths
    for ch in ", src/other.rs".chars() {
        handle_key_event(&mut app, key(KeyCode::Char(ch)));
    }
    handle_key_event(&mut app, key(KeyCode::Enter));
    let edited = store.get_task("MAN-1").unwrap();
    assert_eq!(edited.tier, TaskTier::Arch);
    assert_eq!(edited.owned_paths, vec!["src/owned.rs", "src/other.rs"]);

    handle_key_event(&mut app, key(KeyCode::Char('y')));
    handle_key_event(&mut app, key(KeyCode::Enter));
    assert_eq!(
        store.get_task("MAN-1").unwrap().claimed_by.as_deref(),
        Some("operator")
    );

    handle_key_event(&mut app, key(KeyCode::Char('p')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&terminal).contains("Preview AST Context"));
    handle_key_event(&mut app, key(KeyCode::Enter));
    assert!(root.join(".anvil/ctx-pack-latest.xml").exists());
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&terminal).contains("AST Context Pack"));
    handle_key_event(&mut app, key(KeyCode::Char('j')));
    handle_key_event(&mut app, key(KeyCode::Esc));

    // Tab 2: Hooks [h] & Prune [P].
    handle_key_event(&mut app, key(KeyCode::Char('2')));
    handle_key_event(&mut app, key(KeyCode::Char('h')));
    handle_key_event(&mut app, key(KeyCode::Char(' '))); // install core hooks
    handle_key_event(&mut app, key(KeyCode::Down));
    handle_key_event(&mut app, key(KeyCode::Char(' '))); // install pre-push
    handle_key_event(&mut app, key(KeyCode::Esc));
    let hs = anvil_git::hooks_status(root).unwrap();
    assert!(hs.core_installed());
    assert!(hs.pre_push);

    fs::create_dir_all(root.join(".anvil/leases")).unwrap();
    fs::write(
        root.join(".anvil/leases/ORPHAN-1.json"),
        "{\"task_id\":\"ORPHAN-1\",\"worktree_name\":\"ORPHAN-1\",\"worktree_path\":\".anvil/worktrees/ORPHAN-1\",\"branch\":\"anvil/ORPHAN-1\",\"owned_paths\":[],\"created_at\":\"2026-01-01T00:00:00Z\"}",
    )
    .unwrap();
    handle_key_event(&mut app, key(KeyCode::Char('P')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&terminal).contains("Prune Stale Workspaces?"));
    handle_key_event(&mut app, key(KeyCode::Char('y')));
    assert!(!root.join(".anvil/leases/ORPHAN-1.json").exists());

    // Tab 3: Profile [p], Stop hook [H], Verify Options [O].
    handle_key_event(&mut app, key(KeyCode::Char('3')));
    handle_key_event(&mut app, key(KeyCode::Char('p')));
    assert_eq!(
        app.verify_opts.profile,
        anvil_intent::VerifyProfile::Release
    );
    handle_key_event(&mut app, key(KeyCode::Char('H')));
    assert_eq!(
        anvil_intent::load_repo_policy(root)
            .unwrap()
            .unwrap()
            .stop_hook
            .mode,
        anvil_intent::StopHookMode::Verify
    );
    handle_key_event(&mut app, key(KeyCode::Char('O')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&terminal).contains("Verify Options"));
    handle_key_event(&mut app, key(KeyCode::Esc));

    // Tab 4: Open Finding [N], Run/Pack Review [g], Insights & Learnings [i] (+ add/remove).
    handle_key_event(&mut app, key(KeyCode::Char('4')));
    handle_key_event(&mut app, key(KeyCode::Char('N')));
    for ch in "src/owned.rs".chars() {
        handle_key_event(&mut app, key(KeyCode::Char(ch)));
    }
    handle_key_event(&mut app, key(KeyCode::Tab)); // line
    handle_key_event(&mut app, key(KeyCode::Tab)); // title
    handle_key_event(&mut app, key(KeyCode::Tab)); // mechanism
    for ch in "Missing check".chars() {
        handle_key_event(&mut app, key(KeyCode::Char(ch)));
    }
    handle_key_event(&mut app, key(KeyCode::Enter));
    assert_eq!(store.list_findings(Some("MAN-1"), true).unwrap().len(), 1);

    // Queue + Pack (Antigravity) review.
    handle_key_event(&mut app, key(KeyCode::Char('g')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&terminal).contains("Run or Pack Code Review"));
    handle_key_event(&mut app, key(KeyCode::Enter));
    assert!(root.join(".anvil/review-pack-latest.md").exists());
    assert!(
        !store
            .list_review_jobs(Some("MAN-1"), None)
            .unwrap()
            .is_empty()
    );
    handle_key_event(&mut app, key(KeyCode::Esc));

    // Insights & Learnings view [i]: add learning [a] and remove [d].
    handle_key_event(&mut app, key(KeyCode::Char('i')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&terminal).contains("Review Insights & Learnings"));
    handle_key_event(&mut app, key(KeyCode::Char('a')));
    for ch in "unwrap_or_default".chars() {
        handle_key_event(&mut app, key(KeyCode::Char(ch)));
    }
    handle_key_event(&mut app, key(KeyCode::Tab));
    for ch in "Acceptable default".chars() {
        handle_key_event(&mut app, key(KeyCode::Char(ch)));
    }
    handle_key_event(&mut app, key(KeyCode::Enter));
    assert_eq!(store.list_learnings(true).unwrap().len(), 1);
    handle_key_event(&mut app, key(KeyCode::Char('d')));
    assert!(store.list_learnings(true).unwrap().is_empty());

    // Async configured panel review runner via `.anvil/worker.json`.
    let mock_review = serde_json::json!({
        "verdict": "pass",
        "effort_score": 1,
        "risk_level": "low",
        "summary_md": "Async mock review clean",
        "findings": []
    })
    .to_string();
    let script_path = root.join(".anvil/mock-rev.sh");
    fs::write(
        &script_path,
        format!("#!/bin/sh\ncat >/dev/null\nprintf '%s' '{mock_review}'\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    anvil_intent::save_worker_config(
        root,
        &anvil_intent::WorkerConfig {
            auto_run_worker: false,
            panel_agents: vec![anvil_intent::AgentBackendSpec {
                name: "mock".to_string(),
                command: script_path.display().to_string(),
                args: vec![],
                model: Some("mock-1".to_string()),
                timeout_secs: Some(30),
            }],
            ..Default::default()
        },
    )
    .unwrap();
    app.refresh().unwrap();
    handle_key_event(&mut app, key(KeyCode::Char('g')));
    handle_key_event(&mut app, key(KeyCode::Enter));
    assert!(app.reviewing);
    for _ in 0..50 {
        app.poll_background();
        if !app.reviewing {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!app.reviewing);
    assert!(!app.banner_is_error, "{}", app.banner_message);
    assert!(
        store
            .list_review_jobs(
                Some("MAN-1"),
                Some(anvil_intent::ReviewJobStatus::Completed)
            )
            .unwrap()
            .iter()
            .any(|j| j.summary_md.as_deref() == Some("Async mock review clean"))
    );

    // Refine modal [F]: empty fixer validation + background execution.
    handle_key_event(&mut app, key(KeyCode::Char('F')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&terminal).contains("Run Refine Loop"));
    handle_key_event(&mut app, key(KeyCode::Enter));
    assert!(app.banner_is_error);
    for ch in "/usr/bin/true".chars() {
        handle_key_event(&mut app, key(KeyCode::Char(ch)));
    }
    handle_key_event(&mut app, key(KeyCode::Enter));
    assert!(app.refining);
    for _ in 0..50 {
        app.poll_background();
        if !app.refining {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!app.refining);

    // Tab 5: Toggle garden [g], walkthrough [p], export [e].
    handle_key_event(&mut app, key(KeyCode::Char('5')));
    handle_key_event(&mut app, key(KeyCode::Char('g')));
    for _ in 0..80 {
        app.poll_background();
        if !app.auditing_garden {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!app.auditing_garden);
    assert!(
        app.doctor_report
            .as_ref()
            .and_then(|d| d.garden.as_ref())
            .is_some()
    );
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&terminal).contains("Garden audit"));

    handle_key_event(&mut app, key(KeyCode::Char('p')));
    assert!(app.pr_with_walkthrough);
    handle_key_event(&mut app, key(KeyCode::Char('e')));
    assert!(root.join(".anvil/pr-bundle-latest.md").exists());
}

#[test]
fn tui_toggles_modal_updates_all_inactive_features_safely() {
    let repo = init_supervised_repo();
    let root = repo.path();
    fs::write(
        root.join("anvil.json"),
        "{\"markdown_guard\":{\"enabled\":true,\"allow_new_globs\":[\"README.md\"],\"governance_paths\":[]}}\n",
    )
    .unwrap();
    fs::write(
        root.join("REVIEW.md"),
        "---\nauto_enqueue_on_commit: false\n---\n# Guidelines\n",
    )
    .unwrap();
    fs::write(
        root.join(".agents/mcp_config.json"),
        "{\"mcpServers\":{\"anvil\":{\"command\":\"anvil\",\"args\":[\"mcp\"]},\"anvil-readonly\":{\"command\":\"anvil\",\"args\":[\"mcp\",\"--read-only\"],\"disabled\":true},\"anvil-reviewer\":{\"command\":\"anvil\",\"args\":[\"mcp\",\"--reviewer\"],\"disabled\":true}}}\n",
    )
    .unwrap();

    let plugin_dir = TempDir::new().unwrap();
    let mut app = App::new(root.to_path_buf()).expect("init app");
    app.plugin_dir_override = Some(plugin_dir.path().to_path_buf());

    let mut terminal = Terminal::new(TestBackend::new(130, 38)).unwrap();
    handle_key_event(&mut app, key(KeyCode::Char('T')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let txt = buffer_text(&terminal);
    assert!(
        txt.contains("Automation & Inactive Feature Toggles"),
        "{txt}"
    );

    // Row 0: Stop hook mode (policy -> verify).
    handle_key_event(&mut app, key(KeyCode::Char(' ')));
    assert_eq!(
        anvil_intent::load_repo_policy(root)
            .unwrap()
            .unwrap()
            .stop_hook
            .mode,
        anvil_intent::StopHookMode::Verify
    );

    // Move to row 5 (forbid_inline_comments) and toggle ON.
    for _ in 0..5 {
        handle_key_event(&mut app, key(KeyCode::Down));
    }
    handle_key_event(&mut app, key(KeyCode::Char(' ')));
    assert!(
        anvil_intent::load_repo_policy(root)
            .unwrap()
            .unwrap()
            .comment_guard
            .forbid_inline_comments
    );

    // Row 7: REVIEW.md auto_enqueue_on_commit -> true.
    handle_key_event(&mut app, key(KeyCode::Down)); // row 6
    handle_key_event(&mut app, key(KeyCode::Down)); // row 7
    handle_key_event(&mut app, key(KeyCode::Char(' ')));
    assert!(
        anvil_review::load_review_config(root)
            .unwrap()
            .0
            .auto_enqueue_on_commit
    );

    // Row 8: .anvil/worker.json auto_run_worker -> true.
    handle_key_event(&mut app, key(KeyCode::Down));
    handle_key_event(&mut app, key(KeyCode::Char(' ')));
    assert!(
        anvil_intent::load_worker_config(root)
            .unwrap()
            .auto_run_worker
    );

    // Row 9: panel_agents claude -> added.
    handle_key_event(&mut app, key(KeyCode::Down));
    handle_key_event(&mut app, key(KeyCode::Char(' ')));
    assert!(
        anvil_intent::load_worker_config(root)
            .unwrap()
            .panel_agents
            .iter()
            .any(|a| a.name == "claude")
    );

    // Row 12 (Git hooks core) & Row 13 (Git pre-push).
    for _ in 0..3 {
        handle_key_event(&mut app, key(KeyCode::Down));
    }
    handle_key_event(&mut app, key(KeyCode::Char(' ')));
    handle_key_event(&mut app, key(KeyCode::Down));
    handle_key_event(&mut app, key(KeyCode::Char(' ')));
    let hs = anvil_git::hooks_status(root).unwrap();
    assert!(hs.core_installed());
    assert!(hs.pre_push);

    // Row 15: Repo MCP server anvil-readonly -> enabled.
    handle_key_event(&mut app, key(KeyCode::Down)); // row 14 (anvil)
    handle_key_event(&mut app, key(KeyCode::Down)); // row 15 (anvil-readonly)
    handle_key_event(&mut app, key(KeyCode::Char(' ')));
    let mcp_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join(".agents/mcp_config.json")).unwrap())
            .unwrap();
    assert!(
        mcp_val["mcpServers"]["anvil-readonly"]
            .get("disabled")
            .is_none()
    );

    // Row 17: Global Plugin MCP -> enabled inside plugin_dir_override.
    handle_key_event(&mut app, key(KeyCode::Down)); // row 16 (anvil-reviewer)
    handle_key_event(&mut app, key(KeyCode::Down)); // row 17 (GlobalPluginMcp)
    handle_key_event(&mut app, key(KeyCode::Char(' ')));
    assert!(plugin_dir.path().join("mcp_config.json").is_file());
    assert!(!app.banner_is_error, "{}", app.banner_message);

    handle_key_event(&mut app, key(KeyCode::Esc));
}
