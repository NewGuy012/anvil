use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::time::Duration;

use anvil_git::{current_head_sha, get_lease, git_ls_files, resolve_task_root};
use anvil_intent::{
    CustomVerifyStep, DEFAULT_MAX_OUTPUT_BYTES, GlobMatcher, IntentError, IntentStore,
    ProcessRequest, RecordVerifyRunInput, RepoPolicy, Timestamp, VerifyCommandSpec, VerifyProfile,
    load_repo_policy, load_worker_config, read_bounded_bytes, read_bounded_file,
    reject_if_symlink, run_command_bounded, safe_rel_path, validate_task_id, write_atomic,
};

use crate::anti_tautology::lint_tests_in_scope;
use crate::diff_scope::{
    DiffScope, collect_diff_scope, has_ignored_dir, is_python_source, is_ts_js_source,
};
use crate::error::{Result, VerifyError};
use crate::model::{
    BenchmarkResult, Blocker, CheckSummary, PolicyViolation, StampStatus, TestLintViolation,
    VerifiedArtifact, VerifyLanguage, VerifyOptions, VerifyReport, VerifyStep,
};
use crate::policy_lint::lint_policy_in_scope;

const MAX_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;

const PYTHON_MARKERS: &[&str] = &[
    "pyproject.toml",
    "uv.lock",
    "setup.py",
    "setup.cfg",
    "ruff.toml",
    ".ruff.toml",
    "ty.toml",
];

fn validate_cli_token(label: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || value.starts_with('-')
        || value.contains('\0')
        || value.chars().any(char::is_whitespace)
    {
        return Err(VerifyError::Command(format!(
            "invalid {label} `{value}`: must be non-empty without leading `-` or whitespace"
        )));
    }
    Ok(())
}

fn verify_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".anvil").join("verify")
}

fn report_path_for(workspace_root: &Path, task_id: Option<&str>) -> PathBuf {
    match task_id {
        Some(tid) => verify_dir(workspace_root).join(format!("{tid}.json")),
        None => verify_dir(workspace_root).join("latest.json"),
    }
}

fn is_lockfile(rel: &str) -> bool {
    let name = rel.rsplit_once('/').map(|(_, f)| f).unwrap_or(rel);
    matches!(name, "Cargo.lock" | "uv.lock" | "bun.lock" | "bun.lockb")
}

/// Computes a deterministic `blake3` digest over `HEAD` and all non-ignored source files in `target_root`.
pub fn compute_tree_blake3(target_root: &Path, head_sha: &str) -> Result<String> {
    let (_, tree) = compute_repo_blake3s(target_root, head_sha, true)?;
    Ok(tree.unwrap_or_default())
}

fn update_hashers(
    source_h: Option<&mut blake3::Hasher>,
    tree_h: Option<&mut blake3::Hasher>,
    bytes: &[u8],
) {
    if let Some(h) = source_h {
        h.update(bytes);
    }
    if let Some(h) = tree_h {
        h.update(bytes);
    }
}

fn write_verify_file(workspace_root: &Path, path: &Path, label: &str, bytes: &[u8]) -> Result<()> {
    reject_if_symlink(&workspace_root.join(".anvil"), "anvil directory")?;
    reject_if_symlink(&verify_dir(workspace_root), "verify directory")?;
    reject_if_symlink(path, label)?;
    write_atomic(path, bytes, false)?;
    Ok(())
}

fn compute_repo_blake3s(
    target_root: &Path,
    head_sha: &str,
    include_tree: bool,
) -> Result<(String, Option<String>)> {
    let mut source_hasher = blake3::Hasher::new();
    source_hasher.update(head_sha.as_bytes());
    source_hasher.update(b"\0");
    let mut tree_hasher = include_tree.then(|| {
        let mut h = blake3::Hasher::new();
        h.update(head_sha.as_bytes());
        h.update(b"\0");
        h
    });
    let mut buf = [0u8; 65_536];

    for rel in git_ls_files(target_root, false)? {
        if has_ignored_dir(&rel) {
            continue;
        }
        let mut sh = (!is_lockfile(&rel)).then_some(&mut source_hasher);
        let mut th = tree_hasher.as_mut();
        update_hashers(sh.as_deref_mut(), th.as_deref_mut(), rel.as_bytes());
        update_hashers(sh.as_deref_mut(), th.as_deref_mut(), b"\0");

        let full = target_root.join(&rel);
        match fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_symlink() => {
                update_hashers(sh.as_deref_mut(), th.as_deref_mut(), b"<symlink>");
                let target = fs::read_link(&full)?;
                update_hashers(
                    sh.as_deref_mut(),
                    th.as_deref_mut(),
                    target.to_string_lossy().as_bytes(),
                );
            }
            Ok(meta) if meta.is_file() => {
                let mut file = fs::File::open(&full)?;
                loop {
                    let n = file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    update_hashers(sh.as_deref_mut(), th.as_deref_mut(), &buf[..n]);
                }
            }
            Ok(_) => update_hashers(sh.as_deref_mut(), th.as_deref_mut(), b"<nonfile>"),
            Err(_) => update_hashers(sh.as_deref_mut(), th.as_deref_mut(), b"<deleted>"),
        }
        update_hashers(sh, th, b"\0");
    }

    let source = source_hasher.finalize().to_hex().to_string();
    let tree = tree_hasher.map(|h| h.finalize().to_hex().to_string());
    Ok((source, tree))
}

/// Detects active verification languages in `target_root`, or parses an explicit `--lang` selector.
pub fn detect_languages(target_root: &Path, explicit: Option<&str>) -> Result<Vec<VerifyLanguage>> {
    if let Some(raw) = explicit {
        validate_cli_token("lang", raw)?;
        return Ok(vec![VerifyLanguage::from_str(raw)?]);
    }

    let files = git_ls_files(target_root, false)?;
    let has_rust = target_root.join("Cargo.toml").exists();
    let has_python = PYTHON_MARKERS.iter().any(|m| target_root.join(m).exists())
        || files
            .iter()
            .any(|f| !has_ignored_dir(f) && f.ends_with(".py"));
    let has_ts = target_root.join("tsconfig.json").exists()
        || files
            .iter()
            .any(|f| !has_ignored_dir(f) && (f.ends_with(".ts") || f.ends_with(".tsx")));

    let mut langs = Vec::new();
    if has_rust {
        langs.push(VerifyLanguage::Rust);
    }
    if has_python {
        langs.push(VerifyLanguage::Python);
    }
    if has_ts {
        langs.push(VerifyLanguage::Typescript);
    }

    if langs.is_empty() {
        return Err(VerifyError::Command(
            "no supported Rust (Cargo.toml), Python (pyproject.toml / *.py), or TypeScript (tsconfig.json / *.ts) files detected; pass --lang to specify a toolchain".to_string(),
        ));
    }

    Ok(langs)
}

#[derive(Default)]
struct RunState {
    steps: Vec<VerifyStep>,
    diagnostics: Vec<String>,
    verified_facts: Vec<String>,
    inferences: Vec<String>,
    unverified_assumptions: Vec<String>,
    lint_violations: Vec<TestLintViolation>,
    policy_violations: Vec<PolicyViolation>,
    artifacts: Vec<VerifiedArtifact>,
    benchmarks: Vec<BenchmarkResult>,
    tests_passed: i64,
    tests_failed: i64,
    tests_ignored: i64,
    failing_tests: Vec<String>,
}

impl RunState {
    fn record_step(&mut self, step: VerifyStep, diags: Vec<String>, fact: String) {
        self.diagnostics.extend(diags);
        self.steps.push(step);
        self.verified_facts.push(fact);
    }

    fn record_tests(&mut self, parsed: (i64, i64, i64, Vec<String>)) {
        self.tests_passed += parsed.0;
        self.tests_failed += parsed.1;
        self.tests_ignored += parsed.2;
        self.failing_tests.extend(parsed.3);
    }
}

