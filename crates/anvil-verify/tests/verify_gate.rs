use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anvil_git::worktree_open;
use anvil_intent::{CreateTaskInput, IntentStore};
use anvil_verify::{
    LintViolationKind, StampStatus, VerifyLanguage, VerifyOptions, verify_run, verify_status,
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
    // Deliberately compact formatting so `cargo fmt` proves automatic formatting runs before hashing.
    fs::write(
        root.join("src/lib.rs"),
        "pub fn calculate_sum(a:i32,b:i32)->i32{a+b}\n",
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
fn verify_rust_respects_lease_formatting_for_unowned_files() {
    let dir = TempDir::new().expect("create tempdir");
    let root = dir.path();

    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Anvil Verifier"]);
    run_git(root, &["config", "user.email", "verify@example.com"]);

    fs::create_dir_all(root.join("crates/owned")).unwrap();
    fs::write(root.join(".gitignore"), "/target/\n.anvil/\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"lease_fmt\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/owned/lib_a.rs"),
        "pub fn a(x:i32)->i32{x+1}\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/owned/lib_b.rs"),
        "pub fn b(y:i32)->i32{y+2}\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/owned/mod.rs"),
        "pub mod lib_a;\npub mod lib_b;\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/lib.rs"),
        "#[path = \"owned/mod.rs\"]\npub mod owned;\n",
    )
    .unwrap();
    // Point Cargo [lib] path at crates/lib.rs so neither file is named `src/`.
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"lease_fmt\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\npath = \"crates/lib.rs\"\n",
    )
    .unwrap();

    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial lease fmt crate"]);

    let store = IntentStore::open(root).expect("open store");
    let task = store
        .create_task(CreateTaskInput {
            id: Some("RS-1".to_string()),
            title: "Rust lease fmt".to_string(),
            description: "Format only leased Rust paths".to_string(),
            tier: None,
            mode: None,
            acceptance_criteria: vec![],
            owned_paths: vec!["crates/owned/lib_a.rs".to_string()],
        })
        .expect("create task");
    let lease = worktree_open(root, &task.id, None, task.owned_paths.clone(), None)
        .expect("open rust worktree");
    let wt = &lease.worktree_path;

    let report = verify_run(
        root,
        VerifyOptions {
            task_id: Some("RS-1".to_string()),
            ..Default::default()
        },
    )
    .expect("verify leased rust worktree");
    assert!(
        report.clean_stamp,
        "expected clean stamp, blocker={:?}",
        report.blocker
    );

    assert!(
        fs::read_to_string(wt.join("crates/owned/lib_a.rs"))
            .unwrap()
            .contains("x: i32")
    );
    assert!(
        fs::read_to_string(wt.join("crates/owned/lib_b.rs"))
            .unwrap()
            .contains("y:i32")
    );
}
