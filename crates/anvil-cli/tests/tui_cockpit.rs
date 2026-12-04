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
    CreateTaskInput, FindingSeverity, FindingStatus, IntentStore, OpenFindingInput,
    RecordVerifyRunInput, TaskMode, TaskStatus, TaskTier,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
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

    let lease = worktree_open(
        root,
        &task.id,
        None,
        vec!["src/owned.rs".to_string()],
        None,
    )
    .expect("open worktree");
    // Dirty an unleased path inside the worktree to confirm TUI surfaces the lease alert.
    fs::write(lease.worktree_path.join("src/other.rs"), "pub fn violation() {}\n").unwrap();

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

    // 1. Overview tab renders tasks, scale route, and live events.
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let overview_txt = buffer_text(&terminal);
    assert!(overview_txt.contains("ANVIL COMMAND CENTER"));
    assert!(overview_txt.contains("SUP-1"));
    assert!(overview_txt.contains("Supervise worktree and findings"));
    assert!(overview_txt.contains("task_created"));

    // 2. Toggle mode (RO/RW) and cycle status directly via keybindings.
    handle_key_event(&mut app, key(KeyCode::Char('m')));
    assert_eq!(store.get_task("SUP-1").unwrap().mode, TaskMode::ReadOnly);
    handle_key_event(&mut app, key(KeyCode::Char('s')));
    assert_eq!(store.get_task("SUP-1").unwrap().status, TaskStatus::InReview);

    // 3. Switch to Worktrees tab and verify lease violation alert + issue override token.
    handle_key_event(&mut app, key(KeyCode::Char('2')));
    assert_eq!(app.tab, Tab::Worktrees);
    handle_key_event(&mut app, key(KeyCode::Char('o')));
    assert!(app.active_override.is_some());
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let wt_txt = buffer_text(&terminal);
    assert!(wt_txt.contains("LEASE VIOLATION"));
    assert!(wt_txt.contains("Active Git Override Token"));

    // 4. Switch to Verify tab.
    handle_key_event(&mut app, key(KeyCode::Char('3')));
    assert_eq!(app.tab, Tab::Verify);
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let verify_txt = buffer_text(&terminal);
    assert!(verify_txt.contains("HEAD-Stamped Reality Gate"));

    // 5. Switch to Findings tab: check code hunk + patch preview, comment (`c`), walkthrough toggle (`L`), and resolve (`x`).
    handle_key_event(&mut app, key(KeyCode::Char('4')));
    assert_eq!(app.tab, Tab::Findings);
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let findings_txt = buffer_text(&terminal);
    assert!(findings_txt.contains(&finding.id));
    assert!(findings_txt.contains("Missing bounds check"));
    assert!(findings_txt.contains("Source Hunk & Patch Preview"));
    assert!(findings_txt.contains("+ pub fn ok() { let _checked = true; }"));

    // Add comment via `c` modal.
    handle_key_event(&mut app, key(KeyCode::Char('c')));
    for ch in "Will patch".chars() {
        handle_key_event(&mut app, key(KeyCode::Char(ch)));
    }
    handle_key_event(&mut app, key(KeyCode::Enter));
    assert_eq!(store.list_finding_comments(&finding.id).unwrap().len(), 1);

    // Toggle walkthrough view via `L` and verify diagram + layer walkthrough render.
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

    // 6. Switch to Doctor & PR tab.
    handle_key_event(&mut app, key(KeyCode::Char('5')));
    assert_eq!(app.tab, Tab::DoctorPr);
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    let doc_txt = buffer_text(&terminal);
    assert!(doc_txt.contains("HEALTHY"));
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
    assert!(store.list_tasks(Default::default()).unwrap().iter().any(|t| t.title == "Harden CLI"));

    // 8. Help overlay and quit (`?`, `Esc`, `q`).
    handle_key_event(&mut app, key(KeyCode::Char('?')));
    terminal.draw(|f| ui::render(f, &app)).unwrap();
    assert!(buffer_text(&terminal).contains("Anvil Command Center Keybindings"));
    handle_key_event(&mut app, key(KeyCode::Esc));
    handle_key_event(&mut app, key(KeyCode::Char('q')));
    assert!(app.should_quit);
}
