use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;
use tempfile::TempDir;

fn anvil_bin() -> &'static str {
    env!("CARGO_BIN_EXE_anvil")
}

fn init_git_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Anvil CLI Test"][..],
        &["config", "user.email", "cli@example.com"][..],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    fs::write(root.join(".gitignore"), ".anvil/\n/target/\n").unwrap();
    fs::write(root.join("README.md"), "# cli test\n").unwrap();
    let add = Command::new("git")
        .args(["add", "."])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(add.status.success());
    let commit = Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(commit.status.success());
    dir
}

#[test]
fn cli_intent_git_guard_statusline_and_stats_end_to_end() {
    let repo = init_git_repo();
    let root = repo.path();

    // 1. intent create
    let create = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "intent",
            "create",
            "--id",
            "T-E2E",
            "--title",
            "Verify CLI workflow",
            "--tier",
            "standard",
        ])
        .output()
        .expect("run anvil intent create");
    assert!(
        create.status.success(),
        "{}",
        String::from_utf8_lossy(&create.stderr)
    );

    // 2. git-guard blocks destructive reset and returns structured JSON
    fs::write(root.join("README.md"), "# modified\n").unwrap();
    let guard = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "git-guard",
            "reset",
            "--hard",
        ])
        .output()
        .expect("run anvil git-guard");
    assert!(!guard.status.success());
    let guard_json: Value =
        serde_json::from_slice(&guard.stdout).expect("stdout must be structured JSON");
    assert_eq!(guard_json["blocked"], true);
    assert_eq!(guard_json["subcommand"], "reset");
    assert!(
        guard_json["git_status"]["modified"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "README.md")
    );

    // 3. statusline consumes Antigravity JSON on stdin
    let mut child = Command::new(anvil_bin())
        .args(["statusline"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn statusline");
    {
        let stdin = child.stdin.as_mut().unwrap();
        let payload = serde_json::json!({
            "cwd": root,
            "task_id": "T-E2E"
        });
        stdin.write_all(payload.to_string().as_bytes()).unwrap();
    }
    let sl_out = child.wait_with_output().unwrap();
    assert!(sl_out.status.success());
    let sl_text = String::from_utf8_lossy(&sl_out.stdout);
    assert!(
        sl_text.contains("[T-E2E | standard |"),
        "unexpected statusline: {sl_text}"
    );
    assert!(
        sl_text.contains("0 open findings]"),
        "unexpected statusline: {sl_text}"
    );

    // 4. stats --json reports task count
    let stats = Command::new(anvil_bin())
        .args(["--workspace", root.to_str().unwrap(), "stats", "--json"])
        .output()
        .expect("run anvil stats");
    assert!(stats.status.success());
    let stats_json: Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(stats_json["total_tasks"], 1);
    assert!(stats_json["verify_clean_rate_pct"].is_f64());
    assert!(
        stats_json["git_health"]["commits_analyzed"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    );
}

#[test]
fn cli_mcp_stdio_binary_handles_initialize_and_tools_list() {
    let repo = init_git_repo();
    let root = repo.path();

    let mut child = Command::new(anvil_bin())
        .args(["mcp", "--workspace", root.to_str().unwrap(), "--read-only"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn anvil mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let init_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "cli-e2e-test", "version": "0.1.0" }
        }
    });
    writeln!(stdin, "{init_req}").unwrap();
    stdin.flush().unwrap();

    let mut init_line = String::new();
    reader.read_line(&mut init_line).unwrap();
    let init_resp: Value =
        serde_json::from_str(&init_line).expect("valid initialize JSON-RPC response");
    assert_eq!(init_resp["id"], 1);
    assert!(init_resp["result"]["capabilities"]["tools"].is_object());

    let initialized_notif = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    writeln!(stdin, "{initialized_notif}").unwrap();
    stdin.flush().unwrap();

    let list_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    });
    writeln!(stdin, "{list_req}").unwrap();
    stdin.flush().unwrap();

    let mut list_line = String::new();
    reader.read_line(&mut list_line).unwrap();
    let list_resp: Value =
        serde_json::from_str(&list_line).expect("valid tools/list JSON-RPC response");
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    let tool_names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(tool_names.contains(&"intent_list"));
    assert!(!tool_names.contains(&"intent_create"));

    drop(stdin);
    let _ = child.wait();
}

