use std::fs;
use std::path::Path;
use std::process::Command;

use anvil_verify::{
    LintViolationKind, StampStatus, VerifyOptions, verify_run, verify_status,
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

fn init_cargo_git_project() -> TempDir {
    let dir = TempDir::new().expect("create tempdir");
    let root = dir.path();

    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Anvil Verifier"]);
    run_git(root, &["config", "user.email", "verify@example.com"]);

    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(root.join(".gitignore"), "/target/\n.anvil/\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"dummy_crate\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub fn calculate_sum(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/behavior.rs"),
        "use dummy_crate::calculate_sum;\n\n#[test]\nfn calculates_real_sum() {\n    assert_eq!(calculate_sum(2, 3), 5);\n}\n",
    )
    .unwrap();

    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial clean crate"]);
    dir
}

#[test]
fn verify_emits_head_stamp_and_invalidates_on_subsequent_edit() {
    let dir = init_cargo_git_project();
    let root = dir.path();

    let report = verify_run(root, VerifyOptions::default()).expect("verify clean crate");
    assert!(report.clean_stamp, "expected clean stamp, got blocker: {:?}", report.blocker);
    assert_eq!(report.stamp_status, StampStatus::Clean);
    assert_eq!(report.stamped_head.as_deref(), Some(report.head_sha.as_str()));
    assert!(report.checks.check_ok);
    assert!(report.checks.clippy_ok);
    assert!(report.checks.test_ok);
    assert!(report.checks.anti_tautology_ok);
    assert_eq!(report.checks.tests_passed, 1);

    let status_clean = verify_status(root, None).expect("status clean");
    assert!(status_clean.clean_stamp);
    assert_eq!(status_clean.stamp_status, StampStatus::Clean);

    // Any subsequent edit invalidates the stamp immediately.
    fs::write(
        root.join("src/lib.rs"),
        "pub fn calculate_sum(a: i32, b: i32) -> i32 {\n    a + b + 1\n}\n",
    )
    .unwrap();

    let status_stale = verify_status(root, None).expect("status stale after edit");
    assert!(!status_stale.clean_stamp);
    assert_eq!(status_stale.stamp_status, StampStatus::StaleModified);
    assert!(status_stale.stamped_head.is_none());
    assert!(status_stale.blocker.is_some());
}

#[test]
fn verify_catches_broken_and_tautology_tests_on_branch_and_refuses_stamp() {
    let dir = init_cargo_git_project();
    let root = dir.path();

    run_git(root, &["checkout", "-b", "dummy-bad-branch"]);

    // Construct bad test cases dynamically via string pieces so this test file itself stays clean.
    let bad_tests = [
        "use dummy_crate::calculate_sum;",
        "",
        "#[test]",
        "fn broken_behavior_test() {",
        "    assert_eq!(calculate_sum(2, 2), 99);",
        "}",
        "",
        "#[test]",
        "fn tautology_source_reader() {",
        "    let code = include_str!(\"../src/lib.rs\");",
        "    assert!(code.contains(\"calculate_sum\"));",
        "}",
        "",
        "#[test]",
        "fn zero_assertion_noop() {",
        "    let _val = calculate_sum(1, 1);",
        "}",
        "",
        "struct MockCalculateSum;",
        "impl MockCalculateSum {",
        "    fn run(&self) -> i32 { 42 }",
        "}",
        "",
        "#[test]",
        "fn test_calculate_sum_with_mock() {",
        "    let m = MockCalculateSum;",
        "    assert_eq!(m.run(), 42);",
        "}",
    ]
    .join("\n");

    fs::write(root.join("tests/bad_tests.rs"), bad_tests).unwrap();
    run_git(root, &["add", "tests/bad_tests.rs"]);
    run_git(root, &["commit", "-m", "add broken and tautology tests"]);

    let report = verify_run(
        root,
        VerifyOptions {
            base_ref: Some("main".to_string()),
            ..Default::default()
        },
    )
    .expect("verify returns structured failure report");

    assert!(!report.clean_stamp);
    assert!(report.stamped_head.is_none());
    assert_eq!(report.stamp_status, StampStatus::Failed);
    assert!(!report.checks.test_ok);
    assert_eq!(report.checks.tests_failed, 1);
    assert!(!report.checks.anti_tautology_ok);

    let kinds: Vec<LintViolationKind> = report
        .checks
        .lint_violations
        .iter()
        .map(|v| v.kind)
        .collect();
    assert!(kinds.contains(&LintViolationKind::SourceFileRead), "expected SourceFileRead, got {:?}", report.checks.lint_violations);
    assert!(kinds.contains(&LintViolationKind::ZeroAssertions), "expected ZeroAssertions, got {:?}", report.checks.lint_violations);
    assert!(kinds.contains(&LintViolationKind::MocksSymbolUnderTest), "expected MocksSymbolUnderTest, got {:?}", report.checks.lint_violations);
    assert!(report.blocker.is_some());

    // Flag/path injection via options must fail before running commands.
    assert!(verify_run(root, VerifyOptions { package: Some("--version".into()), ..Default::default() }).is_err());
    assert!(verify_run(root, VerifyOptions { base_ref: Some("--output=/tmp/x".into()), ..Default::default() }).is_err());
    assert!(verify_status(root, Some("../escape")).is_err());
}