/// Runs HEAD-stamped verification checks across Rust (Cargo), Python (`uv`/`ty`/`ruff`), and/or TypeScript (`bun`).
pub fn verify_run(workspace_root: impl AsRef<Path>, opts: VerifyOptions) -> Result<VerifyReport> {
    let workspace_root = workspace_root.as_ref();
    if let Some(ref tid) = opts.task_id {
        validate_task_id(tid)?;
    }
    if let Some(ref pkg) = opts.package {
        validate_cli_token("package", pkg)?;
    }
    if let Some(ref base) = opts.base_ref {
        validate_cli_token("base_ref", base)?;
    }
    let target_root = resolve_task_root(workspace_root, opts.task_id.as_deref());

    let languages = detect_languages(&target_root, opts.lang.as_deref())?;
    if opts.package.is_some() && !languages.contains(&VerifyLanguage::Rust) {
        return Err(VerifyError::Command(
            "--package is only supported for Rust/Cargo verification".to_string(),
        ));
    }

    let head_sha = current_head_sha(&target_root)?;

    let mut state = RunState::default();
    state
        .verified_facts
        .push(format!("HEAD commit inspected: {head_sha}"));

    // Run auto-formatting first (lease-scoped when active) so hash & typecheck/lint/test run on formatted files.
    run_auto_format(
        workspace_root,
        &target_root,
        opts.task_id.as_deref(),
        opts.package.as_deref(),
        &languages,
        &mut state,
    )?;

    let (source_before, _) = compute_repo_blake3s(&target_root, &head_sha, false)?;

    let scope_label = if let Some(pkg) = opts.package.as_deref() {
        format!("package:{pkg}")
    } else if languages == [VerifyLanguage::Rust] {
        "workspace".to_string()
    } else {
        languages
            .iter()
            .map(|l| l.as_str())
            .collect::<Vec<_>>()
            .join("+")
    };

    for &lang in &languages {
        match lang {
            VerifyLanguage::Rust => run_rust_checks(&target_root, &opts, &scope_label, &mut state)?,
            VerifyLanguage::Python => run_python_checks(&target_root, &mut state)?,
            VerifyLanguage::Typescript => run_typescript_checks(&target_root, &mut state)?,
        }
    }

    let base_scope = collect_diff_scope(&target_root, opts.base_ref.as_deref(), false)?;
    let full_scope = if opts.scan_all_tests || opts.scan_all_policy {
        let mut s = base_scope.clone();
        for rel in git_ls_files(&target_root, false)? {
            if !has_ignored_dir(&rel) {
                s.changed_ranges.insert(rel, vec![(1, usize::MAX)]);
            }
        }
        Some(s)
    } else {
        None
    };

    // Run anti-tautology test checks across changed Rust, Python, and TypeScript test files.
    let lint_scope = if opts.scan_all_tests {
        full_scope.as_ref().unwrap_or(&base_scope)
    } else {
        &base_scope
    };
    let lint_violations = lint_tests_in_scope(&target_root, lint_scope, opts.scan_all_tests)?;
    let anti_tautology_ok = lint_violations.is_empty();
    let violation_count = lint_violations.len();
    state.lint_violations.extend(lint_violations);
    if languages.contains(&VerifyLanguage::Rust) || !anti_tautology_ok {
        state.record_step(
            VerifyStep {
                language: *languages.first().unwrap_or(&VerifyLanguage::Rust),
                kind: "test_quality".to_string(),
                label: "Test quality".to_string(),
                command: "AST anti-tautology lint".to_string(),
                passed: anti_tautology_ok,
            },
            Vec::new(),
            format!(
                "Anti-tautology test lint clean: {anti_tautology_ok} ({violation_count} violation(s))"
            ),
        );
    }

    let loaded_policy = match load_repo_policy(&target_root)? {
        Some(p) => Some(p),
        None => load_repo_policy(workspace_root)?,
    };

    if let Some(ref policy) = loaded_policy {
        let policy_scope = if opts.scan_all_policy {
            full_scope.as_ref().unwrap_or(&base_scope)
        } else {
            &base_scope
        };
        let p_violations = lint_policy_in_scope(
            workspace_root,
            &target_root,
            policy,
            opts.task_id.as_deref(),
            policy_scope,
            opts.scan_all_policy,
        )?;
        let policy_ok = p_violations.is_empty();
        let p_diags: Vec<String> = p_violations
            .iter()
            .map(|v| {
                format!(
                    "[{}] {}:{}: {} — Remediation: {}",
                    v.rule_id, v.file, v.line, v.detail, v.remediation
                )
            })
            .collect();
        let p_count = p_violations.len();
        state.policy_violations = p_violations;
        state.record_step(
            VerifyStep {
                language: *languages.first().unwrap_or(&VerifyLanguage::Rust),
                kind: "policy".to_string(),
                label: "Policy rules".to_string(),
                command: "anvil.json policy lint".to_string(),
                passed: policy_ok,
            },
            p_diags,
            format!("Policy rules (`anvil.json`) passed: {policy_ok} ({p_count} violation(s))"),
        );
    }

    // Verify source integrity after built-in checks before running custom artifact-producing steps.
    let (source_after, _) = compute_repo_blake3s(&target_root, &head_sha, false)?;
    let mid_run_mutated = source_before != source_after;

    let mut updated_baselines = BTreeMap::new();
    if let Some(ref policy) = loaded_policy
        && !policy.verify_steps.is_empty()
    {
        updated_baselines = run_custom_verify_steps(
            workspace_root,
            &target_root,
            policy,
            &opts,
            &base_scope,
            *languages.first().unwrap_or(&VerifyLanguage::Rust),
            &mut state,
        )?;
    }

    warn_unverified_formal_specs(&target_root, &mut state)?;

    if languages.iter().any(|l| *l != VerifyLanguage::Rust) {
        state.unverified_assumptions.push(
            "Rust tests received full Tree-sitter AST checks; Python/TypeScript test bodies received zero-assertion heuristic checks (source-read/mock AST checks are Rust-only)."
                .to_string(),
        );
    }

    let diagnostics = deduplicate_diagnostics(state.diagnostics);
    let format_ok = !state.steps.iter().any(|s| s.kind == "format" && !s.passed);
    let check_ok = step_group_ok(&state.steps, "typecheck");
    let clippy_ok = step_group_ok(&state.steps, "lint");
    let test_ok = step_group_ok(&state.steps, "test");
    let anti_tautology_ok = state.lint_violations.is_empty();
    let policy_ok = state.policy_violations.is_empty();
    let custom_ok = !state.steps.iter().any(|s| {
        matches!(
            s.kind.as_str(),
            "runtime" | "formal" | "property" | "benchmark"
        ) && !s.passed
    });

    let tree_after = compute_tree_blake3(&target_root, &head_sha)?;

    let checks_passed = format_ok
        && check_ok
        && clippy_ok
        && test_ok
        && anti_tautology_ok
        && policy_ok
        && custom_ok;
    let (clean_stamp, stamped_head, stamp_status) = if checks_passed && !mid_run_mutated {
        (true, Some(head_sha.clone()), StampStatus::Clean)
    } else if !checks_passed {
        (false, None, StampStatus::Failed)
    } else {
        (false, None, StampStatus::StaleModified)
    };

    if clean_stamp && opts.update_baselines && !updated_baselines.is_empty() {
        persist_benchmark_baselines(workspace_root, &updated_baselines)?;
    }

    state
        .verified_facts
        .insert(1, format!("Workspace tree blake3: {tree_after}"));
    if clean_stamp {
        state
            .verified_facts
            .push(format!("Clean HEAD stamp emitted for {head_sha}"));
    } else {
        state
            .verified_facts
            .push("Clean HEAD stamp REFUSED due to verification failures".to_string());
    }

    let checks = CheckSummary {
        scope: scope_label,
        languages,
        check_ok,
        clippy_ok,
        test_ok,
        anti_tautology_ok,
        policy_ok,
        tests_passed: state.tests_passed,
        tests_failed: state.tests_failed,
        tests_ignored: state.tests_ignored,
        failing_tests: state.failing_tests,
        diagnostics,
        lint_violations: state.lint_violations,
        policy_violations: state.policy_violations,
        steps: state.steps,
    };

    let blocker = if clean_stamp {
        None
    } else {
        Some(build_blocker(&checks, mid_run_mutated))
    };

    let report = VerifyReport {
        task_id: opts.task_id.clone(),
        target_root: target_root.display().to_string(),
        head_sha: head_sha.clone(),
        stamped_head,
        tree_blake3: tree_after.clone(),
        clean_stamp,
        stamp_status,
        timestamp: Timestamp::now(),
        profile: opts.profile,
        checks,
        artifacts: state.artifacts,
        benchmarks: state.benchmarks,
        verified_facts: state.verified_facts,
        inferences: state.inferences,
        unverified_assumptions: state.unverified_assumptions,
        blocker,
    };

    // Persist report JSON atomically (scoped/task runs only stamp latest.json when workspace-wide).
    let report_json = serde_json::to_string_pretty(&report)?;
    if opts.task_id.is_none() && opts.package.is_none() {
        write_verify_file(
            workspace_root,
            &report_path_for(workspace_root, None),
            "verify report",
            report_json.as_bytes(),
        )?;
    }
    if let Some(ref tid) = opts.task_id {
        write_verify_file(
            workspace_root,
            &report_path_for(workspace_root, Some(tid)),
            "verify report",
            report_json.as_bytes(),
        )?;
    }

    // Record metrics into IntentStore.
    let store = IntentStore::open(workspace_root)?;
    store.record_verify_run(RecordVerifyRunInput {
        task_id: opts.task_id,
        head_sha,
        tree_blake3: tree_after,
        clean_stamp,
        check_ok,
        clippy_ok,
        test_ok,
        anti_tautology_ok,
        tests_passed: report.checks.tests_passed,
        tests_failed: report.checks.tests_failed,
    })?;

    Ok(report)
}

