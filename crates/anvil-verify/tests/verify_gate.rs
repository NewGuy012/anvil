use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anvil_git::worktree_open;
use anvil_intent::{CreateTaskInput, IntentStore};
use anvil_verify::{
    LintViolationKind, StampStatus, VerifyLanguage, VerifyOptions, VerifyProfile, verify_run,
    verify_status,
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
    // Deliberately compact formatting so `cargo fmt` / `rustfmt` proves automatic formatting runs before hashing.
    fs::write(
        root.join("src/lib.rs"),
        "pub mod owned;\npub mod unowned;\npub fn calculate_sum(a:i32,b:i32)->i32{a+b}\n",
    )
    .unwrap();
    fs::write(
        root.join("src/owned.rs"),
        "pub fn owned_fn(x:i32)->i32{x+1}\n",
    )
    .unwrap();
    fs::write(
        root.join("src/unowned.rs"),
        "pub fn unowned_fn(y:i32)->i32{y+2}\n",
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

    // Scoped worktree verify only formats owned_paths (`src/owned.rs`) while leaving `src/unowned.rs` untouched.
    let store = IntentStore::open(root).expect("open store");
    let task = store
        .create_task(CreateTaskInput {
            id: Some("RS-1".to_string()),
            title: "Rust lease fmt".to_string(),
            owned_paths: vec!["src/owned.rs".to_string()],
            ..Default::default()
        })
        .unwrap();
    let lease = worktree_open(root, &task.id, None, task.owned_paths.clone(), None).unwrap();
    let wt_report = verify_run(
        root,
        VerifyOptions {
            task_id: Some("RS-1".to_string()),
            ..Default::default()
        },
    )
    .expect("verify leased rust worktree");
    assert!(wt_report.clean_stamp, "blocker={:?}", wt_report.blocker);
    assert!(
        fs::read_to_string(lease.worktree_path.join("src/owned.rs"))
            .unwrap()
            .contains("x: i32")
    );
    assert!(
        fs::read_to_string(lease.worktree_path.join("src/unowned.rs"))
            .unwrap()
            .contains("y:i32")
    );

    let report = verify_run(root, VerifyOptions::default()).expect("verify clean crate");
    assert!(
        report.clean_stamp,
        "expected clean stamp, got blocker: {:?}",
        report.blocker
    );
    assert_eq!(report.stamp_status, StampStatus::Clean);
    assert_eq!(
        report.stamped_head.as_deref(),
        Some(report.head_sha.as_str())
    );
    assert!(report.checks.check_ok);
    assert!(report.checks.clippy_ok);
    assert!(report.checks.test_ok);
    assert!(report.checks.anti_tautology_ok);
    assert_eq!(report.checks.tests_passed, 1);
    assert_eq!(report.checks.steps.len(), 5);
    assert!(
        report
            .checks
            .steps
            .iter()
            .any(|s| s.kind == "format" && s.passed)
    );

    let status_clean = verify_status(root, None).expect("status clean");
    assert!(status_clean.clean_stamp);
    assert_eq!(status_clean.stamp_status, StampStatus::Clean);

    // Task without its own stamp must return Missing (never fall back to global latest.json).
    let unverified_task = verify_status(root, Some("NEVER-VERIFIED")).unwrap();
    assert!(!unverified_task.clean_stamp);
    assert_eq!(unverified_task.stamp_status, StampStatus::Missing);

    // Scoped --package verification must not clobber global latest.json when already clean,
    // and never mints latest.json on a clean repo without one.
    fs::remove_file(root.join(".anvil/verify/latest.json")).unwrap();
    let pkg_report = verify_run(
        root,
        VerifyOptions {
            package: Some("dummy_crate".to_string()),
            ..Default::default()
        },
    )
    .expect("scoped package verify");
    assert!(pkg_report.clean_stamp);
    assert!(!root.join(".anvil/verify/latest.json").exists());

    // Re-generate workspace latest.json and verify subsequent edit invalidates it.
    verify_run(root, VerifyOptions::default()).unwrap();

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
    assert!(
        kinds.contains(&LintViolationKind::SourceFileRead),
        "expected SourceFileRead, got {:?}",
        report.checks.lint_violations
    );
    assert!(
        kinds.contains(&LintViolationKind::ZeroAssertions),
        "expected ZeroAssertions, got {:?}",
        report.checks.lint_violations
    );
    assert!(
        kinds.contains(&LintViolationKind::MocksSymbolUnderTest),
        "expected MocksSymbolUnderTest, got {:?}",
        report.checks.lint_violations
    );
    assert!(report.blocker.is_some());

    // Flag/path injection via options must fail before running commands.
    assert!(
        verify_run(
            root,
            VerifyOptions {
                package: Some("--version".into()),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        verify_run(
            root,
            VerifyOptions {
                base_ref: Some("--output=/tmp/x".into()),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        verify_run(
            root,
            VerifyOptions {
                lang: Some("cobol".into()),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        verify_run(
            root,
            VerifyOptions {
                lang: Some("python".into()),
                package: Some("pkg".into()),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(verify_status(root, Some("../escape")).is_err());
}

#[test]
fn verify_typescript_auto_formats_checks_lints_tests_and_catches_type_errors() {
    let dir = TempDir::new().expect("create tempdir");
    let root = dir.path();

    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Anvil Verifier"]);
    run_git(root, &["config", "user.email", "verify@example.com"]);

    fs::create_dir_all(root.join("app")).unwrap();
    fs::write(root.join(".gitignore"), "node_modules/\n.anvil/\n").unwrap();
    fs::write(
        root.join("package.json"),
        "{\n  \"name\": \"ts-verify-probe\",\n  \"version\": \"0.1.0\"\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("tsconfig.json"),
        "{\n  \"compilerOptions\": {\n    \"strict\": true,\n    \"target\": \"ESNext\",\n    \"module\": \"ESNext\",\n    \"noEmit\": true\n  }\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("types.d.ts"),
        "declare module \"bun:test\" {\n  export function test(name: string, fn: () => void): void;\n  export function expect<T>(actual: T): { toBe(expected: T): void };\n}\n",
    )
    .unwrap();
    // Intentionally unformatted TS file to verify automatic `bun fmt` runs before hashing/checks.
    fs::write(
        root.join("app/math.ts"),
        "export function add(a:number,b:number):number{return a+b;}\n",
    )
    .unwrap();
    fs::write(
        root.join("app/math.test.ts"),
        "import { expect, test } from \"bun:test\";\nimport { add } from \"./math\";\n\ntest(\"adds\", () => {\n  expect(add(2, 3)).toBe(5);\n});\n",
    )
    .unwrap();

    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial ts project"]);

    let report = verify_run(root, VerifyOptions::default()).expect("verify clean ts project");
    assert!(
        report.clean_stamp,
        "expected clean ts stamp, blocker={:?}",
        report.blocker
    );
    assert_eq!(report.stamp_status, StampStatus::Clean);
    assert_eq!(report.checks.languages, vec![VerifyLanguage::Typescript]);
    assert!(report.checks.check_ok);
    assert!(report.checks.clippy_ok);
    assert!(report.checks.test_ok);
    assert_eq!(report.checks.tests_passed, 1);
    assert_eq!(report.checks.tests_failed, 0);
    assert_eq!(report.checks.steps.len(), 4);

    // Confirm auto-formatting mutated app/math.ts cleanly BEFORE the blake3 tree stamp.
    let formatted = fs::read_to_string(root.join("app/math.ts")).unwrap();
    assert!(formatted.contains("export function add(a: number, b: number): number {"));
    let status = verify_status(root, None).expect("status after format");
    assert_eq!(status.stamp_status, StampStatus::Clean);

    // Introduce a TypeScript type error and confirm `bun check` fails with a typed blocker.
    fs::write(
        root.join("app/math.ts"),
        "export function add(a: number, b: number): number {\n  return \"bad\";\n}\n",
    )
    .unwrap();
    let failed = verify_run(root, VerifyOptions::default()).expect("verify failing ts");
    assert!(!failed.clean_stamp);
    assert_eq!(failed.stamp_status, StampStatus::Failed);
    assert!(!failed.checks.check_ok);
    assert_eq!(
        failed.blocker.as_ref().map(|b| b.condition.as_str()),
        Some("typescript_typecheck_failed")
    );
    assert!(
        failed
            .checks
            .diagnostics
            .iter()
            .any(|d| d.contains("TS2322")),
        "expected TS2322 diagnostic, got {:?}",
        failed.checks.diagnostics
    );
}

#[test]
fn verify_python_runs_uv_ruff_ty_unittest_and_respects_lease_formatting() {
    let dir = TempDir::new().expect("create tempdir");
    let root = dir.path();

    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Anvil Verifier"]);
    run_git(root, &["config", "user.email", "verify@example.com"]);

    fs::create_dir_all(root.join("pkg")).unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(root.join("pkg/__init__.py"), "").unwrap();
    fs::write(root.join("tests/__init__.py"), "").unwrap();
    fs::write(root.join(".gitignore"), ".venv/\n__pycache__/\n.anvil/\n").unwrap();
    fs::write(
        root.join("pyproject.toml"),
        "[project]\nname = \"py-verify-probe\"\nversion = \"0.1.0\"\nrequires-python = \">=3.10\"\n",
    )
    .unwrap();
    fs::write(
        root.join("pkg/app.py"),
        "def add(a:int,b:int)->int:\n    return a+b\n",
    )
    .unwrap();
    fs::write(
        root.join("pkg/outside.py"),
        "def untouched(x:int)->int:\n    return x+1\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/test_app.py"),
        "import unittest\nfrom pkg.app import add\n\nclass TestApp(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n",
    )
    .unwrap();

    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial python project"]);

    // Create task & worktree owning only `pkg/app.py` and `tests/**` (not `pkg/outside.py`).
    let store = IntentStore::open(root).expect("open store");
    let task = store
        .create_task(CreateTaskInput {
            id: Some("PY-1".to_string()),
            title: "Verify Python task".to_string(),
            description: "Run uv/ruff/ty/unittest inside lease".to_string(),
            tier: None,
            mode: None,
            acceptance_criteria: vec![],
            owned_paths: vec!["pkg/app.py".to_string(), "tests/**".to_string()],
        })
        .expect("create task");
    let lease = worktree_open(root, &task.id, None, task.owned_paths.clone(), None)
        .expect("open python worktree");
    let wt = &lease.worktree_path;

    // Seed `.venv/bin/{ruff,ty}` inside a `uv venv` so real `uv run` executes them locally without network.
    let uv_bin = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .chain(
            ["/opt/homebrew/bin", "/usr/local/bin"]
                .iter()
                .map(PathBuf::from),
        )
        .map(|d| d.join("uv"))
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("uv"));
    let venv_out = Command::new(&uv_bin)
        .args(["venv", "--offline"])
        .current_dir(wt)
        .output()
        .expect("create uv .venv");
    assert!(
        venv_out.status.success(),
        "uv venv failed: {}",
        String::from_utf8_lossy(&venv_out.stderr)
    );

    let ruff_script = r##"#!/usr/bin/env python3
import pathlib, sys
args = sys.argv[1:]
if not args:
    sys.exit(2)
if args[0] == "format":
    for p in args[1:]:
        fp = pathlib.Path(p)
        if fp.is_file():
            fp.write_text(fp.read_text().replace("a:int,b:int", "a: int, b: int"))
    sys.exit(0)
if args[0] == "check":
    for py in sorted(pathlib.Path(".").rglob("*.py")):
        if ".venv" in py.parts:
            continue
        if "# RUFF_FAIL" in py.read_text():
            print(f"{py}:1:1: F401 intentional ruff failure")
            sys.exit(1)
    sys.exit(0)
sys.exit(2)
"##;
    let ty_script = r##"#!/usr/bin/env python3
import pathlib, sys
if len(sys.argv) < 2 or sys.argv[1] != "check":
    sys.exit(2)
for py in sorted(pathlib.Path(".").rglob("*.py")):
    if ".venv" in py.parts:
        continue
    if "# TY_FAIL" in py.read_text():
        print(f"{py}:1:1: error[invalid-return-type] intentional ty failure")
        sys.exit(1)
sys.exit(0)
"##;
    let ruff_bin = wt.join(".venv/bin/ruff");
    let ty_bin = wt.join(".venv/bin/ty");
    fs::write(&ruff_bin, ruff_script).unwrap();
    fs::write(&ty_bin, ty_script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&ruff_bin, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&ty_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let report = verify_run(
        root,
        VerifyOptions {
            task_id: Some("PY-1".to_string()),
            ..Default::default()
        },
    )
    .expect("verify clean python worktree");
    assert!(
        report.clean_stamp,
        "expected clean python stamp, blocker={:?}",
        report.blocker
    );
    assert_eq!(report.stamp_status, StampStatus::Clean);
    assert_eq!(report.checks.languages, vec![VerifyLanguage::Python]);
    assert_eq!(report.checks.tests_passed, 1);
    assert_eq!(report.checks.tests_failed, 0);
    assert_eq!(report.checks.steps.len(), 4);

    // Leased `pkg/app.py` was auto-formatted; unleased `pkg/outside.py` was untouched.
    assert!(
        fs::read_to_string(wt.join("pkg/app.py"))
            .unwrap()
            .contains("a: int, b: int")
    );
    assert!(
        fs::read_to_string(wt.join("pkg/outside.py"))
            .unwrap()
            .contains("x:int")
    );
    assert_eq!(
        verify_status(root, Some("PY-1")).unwrap().stamp_status,
        StampStatus::Clean
    );

    // Trigger a `ty` error inside the leased file and confirm `python_typecheck_failed` blocker.
    fs::write(
        wt.join("pkg/app.py"),
        "# TY_FAIL\ndef add(a: int, b: int) -> int:\n    return a+b\n",
    )
    .unwrap();
    let ty_fail = verify_run(
        root,
        VerifyOptions {
            task_id: Some("PY-1".to_string()),
            ..Default::default()
        },
    )
    .expect("verify failing ty");
    assert!(!ty_fail.clean_stamp);
    assert!(!ty_fail.checks.check_ok);
    assert_eq!(
        ty_fail.blocker.as_ref().map(|b| b.condition.as_str()),
        Some("python_typecheck_failed")
    );
    assert!(
        ty_fail
            .checks
            .diagnostics
            .iter()
            .any(|d| d.contains("invalid-return-type")),
        "expected ty diagnostic, got {:?}",
        ty_fail.checks.diagnostics
    );
}

#[test]
fn verify_enforces_structural_rules_suppression_skip_comment_and_markdown_policies() {
    let dir = init_cargo_git_project();
    let root = dir.path();

    fs::write(
        root.join("anvil.json"),
        serde_json::json!({
            "markdown_guard": {
                "enabled": true,
                "allow_new_globs": ["docs/**"],
                "governance_paths": ["AGENTS.md"]
            },
            "comment_guard": {
                "forbid_suppressions": true,
                "forbid_skipped_tests": true,
                "forbid_inline_comments": true,
                "allow_comment_prefixes": ["SAFETY:"]
            },
            "structural_rules": [
                {
                    "id": "no-badmod-import",
                    "files": ["src/**"],
                    "exclude": ["src/owned.rs"],
                    "forbid_imports": ["std::sync"],
                    "remediation": "Avoid std::sync in this module; pass state explicitly."
                },
                {
                    "id": "hot-path-no-clone",
                    "files": ["src/*.hot.rs"],
                    "forbid_patterns": [".clone()"],
                    "remediation": "Hot path runs every tick; borrow instead of cloning."
                }
            ]
        })
        .to_string(),
    )
    .unwrap();
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "add anvil.json"]);

    // Baseline clean repo passes policy checks.
    let clean = verify_run(root, VerifyOptions::default()).unwrap();
    assert!(clean.clean_stamp, "blocker={:?}", clean.blocker);
    assert!(clean.checks.policy_ok);

    // Trigger import wall, hot-path pattern, suppression, skipped test, inline comment, and unsolicited md.
    fs::write(
        root.join("src/unowned.rs"),
        "use std::sync::Mutex;\n// workaround comment\n#[allow(dead_code)]\npub fn bad(m: Mutex<i32>) -> i32 { *m.lock().unwrap() }\npub fn unowned_fn(y: i32) -> i32 { y + 2 }\n",
    )
    .unwrap();
    fs::write(
        root.join("src/tick.hot.rs"),
        "pub fn tick(s: &str) -> String {\n    s.to_string().clone()\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub mod owned;\npub mod unowned;\npub fn calculate_sum(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/behavior.rs"),
        "use dummy_crate::calculate_sum;\n\n#[test]\nfn calculates_real_sum() {\n    assert_eq!(calculate_sum(2, 3), 5);\n}\n\n#[test]\n#[ignore]\nfn skipped_case() {\n    assert_eq!(1, 1);\n}\n",
    )
    .unwrap();
    fs::write(root.join("SCRATCH.md"), "# temp\n").unwrap();

    let failed = verify_run(root, VerifyOptions::default()).unwrap();
    assert!(!failed.clean_stamp);
    assert!(!failed.checks.policy_ok);
    let kinds: Vec<_> = failed
        .checks
        .policy_violations
        .iter()
        .map(|v| v.kind)
        .collect();
    assert!(kinds.contains(&anvil_verify::PolicyViolationKind::ForbiddenImport));
    assert!(kinds.contains(&anvil_verify::PolicyViolationKind::ForbiddenPattern));
    assert!(kinds.contains(&anvil_verify::PolicyViolationKind::LintSuppression));
    assert!(kinds.contains(&anvil_verify::PolicyViolationKind::SkippedTest));
    assert!(kinds.contains(&anvil_verify::PolicyViolationKind::InlineComment));
    assert!(kinds.contains(&anvil_verify::PolicyViolationKind::UnsolicitedMarkdown));
    assert_eq!(
        failed.blocker.as_ref().map(|b| b.condition.as_str()),
        Some("policy_guard_failed")
    );
    assert!(
        failed
            .checks
            .diagnostics
            .iter()
            .any(|d| d.contains("Hot path runs every tick")),
        "expected self-teaching remediation in diagnostics: {:?}",
        failed.checks.diagnostics
    );

    // Fix violations, keeping a doc comment (`///`) and allowed prefix (`// SAFETY:`).
    fs::remove_file(root.join("SCRATCH.md")).unwrap();
    fs::remove_file(root.join("src/tick.hot.rs")).unwrap();
    fs::write(
        root.join("src/unowned.rs"),
        "/// Public helper doc.\n// SAFETY: pure integer arithmetic.\npub fn unowned_fn(y: i32) -> i32 {\n    y + 2\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/behavior.rs"),
        "use dummy_crate::calculate_sum;\n\n#[test]\nfn calculates_real_sum() {\n    assert_eq!(calculate_sum(2, 3), 5);\n}\n",
    )
    .unwrap();

    let fixed = verify_run(root, VerifyOptions::default()).unwrap();
    assert!(fixed.clean_stamp, "blocker={:?}", fixed.blocker);
    assert!(fixed.checks.policy_ok);
    assert!(fixed.checks.policy_violations.is_empty());
}

#[test]
fn verify_catches_python_and_typescript_zero_assertion_tests() {
    // 1. TypeScript assertionless test + @ts-ignore check.
    let ts_dir = TempDir::new().unwrap();
    let ts_root = ts_dir.path();
    run_git(ts_root, &["init", "-b", "main"]);
    run_git(ts_root, &["config", "user.name", "Anvil Test"]);
    run_git(ts_root, &["config", "user.email", "test@example.com"]);
    fs::create_dir_all(ts_root.join("app")).unwrap();
    fs::write(ts_root.join(".gitignore"), "node_modules/\n.anvil/\n").unwrap();
    fs::write(
        ts_root.join("package.json"),
        "{\"name\":\"ts-taut\",\"version\":\"0.1.0\"}\n",
    )
    .unwrap();
    fs::write(
        ts_root.join("tsconfig.json"),
        "{\"compilerOptions\":{\"strict\":true,\"target\":\"ESNext\",\"module\":\"ESNext\",\"noEmit\":true}}\n",
    )
    .unwrap();
    fs::write(
        ts_root.join("types.d.ts"),
        "declare module \"bun:test\" {\n  export function test(name: string, fn: () => void): void;\n}\n",
    )
    .unwrap();
    fs::write(
        ts_root.join("app/empty.test.ts"),
        "import { test } from \"bun:test\";\n\ntest(\"no assertions\", () => {\n  const x = 1 + 1;\n  void x;\n});\n",
    )
    .unwrap();
    run_git(ts_root, &["add", "."]);
    run_git(ts_root, &["commit", "-m", "init ts"]);

    let ts_rep = verify_run(
        ts_root,
        VerifyOptions {
            scan_all_tests: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!ts_rep.clean_stamp);
    assert!(!ts_rep.checks.anti_tautology_ok);
    assert!(
        ts_rep
            .checks
            .lint_violations
            .iter()
            .any(|v| v.kind == LintViolationKind::ZeroAssertions && v.test_name == "no assertions")
    );

    // 2. Python assertionless test check via lint_tests_in_diff.
    let py_dir = TempDir::new().unwrap();
    let py_root = py_dir.path();
    run_git(py_root, &["init", "-b", "main"]);
    run_git(py_root, &["config", "user.name", "Anvil Test"]);
    run_git(py_root, &["config", "user.email", "test@example.com"]);
    fs::create_dir_all(py_root.join("tests")).unwrap();
    fs::write(
        py_root.join("tests/test_empty.py"),
        "def test_nothing():\n    x = 1 + 1\n    return x\n",
    )
    .unwrap();
    let py_viols = anvil_verify::lint_tests_in_diff(py_root, None, false).unwrap();
    assert_eq!(py_viols.len(), 1);
    assert_eq!(py_viols[0].kind, LintViolationKind::ZeroAssertions);
    assert_eq!(py_viols[0].test_name, "test_nothing");

    // 3. Multi-module Python import + TS `//` inside URL string policy lint checks.
    fs::create_dir_all(py_root.join("src")).unwrap();
    fs::write(
        py_root.join("src/mod.py"),
        "import os, forbidden_pkg as f\n",
    )
    .unwrap();
    fs::write(
        py_root.join("src/ok.ts"),
        "export const endpoint = \"https://example.com/api\";\n",
    )
    .unwrap();
    fs::write(
        py_root.join("src/bad.ts"),
        "const u = \"https://example.com\"; const x = require(\"forbidden_pkg\");\nvoid u;\nvoid x;\n",
    )
    .unwrap();
    let lint_pol = anvil_intent::parse_repo_policy_str(
        r#"{
            "comment_guard": { "forbid_inline_comments": true },
            "structural_rules": [{
                "id": "no-forbidden",
                "files": ["src/**"],
                "forbid_imports": ["forbidden_pkg"],
                "remediation": "Remove forbidden_pkg."
            }]
        }"#,
    )
    .unwrap();
    let script_viols =
        anvil_verify::lint_policy_in_diff(py_root, py_root, &lint_pol, None, None, false).unwrap();
    assert!(
        script_viols
            .iter()
            .any(|v| v.file == "src/mod.py" && v.rule_id == "no-forbidden"),
        "multi-module Python import missed: {script_viols:?}"
    );
    assert!(
        script_viols
            .iter()
            .any(|v| v.file == "src/bad.ts" && v.rule_id == "no-forbidden"),
        "TS URL string truncated import line: {script_viols:?}"
    );
    assert!(!script_viols.iter().any(|v| v.file == "src/ok.ts"));
}

#[test]
fn tiered_verify_profiles_collect_artifacts_benchmarks_and_formal_assumptions() {
    let dir = init_cargo_git_project();
    let root = dir.path();

    fs::write(
        root.join("anvil.json"),
        r#"{
            "verify_steps": [
                {
                    "name": "runtime-smoke",
                    "kind": "runtime",
                    "profiles": ["standard", "release"],
                    "artifact_paths": ["evidence/smoke.txt"],
                    "benchmark": {
                        "metric_name": "p95_ms",
                        "unit": "ms",
                        "stdout_prefix": "BENCH_P95=",
                        "max_value": 200.0,
                        "max_regression_pct": 20.0
                    }
                },
                {
                    "name": "tla-model",
                    "kind": "formal",
                    "profiles": ["release"],
                    "trigger_paths": ["src/**"]
                }
            ]
        }"#,
    )
    .unwrap();
    run_git(root, &["add", "anvil.json"]);
    run_git(root, &["commit", "-m", "add declarative verify_steps"]);

    fs::create_dir_all(root.join(".anvil")).unwrap();
    fs::write(
        root.join(".anvil/worker.json"),
        r#"{
            "verify_commands": {
                "runtime-smoke": {
                    "command": ["/bin/sh", "-c", "mkdir -p \"$ANVIL_ARTIFACT_DIR/evidence\" && printf 'runtime-proof' > \"$ANVIL_ARTIFACT_DIR/evidence/smoke.txt\" && printf 'BENCH_P95=100.0\n'"],
                    "timeout_secs": 15
                }
            }
        }"#,
    )
    .unwrap();

    // 1. Quick profile skips standard/release custom steps.
    let quick = verify_run(
        root,
        VerifyOptions {
            profile: VerifyProfile::Quick,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(quick.clean_stamp);
    assert_eq!(quick.profile, VerifyProfile::Quick);
    assert!(quick.artifacts.is_empty());
    assert!(quick.benchmarks.is_empty());
    assert!(
        !quick
            .checks
            .steps
            .iter()
            .any(|s| s.label == "runtime-smoke")
    );

    // 2. Standard profile runs runtime-smoke, stamps artifact with blake3, and saves baseline.
    let std_run = verify_run(
        root,
        VerifyOptions {
            profile: VerifyProfile::Standard,
            update_baselines: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(std_run.clean_stamp);
    assert_eq!(std_run.artifacts.len(), 1);
    assert_eq!(std_run.artifacts[0].name, "evidence/smoke.txt");
    assert_eq!(
        std_run.artifacts[0].size_bytes,
        "runtime-proof".len() as u64
    );
    assert!(root.join(&std_run.artifacts[0].rel_path).exists());
    assert_eq!(std_run.benchmarks.len(), 1);
    assert!(std_run.benchmarks[0].passed);
    assert!((std_run.benchmarks[0].value - 100.0).abs() < 1e-6);
    assert!(root.join(".anvil/verify/benchmarks.json").exists());
    assert!(
        !std_run
            .unverified_assumptions
            .iter()
            .any(|a| a.contains("tla-model"))
    );

    // 3. Benchmark regression > max_regression_pct fails verification stamp cleanly.
    fs::write(
        root.join(".anvil/worker.json"),
        r#"{
            "verify_commands": {
                "runtime-smoke": {
                    "command": ["/bin/sh", "-c", "mkdir -p \"$ANVIL_ARTIFACT_DIR/evidence\" && printf 'ok' > \"$ANVIL_ARTIFACT_DIR/evidence/smoke.txt\" && printf 'BENCH_P95=150.0\n'"],
                    "timeout_secs": 15
                }
            }
        }"#,
    )
    .unwrap();
    let regressed = verify_run(
        root,
        VerifyOptions {
            profile: VerifyProfile::Standard,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!regressed.clean_stamp);
    assert_eq!(
        regressed.blocker.as_ref().map(|b| b.condition.as_str()),
        Some("custom_verify_step_failed")
    );
    assert_eq!(regressed.benchmarks.len(), 1);
    assert!(!regressed.benchmarks[0].passed);
    assert!(regressed.benchmarks[0].delta_pct.unwrap() > 49.0);

    // 4. Release profile runs custom step and records formal step missing local command under unverified_assumptions.
    run_git(root, &["checkout", "-b", "feat/formal"]);
    fs::write(
        root.join("src/lib.rs"),
        "pub mod owned;\npub mod unowned;\npub fn calculate_sum(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    run_git(root, &["add", "src/lib.rs"]);
    run_git(root, &["commit", "-m", "touch src on feature branch"]);
    fs::write(
        root.join(".anvil/worker.json"),
        r#"{
            "verify_commands": {
                "runtime-smoke": {
                    "command": ["/bin/sh", "-c", "mkdir -p \"$ANVIL_ARTIFACT_DIR/evidence\" && printf 'ok' > \"$ANVIL_ARTIFACT_DIR/evidence/smoke.txt\" && printf 'BENCH_P95=105.0\n'"],
                    "timeout_secs": 15
                }
            }
        }"#,
    )
    .unwrap();
    let rel_run = verify_run(
        root,
        VerifyOptions {
            base_ref: Some("main".to_string()),
            profile: VerifyProfile::Release,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(rel_run.clean_stamp);
    assert!(
        rel_run
            .unverified_assumptions
            .iter()
            .any(|a| a.contains("tla-model"))
    );

    // 5. Timeout enforcement kills slow verification step without hanging.
    fs::write(
        root.join(".anvil/worker.json"),
        r#"{
            "verify_commands": {
                "runtime-smoke": {
                    "command": ["/bin/sh", "-c", "sleep 4"],
                    "timeout_secs": 1
                }
            }
        }"#,
    )
    .unwrap();
    let timed_out = verify_run(
        root,
        VerifyOptions {
            profile: VerifyProfile::Standard,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!timed_out.clean_stamp);
    assert!(
        timed_out
            .checks
            .diagnostics
            .iter()
            .any(|d| d.contains("timed out"))
    );
}

#[test]
fn cargo_subtable_dependencies_and_artifact_status_symlinks_are_rejected() {
    let dir = init_cargo_git_project();
    let root = dir.path();

    fs::write(
        root.join("anvil.json"),
        r#"{
            "structural_rules": [{
                "id": "no-anyhow",
                "files": ["Cargo.toml"],
                "forbid_imports": ["anyhow"],
                "remediation": "Do not depend on anyhow."
            }],
            "verify_steps": [{
                "name": "art-step",
                "kind": "runtime",
                "profiles": ["standard"],
                "artifact_paths": ["nested/proof.txt"]
            }]
        }"#,
    )
    .unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"dummy_crate\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies.anyhow]\nversion = \"1.0\"\n",
    )
    .unwrap();
    run_git(root, &["add", "anvil.json", "Cargo.toml"]);
    run_git(root, &["commit", "-m", "add subtable dep"]);

    let subtable_rep = verify_run(
        root,
        VerifyOptions {
            scan_all_policy: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!subtable_rep.clean_stamp);
    assert!(
        subtable_rep
            .checks
            .policy_violations
            .iter()
            .any(|v| v.rule_id == "no-anyhow" && v.detail.contains("anyhow"))
    );

    // Restore clean Cargo.toml and verify symlinked intermediate artifact dir / report rejection.
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"dummy_crate\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    run_git(root, &["add", "Cargo.toml"]);
    run_git(root, &["commit", "-m", "restore clean Cargo.toml"]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let outside = TempDir::new().unwrap();
        let art_nested = root.join(".anvil/verify/artifacts/latest/art-step");
        fs::create_dir_all(&art_nested).unwrap();
        symlink(outside.path(), art_nested.join("nested")).unwrap();

        fs::create_dir_all(root.join(".anvil")).unwrap();
        fs::write(
            root.join(".anvil/worker.json"),
            r#"{"verify_commands":{"art-step":{"command":["/bin/sh","-c","true"],"timeout_secs":5}}}"#,
        )
        .unwrap();
        assert!(verify_run(root, VerifyOptions::default()).is_err());

        let rep_symlink = TempDir::new().unwrap();
        fs::write(rep_symlink.path().join("latest.json"), "{}").unwrap();
        let status_ws = init_cargo_git_project();
        fs::create_dir_all(status_ws.path().join(".anvil/verify")).unwrap();
        symlink(
            rep_symlink.path().join("latest.json"),
            status_ws.path().join(".anvil/verify/latest.json"),
        )
        .unwrap();
        assert!(verify_status(status_ws.path(), None).is_err());
    }

    // Binary assets alongside valid code do not break --scan-all-tests or --scan-all-policy.
    let asset_dir = init_cargo_git_project();
    let asset_root = asset_dir.path();
    fs::create_dir_all(asset_root.join("assets")).unwrap();
    fs::write(
        asset_root.join("assets/logo.jpg"),
        [0xff_u8, 0xd8, 0xff, 0x00, 0xfe],
    )
    .unwrap();
    run_git(asset_root, &["add", "assets/logo.jpg"]);
    run_git(asset_root, &["commit", "-m", "add binary asset"]);
    let full_scan = verify_run(
        asset_root,
        VerifyOptions {
            scan_all_tests: true,
            scan_all_policy: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(full_scan.clean_stamp);

    // Verbose custom verify step exceeding DEFAULT_MAX_OUTPUT_BYTES drains safely without blocking.
    fs::write(
        asset_root.join("anvil.json"),
        r#"{"verify_steps":[{"name":"loud-step","kind":"runtime","profiles":["standard"]}]}"#,
    )
    .unwrap();
    fs::create_dir_all(asset_root.join(".anvil")).unwrap();
    fs::write(
        asset_root.join(".anvil/worker.json"),
        r#"{"verify_commands":{"loud-step":{"command":["/bin/sh","-c","head -c 3000000 /dev/zero | tr '\\0' 'x'"],"timeout_secs":15}}}"#,
    )
    .unwrap();
    let loud_rep = verify_run(asset_root, VerifyOptions::default()).unwrap();
    assert!(
        loud_rep
            .checks
            .steps
            .iter()
            .any(|s| s.label == "loud-step" && s.passed),
        "{:?}",
        loud_rep.checks.steps
    );
}

#[test]
fn lint_diff_fast_catches_policy_and_tautology_without_creating_anvil_dir() {
    let dir = init_cargo_git_project();
    let root = dir.path();

    let policy = anvil_intent::parse_repo_policy_str(
        r#"{
            "markdown_guard": { "enabled": true, "allow_new_globs": ["README.md"] },
            "comment_guard": { "forbid_suppressions": true },
            "structural_rules": [{
                "id": "no-anyhow",
                "files": ["src/**"],
                "forbid_imports": ["anyhow"],
                "remediation": "use typed errors"
            }]
        }"#,
    )
    .unwrap();

    // Clean tree produces zero violations and never creates `.anvil/`.
    let clean = anvil_verify::lint_diff_fast(root, root, &policy, None, None).unwrap();
    assert!(clean.is_clean());
    assert_eq!(clean.files_checked, 0);
    assert!(!root.join(".anvil").exists());

    // Dirty tree with forbidden import, suppression, unsolicited md, and assertionless test.
    fs::write(
        root.join("src/lib.rs"),
        "use anyhow::Result;\n#[allow(dead_code)]\npub fn add(a: i32, b: i32) -> i32 { a + b }\n\
         #[cfg(test)]\nmod tests {\n    #[test]\n    fn hollow() { let _ = super::add(1, 2); }\n}\n",
    )
    .unwrap();
    fs::write(root.join("NOTES.md"), "scratchpad\n").unwrap();

    let dirty = anvil_verify::lint_diff_fast(root, root, &policy, None, None).unwrap();
    assert!(!dirty.is_clean());
    assert!(dirty.files_checked >= 2);
    assert!(
        dirty
            .policy_violations
            .iter()
            .any(|v| v.rule_id == "no-anyhow")
    );
    assert!(
        dirty
            .policy_violations
            .iter()
            .any(|v| v.rule_id == "markdown-guard")
    );
    assert!(!dirty.test_lint_violations.is_empty());
    assert!(!root.join(".anvil").exists());
}
