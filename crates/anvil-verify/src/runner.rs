use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anvil_git::{current_head_sha, git_ls_files, resolve_task_root};
use anvil_intent::{IntentStore, RecordVerifyRunInput, validate_task_id, write_atomic};
use chrono::Utc;

use crate::anti_tautology::lint_tests_in_diff;
use crate::error::{Result, VerifyError};
use crate::model::{Blocker, CheckSummary, StampStatus, VerifyOptions, VerifyReport};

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

/// Computes a deterministic `blake3` digest over `HEAD` and all non-ignored source files in `target_root`.
pub fn compute_tree_blake3(target_root: &Path, head_sha: &str) -> Result<String> {
    compute_filtered_blake3(target_root, head_sha, false)
}

fn compute_filtered_blake3(
    target_root: &Path,
    head_sha: &str,
    ignore_cargo_lock: bool,
) -> Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(head_sha.as_bytes());
    hasher.update(b"\0");

    for rel in git_ls_files(target_root, false)? {
        if rel.starts_with(".anvil/") || rel.starts_with("target/") {
            continue;
        }
        if ignore_cargo_lock && rel == "Cargo.lock" {
            continue;
        }
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        let full = target_root.join(&rel);
        match fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_symlink() => {
                hasher.update(b"<symlink>");
                hasher.update(fs::read_link(&full)?.to_string_lossy().as_bytes());
            }
            Ok(meta) if meta.is_file() => {
                hasher.update(&fs::read(&full)?);
            }
            Ok(_) => {
                hasher.update(b"<nonfile>");
            }
            Err(_) => {
                hasher.update(b"<deleted>");
            }
        }
        hasher.update(b"\0");
    }

    Ok(hasher.finalize().to_hex().to_string())
}

/// Runs scoped/workspace `cargo check`, `cargo clippy -- -D warnings`, `cargo test`, and AST anti-tautology lints.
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

    let head_sha = current_head_sha(&target_root)?;
    let source_before = compute_filtered_blake3(&target_root, &head_sha, true)?;

    let scope_label = match opts.package.as_deref() {
        Some(pkg) => format!("package:{pkg}"),
        None => "workspace".to_string(),
    };

    let mut raw_diagnostics = Vec::new();

    let check_args = cargo_args("check", opts.package.as_deref(), opts.package.is_none());
    let (check_ok, _, check_diag) = run_cargo(&target_root, &check_args, true)?;
    raw_diagnostics.extend(check_diag);

    let mut clippy_args = cargo_args("clippy", opts.package.as_deref(), true);
    clippy_args.extend(["--".into(), "-D".into(), "warnings".into()]);
    let (clippy_ok, _, clippy_diag) = run_cargo(&target_root, &clippy_args, true)?;
    raw_diagnostics.extend(clippy_diag);

    let lint_violations =
        lint_tests_in_diff(&target_root, opts.base_ref.as_deref(), opts.scan_all_tests)?;
    let anti_tautology_ok = lint_violations.is_empty();

    let test_args = cargo_args("test", opts.package.as_deref(), false);
    let (test_ok, test_output, test_diag) = run_cargo(&target_root, &test_args, false)?;
    raw_diagnostics.extend(test_diag);

    let (tests_passed, tests_failed, tests_ignored, failing_tests) =
        parse_test_output(&test_output);
    let diagnostics = deduplicate_diagnostics(raw_diagnostics);

    // Re-check source digest after run to guarantee no mid-run source mutation invalidates the stamp.
    let source_after = compute_filtered_blake3(&target_root, &head_sha, true)?;
    let tree_after = compute_tree_blake3(&target_root, &head_sha)?;
    let mid_run_mutated = source_before != source_after;

    let checks_passed = check_ok && clippy_ok && test_ok && anti_tautology_ok;
    let (clean_stamp, stamped_head, stamp_status) = if checks_passed && !mid_run_mutated {
        (true, Some(head_sha.clone()), StampStatus::Clean)
    } else if !checks_passed {
        (false, None, StampStatus::Failed)
    } else {
        (false, None, StampStatus::StaleModified)
    };

    let checks = CheckSummary {
        scope: scope_label.clone(),
        check_ok,
        clippy_ok,
        test_ok,
        anti_tautology_ok,
        tests_passed,
        tests_failed,
        tests_ignored,
        failing_tests: failing_tests.clone(),
        diagnostics: diagnostics.clone(),
        lint_violations: lint_violations.clone(),
    };

    let mut verified_facts = vec![
        format!("HEAD commit inspected: {head_sha}"),
        format!("Workspace tree blake3: {tree_after}"),
        format!("cargo check ({scope_label}) passed: {check_ok}"),
        format!("cargo clippy -- -D warnings ({scope_label}) passed: {clippy_ok}"),
        format!(
            "cargo test ({scope_label}) passed: {test_ok} ({tests_passed} passed, {tests_failed} failed, {tests_ignored} ignored)"
        ),
        format!(
            "AST anti-tautology lint clean: {anti_tautology_ok} ({} violation(s))",
            lint_violations.len()
        ),
    ];
    if clean_stamp {
        verified_facts.push(format!("Clean HEAD stamp emitted for {head_sha}"));
    } else {
        verified_facts.push("Clean HEAD stamp REFUSED due to verification failures".to_string());
    }

    let mut inferences = Vec::new();
    let mut unverified_assumptions = Vec::new();
    if let Some(ref pkg) = opts.package {
        inferences.push(format!(
            "Scoped verification passed/ran only for package `{pkg}`; other workspace crates were not exercised in this run."
        ));
        unverified_assumptions.push(
            "Unverified crates outside the requested `--package` scope still pass check/clippy/test."
                .to_string(),
        );
    }
    if !opts.scan_all_tests {
        unverified_assumptions.push(
            "AST anti-tautology lint scanned added/modified diff test functions; pre-existing untouched test files were not re-linted unless `--scan-all-tests` is passed."
                .to_string(),
        );
    }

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
        timestamp: Utc::now(),
        checks,
        verified_facts,
        inferences,
        unverified_assumptions,
        blocker,
    };

    // Persist report JSON atomically.
    let report_json = serde_json::to_string_pretty(&report)?;
    write_atomic(&report_path_for(workspace_root, None), report_json.as_bytes(), false)?;
    if let Some(ref tid) = opts.task_id {
        write_atomic(
            &report_path_for(workspace_root, Some(tid)),
            report_json.as_bytes(),
            false,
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
        tests_passed,
        tests_failed,
    })?;

    Ok(report)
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
    let path = match task_id {
        Some(tid) => {
            let p = report_path_for(workspace_root, Some(tid));
            if p.exists() {
                p
            } else {
                report_path_for(workspace_root, None)
            }
        }
        None => report_path_for(workspace_root, None),
    };

    let target_root = resolve_task_root(workspace_root, task_id);
    let current_head = current_head_sha(&target_root)?;
    let current_tree = compute_tree_blake3(&target_root, &current_head)?;

    if !path.exists() {
        return Ok(VerifyReport {
            task_id: task_id.map(str::to_string),
            target_root: target_root.display().to_string(),
            head_sha: current_head,
            stamped_head: None,
            tree_blake3: current_tree,
            clean_stamp: false,
            stamp_status: StampStatus::Missing,
            timestamp: Utc::now(),
            checks: CheckSummary {
                scope: "none".to_string(),
                check_ok: false,
                clippy_ok: false,
                test_ok: false,
                anti_tautology_ok: false,
                tests_passed: 0,
                tests_failed: 0,
                tests_ignored: 0,
                failing_tests: vec![],
                diagnostics: vec![],
                lint_violations: vec![],
            },
            verified_facts: vec!["No verification report exists yet in .anvil/verify/".to_string()],
            inferences: vec![],
            unverified_assumptions: vec![],
            blocker: Some(Blocker {
                condition: "verification_missing".to_string(),
                evidence: format!("Missing {}", path.display()),
                action_needed: "Run `anvil verify` to emit a HEAD-stamped report.".to_string(),
            }),
        });
    }

    let raw = fs::read_to_string(&path)?;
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