fn step_group_ok(steps: &[VerifyStep], kind: &str) -> bool {
    let mut seen = false;
    for s in steps {
        if s.kind == kind {
            seen = true;
            if !s.passed {
                return false;
            }
        }
    }
    seen
}

fn is_rust_source(rel: &str) -> bool {
    rel.ends_with(".rs")
}

fn detect_rust_edition(target_root: &Path) -> &'static str {
    let Ok(toml) = fs::read_to_string(target_root.join("Cargo.toml")) else {
        return "2021";
    };
    for line in toml.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("edition")
            && let Some(rhs) = rest.trim_start().strip_prefix('=')
        {
            let val = rhs.trim().trim_matches(['"', '\'']);
            return match val {
                "2024" => "2024",
                "2021" => "2021",
                "2018" => "2018",
                "2015" => "2015",
                _ => "2021",
            };
        }
    }
    "2021"
}

fn run_chunked_tool(
    target_root: &Path,
    program: &str,
    prefix_args: &[&str],
    files: &[String],
) -> Result<(bool, Vec<String>)> {
    let mut all_ok = true;
    let mut all_diags = Vec::new();
    for chunk in files.chunks(200) {
        let mut args: Vec<String> = prefix_args.iter().map(|s| (*s).to_string()).collect();
        args.push("--".to_string());
        args.extend(chunk.iter().cloned());
        let (ok, _, diags) = run_tool_capture(target_root, program, &args, true)?;
        if !ok {
            all_ok = false;
        }
        all_diags.extend(diags);
    }
    Ok((all_ok, all_diags))
}

struct FmtSpec<'a> {
    language: VerifyLanguage,
    label: &'a str,
    program: &'a str,
    prefix_args: &'a [&'a str],
    base_cmd: &'a str,
    empty_cmd: &'a str,
}

fn record_chunked_fmt_step(
    target_root: &Path,
    state: &mut RunState,
    spec: &FmtSpec<'_>,
    files: &[String],
) -> Result<()> {
    let (passed, diags, command) = if files.is_empty() {
        (true, Vec::new(), spec.empty_cmd.to_string())
    } else {
        let (ok, d) = run_chunked_tool(target_root, spec.program, spec.prefix_args, files)?;
        (ok, d, spec.base_cmd.to_string())
    };
    let fact = format!("{command} passed: {passed}");
    state.record_step(
        VerifyStep {
            language: spec.language,
            kind: "format".to_string(),
            label: spec.label.to_string(),
            command,
            passed,
        },
        diags,
        fact,
    );
    Ok(())
}

fn run_auto_format(
    workspace_root: &Path,
    target_root: &Path,
    task_id: Option<&str>,
    package: Option<&str>,
    languages: &[VerifyLanguage],
    state: &mut RunState,
) -> Result<()> {
    let needs_rs = languages.contains(&VerifyLanguage::Rust);
    let needs_py = languages.contains(&VerifyLanguage::Python);
    let needs_ts = languages.contains(&VerifyLanguage::Typescript);
    if !needs_rs && !needs_py && !needs_ts {
        return Ok(());
    }

    let lease = task_id
        .and_then(|tid| get_lease(workspace_root, tid).ok())
        .filter(|l| !l.owned_paths.is_empty());
    let lease_matcher = lease
        .as_ref()
        .map(anvil_git::WorktreeLease::compile_matcher)
        .transpose()?;

    let mut rs_files = Vec::new();
    let mut py_files = Vec::new();
    let mut ts_files = Vec::new();
    for rel in git_ls_files(target_root, false)? {
        if has_ignored_dir(&rel) {
            continue;
        }
        if let Some(ref matcher) = lease_matcher
            && matcher.check_path(&rel).is_err()
        {
            continue;
        }
        if needs_rs && is_rust_source(&rel) {
            rs_files.push(rel);
        } else if needs_py && is_python_source(&rel) {
            py_files.push(rel);
        } else if needs_ts && is_ts_js_source(&rel) {
            ts_files.push(rel);
        }
    }

    if needs_rs {
        if lease_matcher.is_some() {
            let edition = detect_rust_edition(target_root);
            let base_cmd = format!("rustfmt --edition {edition}");
            record_chunked_fmt_step(
                target_root,
                state,
                &FmtSpec {
                    language: VerifyLanguage::Rust,
                    label: "Format (Rust)",
                    program: "rustfmt",
                    prefix_args: &["--edition", edition],
                    base_cmd: &base_cmd,
                    empty_cmd: "rustfmt (no leased Rust files)",
                },
                &rs_files,
            )?;
        } else {
            let mut fmt_args = vec!["fmt".to_string()];
            if let Some(pkg) = package {
                fmt_args.extend(["-p".to_string(), pkg.to_string()]);
            } else {
                fmt_args.push("--all".to_string());
            }
            let (fmt_ok, _, fmt_diags) = run_tool_capture(target_root, "cargo", &fmt_args, true)?;
            let cmd_label = format!("cargo {}", fmt_args.join(" "));
            state.record_step(
                VerifyStep {
                    language: VerifyLanguage::Rust,
                    kind: "format".to_string(),
                    label: "Format (Rust)".to_string(),
                    command: cmd_label.clone(),
                    passed: fmt_ok,
                },
                fmt_diags,
                format!("{cmd_label} passed: {fmt_ok}"),
            );
        }
    }

    if needs_py {
        record_chunked_fmt_step(
            target_root,
            state,
            &FmtSpec {
                language: VerifyLanguage::Python,
                label: "Format (Ruff)",
                program: "uv",
                prefix_args: &["run", "ruff", "format"],
                base_cmd: "uv run ruff format",
                empty_cmd: "uv run ruff format (no Python files)",
            },
            &py_files,
        )?;
    }

    if needs_ts {
        record_chunked_fmt_step(
            target_root,
            state,
            &FmtSpec {
                language: VerifyLanguage::Typescript,
                label: "Format (Bun)",
                program: "bun",
                prefix_args: &["fmt", "--no-script"],
                base_cmd: "bun fmt --no-script",
                empty_cmd: "bun fmt --no-script (no JS/TS files)",
            },
            &ts_files,
        )?;
    }

    Ok(())
}