#[test]
fn cli_doctor_passes_against_actual_workspace_root() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let out = Command::new(anvil_bin())
        .args([
            "--workspace",
            workspace_root.to_str().unwrap(),
            "doctor",
            "--json",
        ])
        .output()
        .expect("run anvil doctor");
    assert!(
        out.status.success(),
        "anvil doctor failed on workspace: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["errors"].as_array().unwrap().len(), 0);
    assert_eq!(report["warnings"].as_array().unwrap().len(), 0);

    // `anvil init` on a fresh dir satisfies `anvil doctor` out of the box.
    let fresh = TempDir::new().unwrap();
    let init = Command::new(anvil_bin())
        .args([
            "--workspace",
            fresh.path().to_str().unwrap(),
            "init",
            "--json",
        ])
        .output()
        .expect("run anvil init");
    assert!(init.status.success());
    let doc = Command::new(anvil_bin())
        .args([
            "--workspace",
            fresh.path().to_str().unwrap(),
            "doctor",
            "--json",
        ])
        .output()
        .expect("run anvil doctor on initialized dir");
    assert!(
        doc.status.success(),
        "{}",
        String::from_utf8_lossy(&doc.stdout)
    );
}

#[test]
fn cli_review_ingest_stdin_and_statusline_roundtrip() {
    let repo = init_git_repo();
    let root = repo.path();

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub fn check_idx(i: usize, len: usize) -> bool {\n    i <= len\n}\n",
    )
    .unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(root)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "add lib"])
        .current_dir(root)
        .output()
        .unwrap();
    let sha = String::from_utf8_lossy(
        &Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(root)
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();

    let default_enq = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "review",
            "enqueue",
            "--sha",
            &sha,
            "--branch",
            "main",
            "--subject",
            "add lib",
        ])
        .output()
        .unwrap();
    assert!(
        default_enq.status.success(),
        "{}",
        String::from_utf8_lossy(&default_enq.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&default_enq.stdout).unwrap(),
        Value::Null,
        "default config must not auto-enqueue commit reviews"
    );

    fs::write(
        root.join("REVIEW.md"),
        "---\nauto_enqueue_on_commit: true\n---\n",
    )
    .unwrap();

    let enq = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "review",
            "enqueue",
            "--sha",
            &sha,
            "--branch",
            "main",
            "--subject",
            "add lib",
        ])
        .output()
        .unwrap();
    assert!(
        enq.status.success(),
        "{}",
        String::from_utf8_lossy(&enq.stderr)
    );
    let enq_json: Value = serde_json::from_slice(&enq.stdout).unwrap();
    let job_id = enq_json["id"].as_str().unwrap().to_string();

    let sl = Command::new(anvil_bin())
        .args(["--workspace", root.to_str().unwrap(), "statusline"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&sl.stdout).contains("rev: 1 pending"));

    let rev_json = serde_json::json!({
        "effort_score": 2,
        "risk_level": "high",
        "summary_md": "Off-by-one bounds check",
        "findings": [{
            "severity": "high",
            "category": "bug",
            "confidence": "high",
            "file": "src/lib.rs",
            "line_start": 2,
            "line_end": 2,
            "mechanism": "i <= len permits out-of-bounds index",
            "suggested_patch": "    i < len"
        }]
    })
    .to_string();

    let mut ing = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "review",
            "ingest",
            "--job",
            &job_id,
            "--commit",
            &sha,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    ing.stdin
        .as_mut()
        .unwrap()
        .write_all(rev_json.as_bytes())
        .unwrap();
    let ing_out = ing.wait_with_output().unwrap();
    assert!(
        ing_out.status.success(),
        "{}",
        String::from_utf8_lossy(&ing_out.stderr)
    );
    let ing_val: Value = serde_json::from_slice(&ing_out.stdout).unwrap();
    assert_eq!(ing_val["opened_findings"].as_array().unwrap().len(), 1);
}