fn run_cargo(cwd: &Path, args: &[String], diags_from_combined: bool) -> Result<(bool, String, Vec<String>)> {
    let out = Command::new("cargo")
        .args(args)
        .env("CARGO_TERM_COLOR", "never")
        .current_dir(cwd)
        .output()?;
    let stdout = strip_ansi(&out.stdout);
    let stderr = strip_ansi(&out.stderr);
    let combined = format!("{stdout}\n{stderr}");
    let diags = extract_diagnostic_blocks(if diags_from_combined { &combined } else { &stderr });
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

fn extract_diagnostic_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current = Vec::new();

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("error[")
            || trimmed.starts_with("error:")
            || trimmed.starts_with("warning:")
        {
            if !current.is_empty() {
                blocks.push(current.join("\n"));
                current.clear();
            }
            if !trimmed.starts_with("warning: `") && !trimmed.starts_with("error: could not compile")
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

fn parse_test_output(output: &str) -> (i64, i64, i64, Vec<String>) {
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

fn build_blocker(checks: &CheckSummary, mid_run_mutated: bool) -> Blocker {
    if mid_run_mutated {
        return Blocker {
            condition: "workspace_mutated_during_verification".to_string(),
            evidence: "File digest changed while verification commands were running.".to_string(),
            action_needed: "Wait for edits to stop and re-run `anvil verify`.".to_string(),
        };
    }
    if !checks.check_ok {
        return Blocker {
            condition: "cargo_check_failed".to_string(),
            evidence: checks
                .diagnostics
                .first()
                .cloned()
                .unwrap_or_else(|| "cargo check exited non-zero".to_string()),
            action_needed: "Fix compilation errors and re-run `anvil verify`.".to_string(),
        };
    }
    if !checks.clippy_ok {
        return Blocker {
            condition: "cargo_clippy_failed".to_string(),
            evidence: checks
                .diagnostics
                .first()
                .cloned()
                .unwrap_or_else(|| "cargo clippy -- -D warnings exited non-zero".to_string()),
            action_needed: "Resolve all clippy warnings and re-run `anvil verify`.".to_string(),
        };
    }
    if !checks.anti_tautology_ok {
        let first = checks
            .lint_violations
            .first()
            .map(|v| format!("{}:{} ({}) - {}", v.file, v.line, v.test_name, v.detail))
            .unwrap_or_else(|| "AST anti-tautology violation detected".to_string());
        return Blocker {
            condition: "anti_tautology_lint_failed".to_string(),
            evidence: first,
            action_needed: "Replace source-reading, assertionless, or self-mocking tests with real behavioral tests.".to_string(),
        };
    }
    Blocker {
        condition: "cargo_test_failed".to_string(),
        evidence: if checks.failing_tests.is_empty() {
            "cargo test exited non-zero".to_string()
        } else {
            format!("Failing test(s): {}", checks.failing_tests.join(", "))
        },
        action_needed: "Fix failing implementation or test assertions and re-run `anvil verify`.".to_string(),
    }
}