fn run_rust_checks(
    target_root: &Path,
    opts: &VerifyOptions,
    scope_label: &str,
    state: &mut RunState,
) -> Result<()> {
    let check_args = cargo_args("check", opts.package.as_deref(), opts.package.is_none());
    let (check_ok, _, check_diag) = run_tool_capture(target_root, "cargo", &check_args, true)?;
    state.record_step(
        VerifyStep {
            language: VerifyLanguage::Rust,
            kind: "typecheck".to_string(),
            label: "Compile".to_string(),
            command: format!("cargo {}", check_args.join(" ")),
            passed: check_ok,
        },
        check_diag,
        format!("cargo check ({scope_label}) passed: {check_ok}"),
    );

    let mut clippy_args = cargo_args("clippy", opts.package.as_deref(), true);
    clippy_args.extend(["--".into(), "-D".into(), "warnings".into()]);
    let (clippy_ok, _, clippy_diag) = run_tool_capture(target_root, "cargo", &clippy_args, true)?;
    state.record_step(
        VerifyStep {
            language: VerifyLanguage::Rust,
            kind: "lint".to_string(),
            label: "Linter".to_string(),
            command: format!("cargo {}", clippy_args.join(" ")),
            passed: clippy_ok,
        },
        clippy_diag,
        format!(
            "cargo {} ({scope_label}) passed: {clippy_ok}",
            clippy_args.join(" ")
        ),
    );

    let test_args = cargo_args("test", opts.package.as_deref(), false);
    let (test_ok, test_output, test_diag) =
        run_tool_capture(target_root, "cargo", &test_args, false)?;
    let parsed = parse_cargo_test_output(&test_output);
    let (passed, failed, ignored) = (parsed.0, parsed.1, parsed.2);
    state.record_tests(parsed);
    state.record_step(
        VerifyStep {
            language: VerifyLanguage::Rust,
            kind: "test".to_string(),
            label: "Tests".to_string(),
            command: format!("cargo {}", test_args.join(" ")),
            passed: test_ok,
        },
        test_diag,
        format!(
            "cargo test ({scope_label}) passed: {test_ok} ({passed} passed, {failed} failed, {ignored} ignored)"
        ),
    );

    if let Some(ref pkg) = opts.package {
        state.inferences.push(format!(
            "Scoped verification passed/ran only for package `{pkg}`; other workspace crates were not exercised in this run."
        ));
        state.unverified_assumptions.push(
            "Unverified crates outside the requested `--package` scope still pass check/clippy/test."
                .to_string(),
        );
    }
    if !opts.scan_all_tests {
        state.unverified_assumptions.push(
            "AST anti-tautology lint scanned added/modified diff test functions; pre-existing untouched test files were not re-linted unless `--scan-all-tests` is passed."
                .to_string(),
        );
    }

    Ok(())
}

fn run_python_checks(target_root: &Path, state: &mut RunState) -> Result<()> {
    let (ty_ok, _, ty_diag) = run_tool_capture(
        target_root,
        "uv",
        &["run", "ty", "check", "--output-format", "concise"],
        true,
    )?;
    state.record_step(
        VerifyStep {
            language: VerifyLanguage::Python,
            kind: "typecheck".to_string(),
            label: "Typecheck (ty)".to_string(),
            command: "uv run ty check".to_string(),
            passed: ty_ok,
        },
        ty_diag,
        format!("uv run ty check passed: {ty_ok}"),
    );

    let (ruff_ok, _, ruff_diag) = run_tool_capture(
        target_root,
        "uv",
        &["run", "ruff", "check", "--output-format", "concise"],
        true,
    )?;
    state.record_step(
        VerifyStep {
            language: VerifyLanguage::Python,
            kind: "lint".to_string(),
            label: "Linter (Ruff)".to_string(),
            command: "uv run ruff check".to_string(),
            passed: ruff_ok,
        },
        ruff_diag,
        format!("uv run ruff check passed: {ruff_ok}"),
    );

    let (mut test_ok, mut test_output, mut test_diag) =
        run_tool_capture(target_root, "uv", &["run", "pytest"], true)?;
    let mut test_cmd = "uv run pytest";

    if !test_ok && is_missing_pytest(&test_output) && !pyproject_declares_pytest(target_root) {
        let res = run_tool_capture(
            target_root,
            "uv",
            &["run", "python", "-m", "unittest", "discover", "-v"],
            true,
        )?;
        test_ok = res.0;
        test_output = res.1;
        test_diag = res.2;
        test_cmd = "uv run python -m unittest discover";
    }

    let parsed = parse_python_test_output(&test_output);
    let (passed, failed, ignored) = (parsed.0, parsed.1, parsed.2);
    state.record_tests(parsed);
    state.record_step(
        VerifyStep {
            language: VerifyLanguage::Python,
            kind: "test".to_string(),
            label: "Tests".to_string(),
            command: test_cmd.to_string(),
            passed: test_ok,
        },
        test_diag,
        format!(
            "{test_cmd} passed: {test_ok} ({passed} passed, {failed} failed, {ignored} skipped)"
        ),
    );

    Ok(())
}

fn run_typescript_checks(target_root: &Path, state: &mut RunState) -> Result<()> {
    let (check_ok, _, check_diag) = run_tool_capture(
        target_root,
        "bun",
        &["check", "--no-script", "--no-pretty"],
        true,
    )?;
    state.record_step(
        VerifyStep {
            language: VerifyLanguage::Typescript,
            kind: "typecheck".to_string(),
            label: "Typecheck (Bun)".to_string(),
            command: "bun check --no-script".to_string(),
            passed: check_ok,
        },
        check_diag,
        format!("bun check passed: {check_ok}"),
    );

    let (lint_ok, _, lint_diag) = run_tool_capture(
        target_root,
        "bun",
        &["lint", "--no-script", "--max-warnings=0"],
        true,
    )?;
    state.record_step(
        VerifyStep {
            language: VerifyLanguage::Typescript,
            kind: "lint".to_string(),
            label: "Linter (Bun)".to_string(),
            command: "bun lint --no-script --max-warnings=0".to_string(),
            passed: lint_ok,
        },
        lint_diag,
        format!("bun lint --max-warnings=0 passed: {lint_ok}"),
    );

    let (test_ok, test_output, test_diag) = run_tool_capture(target_root, "bun", &["test"], true)?;
    let parsed = parse_bun_test_output(&test_output);
    let (passed, failed, ignored) = (parsed.0, parsed.1, parsed.2);
    state.record_tests(parsed);
    state.record_step(
        VerifyStep {
            language: VerifyLanguage::Typescript,
            kind: "test".to_string(),
            label: "Tests (Bun)".to_string(),
            command: "bun test".to_string(),
            passed: test_ok,
        },
        test_diag,
        format!("bun test passed: {test_ok} ({passed} passed, {failed} failed, {ignored} skipped)"),
    );

    Ok(())
}

fn is_missing_pytest(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("failed to spawn: pytest")
        || lower.contains("failed to spawn: `pytest`")
        || lower.contains("no module named pytest")
}

fn pyproject_declares_pytest(target_root: &Path) -> bool {
    let path = target_root.join("pyproject.toml");
    fs::read_to_string(path)
        .map(|s| s.to_ascii_lowercase().contains("pytest"))
        .unwrap_or(false)
}