#[test]
fn cli_init_installs_hooks_runs_doctor_and_respects_flags() {
    let dir = init_git_repo();

    let no_hooks_out = Command::new(anvil_bin())
        .arg("--workspace")
        .arg(dir.path())
        .args(["init", "--no-hooks"])
        .output()
        .unwrap();
    assert!(no_hooks_out.status.success(), "{:?}", no_hooks_out);
    let stdout = String::from_utf8_lossy(&no_hooks_out.stdout);
    assert!(
        stdout.contains("anvil hooks: skipped (--no-hooks)"),
        "{stdout}"
    );
    assert!(stdout.contains("anvil doctor: ok=true"), "{stdout}");
    assert!(!dir.path().join(".git/hooks/pre-commit").exists());

    let json_out = Command::new(anvil_bin())
        .arg("--workspace")
        .arg(dir.path())
        .args(["init", "--json"])
        .output()
        .unwrap();
    assert!(json_out.status.success(), "{:?}", json_out);
    let report: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    let hooks: Vec<&str> = report["hooks_installed"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(hooks.contains(&"pre-commit"));
    assert!(hooks.contains(&"post-commit"));
    assert!(!hooks.contains(&"pre-push"));
    assert_eq!(report["doctor"]["ok"].as_bool(), Some(true));
    assert!(dir.path().join(".git/hooks/pre-commit").exists());
    assert!(dir.path().join(".git/hooks/post-commit").exists());
    assert!(!dir.path().join(".git/hooks/pre-push").exists());

    let push_out = Command::new(anvil_bin())
        .arg("--workspace")
        .arg(dir.path())
        .args(["init", "--pre-push", "--json"])
        .output()
        .unwrap();
    assert!(push_out.status.success(), "{:?}", push_out);
    let push_report: Value = serde_json::from_slice(&push_out.stdout).unwrap();
    let push_hooks: Vec<&str> = push_report["hooks_installed"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(push_hooks.contains(&"pre-push"));
    assert!(dir.path().join(".git/hooks/pre-push").exists());
}

#[test]
fn cli_git_guard_sanitizes_git_config_env_variables() {
    let dir = init_git_repo();
    Command::new("git")
        .args(["config", "alias.wipe", "reset --hard"])
        .current_dir(dir.path())
        .status()
        .unwrap();

    // GIT_CONFIG=/dev/null must not hide `.git/config` destructive aliases.
    let blocked = Command::new(anvil_bin())
        .arg("--workspace")
        .arg(dir.path())
        .args(["git-guard", "--", "wipe"])
        .env("GIT_CONFIG", "/dev/null")
        .output()
        .unwrap();
    assert!(!blocked.status.success());

    // GIT_CONFIG_GLOBAL is stripped on Allow so env-injected config does not apply.
    let cfg_dir = TempDir::new().unwrap();
    let evil_cfg = cfg_dir.path().join("evil.gitconfig");
    fs::write(&evil_cfg, "[custom]\n\tinjected = pwn\n").unwrap();
    let probe = Command::new(anvil_bin())
        .arg("--workspace")
        .arg(dir.path())
        .args(["git-guard", "--", "config", "--get", "custom.injected"])
        .env("GIT_CONFIG_GLOBAL", &evil_cfg)
        .output()
        .unwrap();
    assert!(!probe.status.success());
}

#[test]
fn cli_feature_map_scoping_and_doctor_garden_end_to_end() {
    let dir = init_git_repo();
    let root = dir.path();

    Command::new(anvil_bin())
        .args(["--workspace", root.to_str().unwrap(), "init", "--no-hooks"])
        .status()
        .unwrap();

    fs::create_dir_all(root.join("src/auth")).unwrap();
    fs::create_dir_all(root.join("src/billing")).unwrap();
    fs::write(
        root.join("src/auth/mod.rs"),
        "pub fn login() -> bool { true }\n",
    )
    .unwrap();
    fs::write(
        root.join("src/billing/mod.rs"),
        "pub fn bill() -> bool { true }\n",
    )
    .unwrap();
    fs::write(
        root.join("anvil.json"),
        r#"{
            "features": {
                "auth": {
                    "description": "Auth feature",
                    "paths": ["src/auth/**"],
                    "entry_points": ["login"],
                    "user_flows": ["User logs in"]
                },
                "billing": {
                    "description": "Billing feature",
                    "paths": ["src/billing/**"]
                }
            }
        }"#,
    )
    .unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(root)
        .status()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "fixture with features"])
        .current_dir(root)
        .status()
        .unwrap();

    // `anvil ctx pack --feature auth` emits XML containing only `login` + feature_map metadata.
    let ctx_out = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "ctx",
            "pack",
            "--feature",
            "auth",
        ])
        .output()
        .unwrap();
    assert!(ctx_out.status.success(), "{:?}", ctx_out);
    let xml = String::from_utf8_lossy(&ctx_out.stdout);
    assert!(xml.contains("login"));
    assert!(!xml.contains("bill"));
    assert!(xml.contains("<feature_map name=\"auth\""));

    // `anvil worktree open <id> --feature auth` attaches feature paths as owned_paths lease.
    let create_out = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "intent",
            "create",
            "--id",
            "FEAT-1",
            "--title",
            "Feature task",
        ])
        .output()
        .unwrap();
    assert!(create_out.status.success(), "{:?}", create_out);

    let wt_out = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "worktree",
            "open",
            "FEAT-1",
            "--feature",
            "auth",
        ])
        .output()
        .unwrap();
    assert!(wt_out.status.success(), "{:?}", wt_out);
    let lease: Value = serde_json::from_slice(&wt_out.stdout).unwrap();
    let owned: Vec<&str> = lease["owned_paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(owned, vec!["src/auth/**"]);

    // `anvil doctor --garden --json` passes on clean fixture and includes `garden` summary.
    let doc_out = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "doctor",
            "--garden",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        doc_out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&doc_out.stdout),
        String::from_utf8_lossy(&doc_out.stderr)
    );
    let report: Value = serde_json::from_slice(&doc_out.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert!(report["garden"].is_object());
    assert_eq!(
        report["garden"]["uncovered_source_files"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // `anvil intent create` applies Trust Zone escalation immediately in returned `scale_route`.
    fs::write(
        root.join("anvil.json"),
        r#"{"trust_zones":{"critical_paths":["src/auth/**"]}}"#,
    )
    .unwrap();
    let crit_create = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "intent",
            "create",
            "--id",
            "CRIT-CLI",
            "--title",
            "Auth fix",
            "--tier",
            "quick",
            "--own",
            "src/auth/mod.rs",
        ])
        .output()
        .unwrap();
    assert!(crit_create.status.success());
    let created_json: Value = serde_json::from_slice(&crit_create.stdout).unwrap();
    assert_eq!(created_json["scale_route"]["tier"], "standard");
    assert_eq!(created_json["scale_route"]["trust_zone"], "critical");
    assert_eq!(created_json["scale_route"]["auto_merge_allowed"], false);
}

#[test]
fn cli_finding_list_show_and_review_show_default_to_human_text_with_json_opt_in() {
    let repo = init_git_repo();
    let root = repo.path();

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub fn port() -> u16 {\n    \"8080\".parse().unwrap()\n}\n",
    )
    .unwrap();
    Command::new("git")
        .args(["add", "src/lib.rs"])
        .current_dir(root)
        .status()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "add port"])
        .current_dir(root)
        .status()
        .unwrap();

    Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "intent",
            "create",
            "--id",
            "HF-1",
            "--title",
            "Harden port parsing",
            "--tier",
            "standard",
        ])
        .status()
        .unwrap();

    let open_low = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "finding",
            "open",
            "--task",
            "HF-1",
            "--severity",
            "low",
            "--title",
            "Minor naming nit",
            "--guideline",
            "REVIEW.md: Concise comments",
            "--file",
            "src/lib.rs",
            "--line",
            "1",
            "--mechanism",
            "Function name could be clearer.",
        ])
        .output()
        .unwrap();
    assert!(open_low.status.success());

    let rev_json = serde_json::json!({
        "verdict": "fail",
        "effort_score": 2,
        "risk_level": "high",
        "summary_md": "Unwrap risks panic on malformed port.",
        "guideline_checks": [
            {"guideline": "REVIEW.md: Robustness & security", "status": "fail", "note": "unwrap() panics"},
            {"guideline": "REVIEW.md: Keep tests minimal", "status": "pass", "note": "No bloat"}
        ],
        "findings": [{
            "severity": "critical",
            "category": "error_handling",
            "confidence": "high",
            "title": "Unwrap panics on malformed input",
            "guideline_ref": "REVIEW.md: Robustness & security",
            "file": "src/lib.rs",
            "line_start": 2,
            "line_end": 2,
            "mechanism": "Calling parse().unwrap() aborts the process on bad input instead of propagating a typed error.",
            "suggested_patch": "    \"8080\".parse().unwrap_or(8080)"
        }]
    })
    .to_string();

    let mut ing = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "review",
            "ingest",
            "--task",
            "HF-1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    ing.stdin
        .as_mut()
        .unwrap()
        .write_all(rev_json.as_bytes())
        .unwrap();
    let ing_out = ing.wait_with_output().unwrap();
    assert!(ing_out.status.success());
    let ing_val: Value = serde_json::from_slice(&ing_out.stdout).unwrap();
    let rev_id = ing_val["job"]["id"].as_str().unwrap().to_string();
    let crit_id = ing_val["opened_findings"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Default `anvil finding list` prints human-readable report sorted by severity.
    let list_text_out = Command::new(anvil_bin())
        .args(["--workspace", root.to_str().unwrap(), "finding", "list"])
        .output()
        .unwrap();
    assert!(list_text_out.status.success());
    let list_txt = String::from_utf8_lossy(&list_text_out.stdout);
    assert!(list_txt.contains("OPEN (2)"), "{list_txt}");
    assert!(
        list_txt.contains("Unwrap panics on malformed input"),
        "{list_txt}"
    );
    assert!(
        list_txt.contains("Guideline: REVIEW.md: Robustness & security"),
        "{list_txt}"
    );
    let crit_pos = list_txt.find("Unwrap panics on malformed input").unwrap();
    let low_pos = list_txt.find("Minor naming nit").unwrap();
    assert!(crit_pos < low_pos, "critical should render before low");

    // `--json` + `--severity` filter returns JSON array.
    let list_json_out = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "finding",
            "list",
            "--severity",
            "high",
            "--status",
            "open",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(list_json_out.status.success());
    let filtered: Vec<Value> = serde_json::from_slice(&list_json_out.stdout).unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["id"], crit_id);

    // `anvil finding show <ID>` displays full context, -/+ patch diff, and guideline.
    let show_out = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "finding",
            "show",
            &crit_id,
        ])
        .output()
        .unwrap();
    assert!(show_out.status.success());
    let show_txt = String::from_utf8_lossy(&show_out.stdout);
    assert!(
        show_txt.contains("-   2 │     \"8080\".parse().unwrap()"),
        "{show_txt}"
    );
    assert!(
        show_txt.contains("+     │     \"8080\".parse().unwrap_or(8080)"),
        "{show_txt}"
    );
    assert!(
        show_txt.contains("Guideline: REVIEW.md: Robustness & security"),
        "{show_txt}"
    );

    // `anvil review status` and `anvil review show` default to human-readable output + `--json` opt-in.
    let rev_status = Command::new(anvil_bin())
        .args(["--workspace", root.to_str().unwrap(), "review", "status"])
        .output()
        .unwrap();
    assert!(rev_status.status.success());
    let rev_status_txt = String::from_utf8_lossy(&rev_status.stdout);
    assert!(
        rev_status_txt.contains("guidelines=1 pass/1 fail"),
        "{rev_status_txt}"
    );

    let rev_show = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "review",
            "show",
            &rev_id,
        ])
        .output()
        .unwrap();
    assert!(rev_show.status.success());
    let rev_show_txt = String::from_utf8_lossy(&rev_show.stdout);
    assert!(
        rev_show_txt.contains("Guideline Compliance:"),
        "{rev_show_txt}"
    );
    assert!(
        rev_show_txt.contains("[FAIL] REVIEW.md: Robustness & security"),
        "{rev_show_txt}"
    );
    assert!(
        rev_show_txt.contains("[PASS] REVIEW.md: Keep tests minimal"),
        "{rev_show_txt}"
    );

    let rev_show_json = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "review",
            "show",
            &rev_id,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(rev_show_json.status.success());
    let parsed_job: Value = serde_json::from_slice(&rev_show_json.stdout).unwrap();
    assert_eq!(parsed_job["id"], rev_id);
    assert_eq!(parsed_job["guideline_checks"].as_array().unwrap().len(), 2);
}