/// Checks the latest persisted `VerifyReport` against current `HEAD` and workspace `blake3` digest.
pub fn verify_status(
    workspace_root: impl AsRef<Path>,
    task_id: Option<&str>,
) -> Result<VerifyReport> {
    if let Some(tid) = task_id {
        validate_task_id(tid)?;
    }
    let workspace_root = workspace_root.as_ref();
    reject_if_symlink(&workspace_root.join(".anvil"), "anvil directory")?;
    reject_if_symlink(&verify_dir(workspace_root), "verify directory")?;
    let path = report_path_for(workspace_root, task_id);

    let target_root = resolve_task_root(workspace_root, task_id);
    let current_head = current_head_sha(&target_root)?;
    let current_tree = compute_tree_blake3(&target_root, &current_head)?;

    let Some(raw) = read_bounded_file(&path, 4 * 1024 * 1024, "verify report")? else {
        return Ok(VerifyReport {
            task_id: task_id.map(str::to_string),
            target_root: target_root.display().to_string(),
            head_sha: current_head,
            stamped_head: None,
            tree_blake3: current_tree,
            clean_stamp: false,
            stamp_status: StampStatus::Missing,
            timestamp: Timestamp::now(),
            profile: VerifyProfile::default(),
            checks: CheckSummary {
                scope: "none".to_string(),
                ..Default::default()
            },
            artifacts: Vec::new(),
            benchmarks: Vec::new(),
            verified_facts: vec!["No verification report exists yet in .anvil/verify/".to_string()],
            inferences: vec![],
            unverified_assumptions: vec![],
            blocker: Some(Blocker {
                condition: "verification_missing".to_string(),
                evidence: format!("Missing {}", path.display()),
                action_needed: "Run `anvil verify` to emit a HEAD-stamped report.".to_string(),
            }),
        });
    };
    let mut report: VerifyReport = serde_json::from_str(&raw)?;

    if !report.clean_stamp {
        report.stamp_status = StampStatus::Failed;
    } else if report.head_sha != current_head {
        report.clean_stamp = false;
        report.stamped_head = None;
        report.stamp_status = StampStatus::StaleHeadMoved;
        report.verified_facts.push(format!(
            "Stamp invalidated: HEAD moved from {} to {}",
            report.head_sha, current_head
        ));
        report.blocker = Some(Blocker {
            condition: "stale_head_moved".to_string(),
            evidence: format!(
                "Verified HEAD {} != current HEAD {}",
                report.head_sha, current_head
            ),
            action_needed: "Re-run `anvil verify` on the current HEAD commit.".to_string(),
        });
    } else if report.tree_blake3 != current_tree {
        report.clean_stamp = false;
        report.stamped_head = None;
        report.stamp_status = StampStatus::StaleModified;
        report.verified_facts.push(format!(
            "Stamp invalidated: workspace files modified after verification (digest {} != {})",
            report.tree_blake3, current_tree
        ));
        report.blocker = Some(Blocker {
            condition: "stale_modified".to_string(),
            evidence: format!(
                "Verified blake3 {} != current blake3 {}",
                report.tree_blake3, current_tree
            ),
            action_needed: "Re-run `anvil verify` after finalizing file edits.".to_string(),
        });
    } else {
        report.stamp_status = StampStatus::Clean;
    }

    Ok(report)
}

fn cargo_args(subcmd: &str, package: Option<&str>, all_targets: bool) -> Vec<String> {
    let mut args = vec![subcmd.to_string()];
    if let Some(pkg) = package {
        args.extend(["-p".into(), pkg.into()]);
    } else {
        args.push("--workspace".into());
    }
    if all_targets {
        args.push("--all-targets".into());
    }
    args
}

fn resolve_program_and_path(program: &str) -> (PathBuf, Option<OsString>) {
    let current_path = env::var_os("PATH");
    let mut dirs: Vec<PathBuf> = current_path
        .as_deref()
        .map(|p| env::split_paths(p).collect())
        .unwrap_or_default();

    let mut extra_dirs = Vec::new();
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        extra_dirs.push(home.join(".bun/bin"));
        extra_dirs.push(home.join(".local/bin"));
        extra_dirs.push(home.join(".cargo/bin"));
    }
    extra_dirs.push(PathBuf::from("/opt/homebrew/bin"));
    extra_dirs.push(PathBuf::from("/usr/local/bin"));

    for d in extra_dirs {
        if d.is_dir() && !dirs.contains(&d) {
            dirs.push(d);
        }
    }

    let prog_path = Path::new(program);
    let resolved = if prog_path.components().count() > 1 {
        prog_path.to_path_buf()
    } else {
        dirs.iter()
            .map(|d| d.join(program))
            .find(|cand| is_executable_file(cand))
            .unwrap_or_else(|| PathBuf::from(program))
    };

    let joined_path = env::join_paths(&dirs).ok();
    (resolved, joined_path)
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn tail_non_empty_lines(text: &str, max_lines: usize) -> Vec<String> {
    text.lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .rev()
        .take(max_lines)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(str::to_string)
        .collect()
}

fn run_tool_capture(
    cwd: &Path,
    program: &str,
    args: &[impl AsRef<str>],
    diags_from_combined: bool,
) -> Result<(bool, String, Vec<String>)> {
    let (bin, augmented_path) = resolve_program_and_path(program);
    let mut cmd = Command::new(&bin);
    cmd.args(args.iter().map(AsRef::as_ref))
        .env("CARGO_TERM_COLOR", "never")
        .env("NO_COLOR", "1")
        .current_dir(cwd);
    if let Some(path_val) = augmented_path {
        cmd.env("PATH", path_val);
    }

    let out = match cmd.output() {
        Ok(out) => out,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let msg = format!("missing toolchain executable `{program}`: {e}");
            return Ok((false, msg.clone(), vec![msg]));
        }
        Err(e) => return Err(VerifyError::Io(e)),
    };

    let stdout = strip_ansi(&out.stdout);
    let stderr = strip_ansi(&out.stderr);
    let combined = format!("{stdout}\n{stderr}");
    let source = if diags_from_combined {
        &combined
    } else {
        &stderr
    };
    let mut diags = extract_diagnostic_blocks(source);
    if !out.status.success() && diags.is_empty() {
        let tail = tail_non_empty_lines(&combined, 12);
        if !tail.is_empty() {
            diags.push(tail.join("\n"));
        }
    }
    Ok((out.status.success(), combined, diags))
}

fn strip_ansi(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                Some(&'[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(&']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' || (ch == '\x1b' && chars.peek() == Some(&'\\')) {
                            if ch == '\x1b' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn is_single_line_diagnostic(trimmed: &str) -> bool {
    trimmed.contains("): error TS")
        || trimmed.contains(": error[")
        || trimmed.contains(": error:")
        || trimmed.contains(": warning[")
        || is_concise_ruff_line(trimmed)
}

fn is_concise_ruff_line(trimmed: &str) -> bool {
    let Some((prefix, rest)) = trimmed.split_once(": ") else {
        return false;
    };
    let mut parts = prefix.rsplitn(3, ':');
    let Some(col) = parts.next() else {
        return false;
    };
    let Some(line) = parts.next() else {
        return false;
    };
    let Some(file) = parts.next() else {
        return false;
    };
    !file.is_empty()
        && line.chars().all(|c| c.is_ascii_digit())
        && !line.is_empty()
        && col.chars().all(|c| c.is_ascii_digit())
        && !col.is_empty()
        && !rest.trim().is_empty()
}

fn extract_diagnostic_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current = Vec::new();

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("error[")
            || trimmed.starts_with("error:")
            || trimmed.starts_with("warning:")
            || trimmed.starts_with("warn:")
        {
            if !current.is_empty() {
                blocks.push(current.join("\n"));
                current.clear();
            }
            if !trimmed.starts_with("warning: `")
                && !trimmed.starts_with("error: could not compile")
            {
                current.push(line.to_string());
            }
        } else if !current.is_empty() {
            if line.trim().is_empty() {
                blocks.push(current.join("\n"));
                current.clear();
            } else {
                current.push(line.to_string());
            }
        } else if is_single_line_diagnostic(trimmed) {
            blocks.push(line.to_string());
        }
    }
    if !current.is_empty() {
        blocks.push(current.join("\n"));
    }
    blocks
}

fn deduplicate_diagnostics(items: Vec<String>) -> Vec<String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut order = Vec::new();
    for item in items {
        let normalized = item.trim().to_string();
        if normalized.is_empty() {
            continue;
        }
        let count = counts.entry(normalized.clone()).or_insert(0);
        if *count == 0 {
            order.push(normalized);
        }
        *count += 1;
    }
    order
        .into_iter()
        .map(|msg| {
            let n = counts[&msg];
            if n > 1 {
                format!("{msg} (repeated {n}x)")
            } else {
                msg
            }
        })
        .collect()
}

fn parse_cargo_test_output(output: &str) -> (i64, i64, i64, Vec<String>) {
    let mut passed = 0i64;
    let mut failed = 0i64;
    let mut ignored = 0i64;
    let mut failing = Vec::new();

    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("test ") && trimmed.ends_with("... FAILED") {
            let name = trimmed
                .trim_start_matches("test ")
                .trim_end_matches("... FAILED")
                .trim()
                .to_string();
            if !failing.contains(&name) {
                failing.push(name);
            }
        }
        if trimmed.starts_with("test result:") {
            for part in trimmed.split(';') {
                let words: Vec<&str> = part.split_whitespace().collect();
                for win in words.windows(2) {
                    if let Ok(n) = win[0].parse::<i64>() {
                        match win[1] {
                            "passed" => passed += n,
                            "failed" => failed += n,
                            "ignored" => ignored += n,
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    (passed, failed, ignored, failing)
}

fn parse_bun_test_output(output: &str) -> (i64, i64, i64, Vec<String>) {
    let mut passed = 0i64;
    let mut failed = 0i64;
    let mut ignored = 0i64;
    let mut failing = Vec::new();

    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("✗ ") {
            let name = rest
                .rsplit_once(" [")
                .map(|(n, _)| n)
                .unwrap_or(rest)
                .trim()
                .to_string();
            if !name.is_empty() && !failing.contains(&name) {
                failing.push(name);
            }
            continue;
        }

        let words: Vec<&str> = trimmed.split_whitespace().collect();
        if words.len() == 2
            && let Ok(n) = words[0].parse::<i64>()
        {
            match words[1] {
                "pass" => passed += n,
                "fail" => failed += n,
                "skip" | "todo" => ignored += n,
                _ => {}
            }
        }
    }

    (passed, failed, ignored, failing)
}

fn parse_python_test_output(output: &str) -> (i64, i64, i64, Vec<String>) {
    let mut passed = 0i64;
    let mut failed = 0i64;
    let mut ignored = 0i64;
    let mut failing = Vec::new();

    // Unittest state
    let mut unittest_ran: Option<i64> = None;
    let mut unittest_status_seen = false;
    let mut unittest_skipped = 0i64;
    let mut unittest_failed = 0i64;

    for line in output.lines() {
        let trimmed = line.trim();

        // Pytest failing lines: `FAILED tests/test_foo.py::test_bar - AssertionError: ...`
        if let Some(rest) = trimmed.strip_prefix("FAILED ")
            && !rest.starts_with('(')
        {
            let name = rest
                .split_once(" - ")
                .map(|(n, _)| n)
                .unwrap_or(rest)
                .trim()
                .to_string();
            if !name.is_empty() && !failing.contains(&name) {
                failing.push(name);
            }
        }

        // Pytest summary banner: `=== 2 passed, 1 failed, 1 skipped in 0.05s ===`
        if trimmed.starts_with('=') && trimmed.ends_with('=') {
            let inner = trimmed.trim_matches('=').trim();
            let before_in = inner.split(" in ").next().unwrap_or(inner);
            for segment in before_in.split(',') {
                let words: Vec<&str> = segment.split_whitespace().collect();
                if words.len() >= 2
                    && let Ok(n) = words[0].parse::<i64>()
                {
                    match words[1] {
                        "passed" => passed += n,
                        "failed" | "error" | "errors" => failed += n,
                        "skipped" | "xfailed" | "xpassed" => ignored += n,
                        _ => {}
                    }
                }
            }
        }

        // Unittest failure lines: `FAIL: test_bad (module.TestCase.test_bad)` or `ERROR: ...`
        if let Some(rest) = trimmed
            .strip_prefix("FAIL: ")
            .or_else(|| trimmed.strip_prefix("ERROR: "))
        {
            let name = rest.trim().to_string();
            if !name.is_empty() && !failing.contains(&name) {
                failing.push(name);
            }
        }

        // Unittest `Ran N test(s) in ...s`
        if let Some(rest) = trimmed.strip_prefix("Ran ") {
            let words: Vec<&str> = rest.split_whitespace().collect();
            if words.len() >= 2
                && (words[1] == "test" || words[1] == "tests")
                && let Ok(n) = words[0].parse::<i64>()
            {
                unittest_ran = Some(n);
            }
        }

        // Unittest final status line: `OK`, `OK (skipped=1)`, `FAILED (failures=1, errors=1, skipped=1)`
        if trimmed == "OK" || trimmed.starts_with("OK (") || trimmed.starts_with("FAILED (") {
            unittest_status_seen = true;
            if let Some(paren) = trimmed
                .split_once('(')
                .map(|(_, r)| r.trim_end_matches(')'))
            {
                for kv in paren.split(',') {
                    if let Some((k, v)) = kv.trim().split_once('=')
                        && let Ok(n) = v.trim().parse::<i64>()
                    {
                        match k.trim() {
                            "failures" | "errors" => unittest_failed += n,
                            "skipped" | "expected" => unittest_skipped += n,
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    if unittest_status_seen && let Some(total) = unittest_ran {
        failed += unittest_failed;
        ignored += unittest_skipped;
        passed += (total - unittest_failed - unittest_skipped).max(0);
    }

    (passed, failed, ignored, failing)
}

fn first_failed_step<'a>(checks: &'a CheckSummary, kind: &str) -> Option<&'a VerifyStep> {
    checks.steps.iter().find(|s| s.kind == kind && !s.passed)
}

fn step_blocker_meta(
    kind: &str,
    lang: VerifyLanguage,
) -> (&'static str, &'static str, &'static str) {
    match (kind, lang) {
        ("format", VerifyLanguage::Python) => (
            "python_format_failed",
            "uv run ruff format exited non-zero",
            "Fix Python syntax/formatting errors and re-run `anvil verify`.",
        ),
        ("format", VerifyLanguage::Typescript) => (
            "typescript_format_failed",
            "bun fmt exited non-zero",
            "Fix TypeScript/JavaScript syntax/formatting errors and re-run `anvil verify`.",
        ),
        ("format", VerifyLanguage::Rust) => (
            "rust_format_failed",
            "cargo fmt exited non-zero",
            "Fix Rust formatting errors and re-run `anvil verify`.",
        ),
        ("typecheck", VerifyLanguage::Python) => (
            "python_typecheck_failed",
            "uv run ty check exited non-zero",
            "Fix Python type errors reported by `ty` and re-run `anvil verify`.",
        ),
        ("typecheck", VerifyLanguage::Typescript) => (
            "typescript_typecheck_failed",
            "bun check exited non-zero",
            "Fix TypeScript type errors reported by `bun check` and re-run `anvil verify`.",
        ),
        ("typecheck", VerifyLanguage::Rust) => (
            "cargo_check_failed",
            "cargo check exited non-zero",
            "Fix compilation errors and re-run `anvil verify`.",
        ),
        ("lint", VerifyLanguage::Python) => (
            "python_lint_failed",
            "uv run ruff check exited non-zero",
            "Fix Ruff lint errors and re-run `anvil verify`.",
        ),
        ("lint", VerifyLanguage::Typescript) => (
            "typescript_lint_failed",
            "bun lint exited non-zero",
            "Fix `bun lint` errors/warnings and re-run `anvil verify`.",
        ),
        ("lint", VerifyLanguage::Rust) => (
            "cargo_clippy_failed",
            "cargo clippy -- -D warnings exited non-zero",
            "Resolve all clippy warnings and re-run `anvil verify`.",
        ),
        ("test", VerifyLanguage::Python) => (
            "python_test_failed",
            "Python tests exited non-zero",
            "Fix failing implementation or test assertions and re-run `anvil verify`.",
        ),
        ("test", VerifyLanguage::Typescript) => (
            "typescript_test_failed",
            "bun test exited non-zero",
            "Fix failing implementation or test assertions and re-run `anvil verify`.",
        ),
        _ => (
            "cargo_test_failed",
            "cargo test exited non-zero",
            "Fix failing implementation or test assertions and re-run `anvil verify`.",
        ),
    }
}

fn build_blocker(checks: &CheckSummary, mid_run_mutated: bool) -> Blocker {
    if mid_run_mutated {
        return Blocker {
            condition: "workspace_mutated_during_verification".to_string(),
            evidence: "File digest changed while verification commands were running.".to_string(),
            action_needed: "Wait for edits to stop and re-run `anvil verify`.".to_string(),
        };
    }
    let failed_kind = if first_failed_step(checks, "format").is_some() {
        "format"
    } else if !checks.check_ok {
        "typecheck"
    } else if !checks.clippy_ok {
        "lint"
    } else if !checks.anti_tautology_ok {
        let first = checks
            .lint_violations
            .first()
            .map(|v| format!("{}:{} ({}) - {}", v.file, v.line, v.test_name, v.detail))
            .unwrap_or_else(|| "AST anti-tautology violation detected".to_string());
        return Blocker {
            condition: "anti_tautology_lint_failed".to_string(),
            evidence: first,
            action_needed:
                "Replace source-reading, assertionless, or self-mocking tests with real behavioral tests."
                    .to_string(),
        };
    } else if !checks.policy_ok {
        let first = checks.policy_violations.first();
        let evidence = first
            .map(|v| format!("[{}] {}:{} - {}", v.rule_id, v.file, v.line, v.detail))
            .unwrap_or_else(|| "anvil.json policy violation detected".to_string());
        let action_needed = first
            .map(|v| v.remediation.clone())
            .unwrap_or_else(|| "Fix policy violations reported by `anvil.json`.".to_string());
        return Blocker {
            condition: "policy_guard_failed".to_string(),
            evidence,
            action_needed,
        };
    } else if let Some(custom_fail) = checks.steps.iter().find(|s| {
        matches!(
            s.kind.as_str(),
            "runtime" | "formal" | "property" | "benchmark"
        ) && !s.passed
    }) {
        let evidence = checks
            .diagnostics
            .iter()
            .find(|d| d.contains(&custom_fail.label))
            .cloned()
            .unwrap_or_else(|| {
                format!(
                    "Custom {} step `{}` failed",
                    custom_fail.kind, custom_fail.label
                )
            });
        return Blocker {
            condition: "custom_verify_step_failed".to_string(),
            evidence,
            action_needed: format!(
                "Inspect failed `{}` verification output or artifacts and re-run `anvil verify`.",
                custom_fail.label
            ),
        };
    } else {
        "test"
    };
    let lang = first_failed_step(checks, failed_kind).map_or(VerifyLanguage::Rust, |s| s.language);
    let (condition, fallback_ev, action) = step_blocker_meta(failed_kind, lang);
    let evidence = if failed_kind == "test" && !checks.failing_tests.is_empty() {
        format!("Failing test(s): {}", checks.failing_tests.join(", "))
    } else {
        checks
            .diagnostics
            .first()
            .cloned()
            .unwrap_or_else(|| fallback_ev.to_string())
    };
    Blocker {
        condition: condition.to_string(),
        evidence,
        action_needed: action.to_string(),
    }
}

fn benchmarks_path(workspace_root: &Path) -> PathBuf {
    verify_dir(workspace_root).join("benchmarks.json")
}

fn load_benchmark_baselines(workspace_root: &Path) -> Result<BTreeMap<String, f64>> {
    let path = benchmarks_path(workspace_root);
    let Some(raw) = read_bounded_file(&path, 64_000, "benchmarks.json")? else {
        return Ok(BTreeMap::new());
    };
    Ok(serde_json::from_str(&raw)?)
}

fn persist_benchmark_baselines(
    workspace_root: &Path,
    updates: &BTreeMap<String, f64>,
) -> Result<()> {
    let mut baselines = load_benchmark_baselines(workspace_root)?;
    for (k, v) in updates {
        baselines.insert(k.clone(), *v);
    }
    let json = serde_json::to_string_pretty(&baselines)?;
    write_verify_file(
        workspace_root,
        &benchmarks_path(workspace_root),
        "benchmarks.json",
        json.as_bytes(),
    )
}

fn warn_unverified_formal_specs(target_root: &Path, state: &mut RunState) -> Result<()> {
    let has_formal_step = state.steps.iter().any(|s| s.kind == "formal");
    if has_formal_step {
        return Ok(());
    }
    let formal_files: Vec<String> = git_ls_files(target_root, false)?
        .into_iter()
        .filter(|f| {
            !has_ignored_dir(f)
                && (f.ends_with(".tla")
                    || f.ends_with("lakefile.lean")
                    || f.ends_with("lakefile.toml"))
        })
        .take(4)
        .collect();
    if !formal_files.is_empty() {
        state.unverified_assumptions.push(format!(
            "Formal verification file(s) present ({}) without a matching executed `formal` verify_step.",
            formal_files.join(", ")
        ));
    }
    Ok(())
}

fn run_custom_verify_steps(
    workspace_root: &Path,
    target_root: &Path,
    policy: &RepoPolicy,
    opts: &VerifyOptions,
    diff: &DiffScope,
    default_lang: VerifyLanguage,
    state: &mut RunState,
) -> Result<BTreeMap<String, f64>> {
    let changed_paths: Vec<String> = diff.changed_ranges.keys().cloned().collect();
    let worker_cfg = load_worker_config(workspace_root)?;
    let baselines = load_benchmark_baselines(workspace_root)?;
    let mut new_baselines = BTreeMap::new();

    let scope_slug = opts.task_id.as_deref().unwrap_or("latest");
    let v_dir = verify_dir(workspace_root);
    let artifacts_base = v_dir.join("artifacts");
    let artifacts_root = artifacts_base.join(scope_slug);
    reject_if_symlink(&workspace_root.join(".anvil"), "anvil directory")?;
    reject_if_symlink(&v_dir, "verify directory")?;
    reject_if_symlink(&artifacts_base, "artifacts directory")?;
    reject_if_symlink(&artifacts_root, "scoped artifacts directory")?;

    for step in &policy.verify_steps {
        if !step.profiles.contains(&opts.profile) {
            continue;
        }
        if !step.trigger_paths.is_empty() {
            let matcher = GlobMatcher::compile(&step.trigger_paths)?;
            let matched = changed_paths.iter().any(|p| matcher.is_match(p));
            if !matched {
                continue;
            }
        }

        let Some(cmd_spec) = worker_cfg.verify_commands.get(&step.name) else {
            state.unverified_assumptions.push(format!(
                "Declarative verify_step `{}` ({}) matched profile `{}` but has no local command in .anvil/worker.json",
                step.name, step.kind, opts.profile
            ));
            continue;
        };

        let step_art_dir = artifacts_root.join(&step.name);
        reject_if_symlink(&step_art_dir, "step artifact directory")?;
        let (mut ok, output, mut diags) = run_custom_step(
            target_root,
            cmd_spec,
            opts.profile,
            &step.name,
            &step_art_dir,
        )?;

        if ok {
            collect_step_artifacts(
                workspace_root,
                target_root,
                step,
                &step_art_dir,
                &mut ok,
                &mut diags,
                state,
            )?;
            if step.benchmark.is_some()
                && !evaluate_step_benchmark(
                    step,
                    &output,
                    &baselines,
                    &mut diags,
                    &mut new_baselines,
                    state,
                )
            {
                ok = false;
            }
        }

        let fact = format!(
            "Custom {} step `{}` (profile={}) passed: {ok}",
            step.kind, step.name, opts.profile
        );
        state.record_step(
            VerifyStep {
                language: default_lang,
                kind: step.kind.clone(),
                label: step.name.clone(),
                command: cmd_spec.command.join(" "),
                passed: ok,
            },
            diags,
            fact,
        );
    }

    Ok(new_baselines)
}

fn collect_step_artifacts(
    workspace_root: &Path,
    target_root: &Path,
    step: &CustomVerifyStep,
    step_art_dir: &Path,
    ok: &mut bool,
    diags: &mut Vec<String>,
    state: &mut RunState,
) -> Result<()> {
    anvil_intent::reject_if_symlink(&verify_dir(workspace_root), "verify directory")?;
    anvil_intent::reject_if_symlink(step_art_dir, "step artifact directory")?;
    for ap in &step.artifact_paths {
        let safe_ap = safe_rel_path(target_root, Path::new(ap))?;
        let _ = safe_rel_path(step_art_dir, &safe_ap)?;
        let staged_cand = step_art_dir.join(&safe_ap);
        let work_cand = target_root.join(&safe_ap);
        let src_path = if fs::symlink_metadata(&staged_cand)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
        {
            staged_cand
        } else if fs::symlink_metadata(&work_cand)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
        {
            work_cand
        } else {
            *ok = false;
            diags.push(format!(
                "Custom step `{}` succeeded but declared artifact `{ap}` is missing",
                step.name
            ));
            continue;
        };

        let Some(bytes) = read_bounded_bytes(&src_path, MAX_ARTIFACT_BYTES, "verify artifact")?
        else {
            *ok = false;
            diags.push(format!(
                "Custom step `{}` succeeded but declared artifact `{ap}` is missing",
                step.name
            ));
            continue;
        };
        let digest = blake3::hash(&bytes).to_hex().to_string();
        let dest = step_art_dir.join(&safe_ap);
        if src_path != dest {
            reject_if_symlink(&dest, "destination artifact")?;
            write_atomic(&dest, &bytes, false)?;
        }
        let rel_from_ws = dest
            .strip_prefix(workspace_root)
            .unwrap_or(&dest)
            .to_string_lossy()
            .replace('\\', "/");
        let size_bytes = bytes.len() as u64;
        state.verified_facts.push(format!(
            "Stamped artifact `{ap}` from `{}` (blake3={}, {} bytes)",
            step.name,
            &digest[..12.min(digest.len())],
            size_bytes
        ));
        state.artifacts.push(VerifiedArtifact {
            name: ap.clone(),
            step: step.name.clone(),
            rel_path: rel_from_ws,
            blake3: digest,
            size_bytes,
        });
    }
    Ok(())
}

fn evaluate_step_benchmark(
    step: &CustomVerifyStep,
    output: &str,
    baselines: &BTreeMap<String, f64>,
    diags: &mut Vec<String>,
    new_baselines: &mut BTreeMap<String, f64>,
    state: &mut RunState,
) -> bool {
    let Some(ref spec) = step.benchmark else {
        return true;
    };
    let parsed_val = output
        .lines()
        .rev()
        .find_map(|line| {
            line.trim()
                .strip_prefix(&spec.stdout_prefix)
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|num| num.parse::<f64>().ok())
        })
        .filter(|v| v.is_finite());

    let Some(value) = parsed_val else {
        diags.push(format!(
            "Benchmark step `{}` missing finite `{}` output line",
            step.name, spec.stdout_prefix
        ));
        return false;
    };

    let baseline = baselines.get(&spec.metric_name).copied();
    let delta_pct = baseline
        .filter(|b| *b > 0.0)
        .map(|b| ((value - b) / b) * 100.0);

    let mut bench_ok = true;
    if let Some(max_val) = spec.max_value
        && value > max_val
    {
        bench_ok = false;
        diags.push(format!(
            "Benchmark `{}` ({}) measured {value:.3}{} > max_value {max_val:.3}{}",
            step.name, spec.metric_name, spec.unit, spec.unit
        ));
    }
    if let (Some(max_reg), Some(delta)) = (spec.max_regression_pct, delta_pct)
        && delta > max_reg
    {
        bench_ok = false;
        diags.push(format!(
            "Benchmark `{}` ({}) regressed +{delta:.2}% > max_regression_pct {max_reg:.2}%",
            step.name, spec.metric_name
        ));
    }
    if bench_ok {
        new_baselines.insert(spec.metric_name.clone(), value);
    }

    state.verified_facts.push(format!(
        "Benchmark `{}` ({}): {value:.3} {}{}",
        step.name,
        spec.metric_name,
        spec.unit,
        delta_pct
            .map(|d| format!(" (delta={d:+.2}%)"))
            .unwrap_or_default()
    ));
    state.benchmarks.push(BenchmarkResult {
        step: step.name.clone(),
        metric_name: spec.metric_name.clone(),
        unit: spec.unit.clone(),
        value,
        baseline,
        delta_pct,
        passed: bench_ok,
    });
    bench_ok
}

fn run_custom_step(
    cwd: &Path,
    spec: &VerifyCommandSpec,
    profile: VerifyProfile,
    step_name: &str,
    artifact_dir: &Path,
) -> Result<(bool, String, Vec<String>)> {
    let prog = &spec.command[0];
    let (bin, augmented_path) = resolve_program_and_path(prog);
    fs::create_dir_all(artifact_dir)?;

    let bin_str = bin.to_string_lossy();
    let timeout_secs = spec.timeout_secs.unwrap_or(120).clamp(1, 3_600);
    let mut envs: Vec<(&str, &OsStr)> = vec![
        ("NO_COLOR", OsStr::new("1")),
        ("ANVIL_PROFILE", OsStr::new(profile.as_str())),
        ("ANVIL_STEP", OsStr::new(step_name)),
        ("ANVIL_ARTIFACT_DIR", artifact_dir.as_os_str()),
    ];
    if let Some(ref p) = augmented_path {
        envs.push(("PATH", p.as_os_str()));
    }

    let out = match run_command_bounded(ProcessRequest {
        program: &bin_str,
        args: &spec.command[1..],
        cwd,
        envs: &envs,
        stdin: None,
        timeout: Duration::from_secs(timeout_secs),
        max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
    }) {
        Ok(o) => o,
        Err(IntentError::Io(e)) if e.kind() == ErrorKind::NotFound => {
            let msg = format!("Custom step `{step_name}` missing executable `{prog}`: {e}");
            return Ok((false, msg.clone(), vec![msg]));
        }
        Err(e) => return Err(VerifyError::Intent(e)),
    };

    let stdout = strip_ansi(&out.stdout);
    let stderr = strip_ansi(&out.stderr);
    let combined = format!("{stdout}\n{stderr}");

    if out.timed_out {
        return Ok((
            false,
            combined,
            vec![format!(
                "Custom step `{step_name}` timed out after {timeout_secs}s"
            )],
        ));
    }

    let mut diags = Vec::new();
    if !out.success {
        let tail = tail_non_empty_lines(&combined, 10);
        if tail.is_empty() {
            diags.push(format!("Custom step `{step_name}` exited non-zero"));
        } else {
            diags.push(format!(
                "Custom step `{step_name}` failed:\n{}",
                tail.join("\n")
            ));
        }
    }
    Ok((out.success, combined, diags))
}
