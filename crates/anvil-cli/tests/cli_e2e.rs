use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;
use tempfile::TempDir;

fn anvil_bin() -> &'static str {
    env!("CARGO_BIN_EXE_anvil")
}

fn run_anvil(ws: &Path, args: &[&str]) -> std::process::Output {
    Command::new(anvil_bin())
        .arg("--workspace")
        .arg(ws)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("failed running anvil {:?}: {e}", args))
}

fn run_anvil_ok(ws: &Path, args: &[&str]) -> Vec<u8> {
    let out = run_anvil(ws, args);
    assert!(
        out.status.success(),
        "anvil {:?} failed: {}\n{}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn run_git(ws: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(ws)
        .output()
        .unwrap_or_else(|e| panic!("failed running git {:?}: {e}", args));
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_git_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Anvil CLI Test"]);
    run_git(root, &["config", "user.email", "cli@example.com"]);
    fs::write(root.join(".gitignore"), ".anvil/\n/target/\n").unwrap();
    fs::write(root.join("README.md"), "# cli test\n").unwrap();
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "init"]);
    dir
}

#[test]
fn cli_intent_git_guard_statusline_and_stats_end_to_end() {
    let repo = init_git_repo();
    let root = repo.path();

    // intent create
    run_anvil_ok(
        root,
        &[
            "intent",
            "create",
            "--id",
            "T-E2E",
            "--title",
            "Verify CLI workflow",
            "--tier",
            "standard",
        ],
    );

    // git-guard blocks destructive reset and returns structured JSON
    fs::write(root.join("README.md"), "# modified\n").unwrap();
    let guard = run_anvil(root, &["git-guard", "reset", "--hard"]);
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
    let out = run_anvil_ok(workspace_root, &["doctor", "--json"]);
    let report: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["errors"].as_array().unwrap().len(), 0);
    assert_eq!(report["warnings"].as_array().unwrap().len(), 0);

    // `anvil init` on a fresh dir satisfies `anvil doctor` out of the box.
    let fresh = TempDir::new().unwrap();
    run_anvil_ok(fresh.path(), &["init", "--json"]);
    run_anvil_ok(fresh.path(), &["doctor", "--json"]);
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
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "add lib"]);
    let sha = run_git(root, &["rev-parse", "HEAD"]);

    let default_enq = run_anvil_ok(
        root,
        &[
            "review",
            "enqueue",
            "--sha",
            &sha,
            "--branch",
            "main",
            "--subject",
            "add lib",
        ],
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&default_enq).unwrap(),
        Value::Null,
        "default config must not auto-enqueue commit reviews"
    );

    fs::write(
        root.join("REVIEW.md"),
        "---\nauto_enqueue_on_commit: true\n---\n",
    )
    .unwrap();

    let enq = run_anvil_ok(
        root,
        &[
            "review",
            "enqueue",
            "--sha",
            &sha,
            "--branch",
            "main",
            "--subject",
            "add lib",
        ],
    );
    let enq_json: Value = serde_json::from_slice(&enq).unwrap();
    let job_id = enq_json["id"].as_str().unwrap().to_string();

    let sl = run_anvil_ok(root, &["statusline"]);
    assert!(String::from_utf8_lossy(&sl).contains("rev: 1 pending"));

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

    let no_hooks_out = run_anvil_ok(dir.path(), &["init", "--no-hooks"]);
    let stdout = String::from_utf8_lossy(&no_hooks_out);
    assert!(
        stdout.contains("anvil hooks: skipped (--no-hooks)"),
        "{stdout}"
    );
    assert!(stdout.contains("anvil doctor: ok=true"), "{stdout}");
    assert!(!dir.path().join(".git/hooks/pre-commit").exists());

    let json_out = run_anvil_ok(dir.path(), &["init", "--json"]);
    let report: Value = serde_json::from_slice(&json_out).unwrap();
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

    let push_out = run_anvil_ok(dir.path(), &["init", "--pre-push", "--json"]);
    let push_report: Value = serde_json::from_slice(&push_out).unwrap();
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
    run_git(dir.path(), &["config", "alias.wipe", "reset --hard"]);

    // GIT_CONFIG=/dev/null must not hide `.git/config` destructive aliases.
    let blocked = Command::new(anvil_bin())
        .arg("--workspace")
        .arg(dir.path())
        .args(["git-guard", "--", "wipe"])
        .env("GIT_CONFIG", "/dev/null")
        .env("GIT_DIR", "/nonexistent")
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

    run_anvil_ok(root, &["init", "--no-hooks"]);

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
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "fixture with features"]);

    // `anvil ctx pack --feature auth` emits XML containing only `login` + feature_map metadata.
    let ctx_out = run_anvil_ok(root, &["ctx", "pack", "--feature", "auth"]);
    let xml = String::from_utf8_lossy(&ctx_out);
    assert!(xml.contains("login"));
    assert!(!xml.contains("bill"));
    assert!(xml.contains("<feature_map name=\"auth\""));

    // `anvil worktree open <id> --feature auth` attaches feature paths as owned_paths lease.
    run_anvil_ok(
        root,
        &[
            "intent",
            "create",
            "--id",
            "FEAT-1",
            "--title",
            "Feature task",
        ],
    );

    let wt_out = run_anvil_ok(root, &["worktree", "open", "FEAT-1", "--feature", "auth"]);
    let lease: Value = serde_json::from_slice(&wt_out).unwrap();
    let owned: Vec<&str> = lease["owned_paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(owned, vec!["src/auth/**"]);

    // `anvil doctor --garden --json` passes on clean fixture and includes `garden` summary.
    let doc_out = run_anvil_ok(root, &["doctor", "--garden", "--json"]);
    let report: Value = serde_json::from_slice(&doc_out).unwrap();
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
    let crit_create = run_anvil_ok(
        root,
        &[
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
        ],
    );
    let created_json: Value = serde_json::from_slice(&crit_create).unwrap();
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
    run_git(root, &["add", "src/lib.rs"]);
    run_git(root, &["commit", "-m", "add port"]);

    run_anvil_ok(
        root,
        &[
            "intent",
            "create",
            "--id",
            "HF-1",
            "--title",
            "Harden port parsing",
            "--tier",
            "standard",
        ],
    );

    run_anvil_ok(
        root,
        &[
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
        ],
    );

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
    let list_text_out = run_anvil_ok(root, &["finding", "list"]);
    let list_txt = String::from_utf8_lossy(&list_text_out);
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
    let list_json_out = run_anvil_ok(
        root,
        &[
            "finding",
            "list",
            "--severity",
            "high",
            "--status",
            "open",
            "--json",
        ],
    );
    let filtered: Vec<Value> = serde_json::from_slice(&list_json_out).unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["id"], crit_id);

    // `anvil finding show <ID>` displays full context, -/+ patch diff, and guideline.
    let show_out = run_anvil_ok(root, &["finding", "show", &crit_id]);
    let show_txt = String::from_utf8_lossy(&show_out);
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
    let rev_status = run_anvil_ok(root, &["review", "status"]);
    let rev_status_txt = String::from_utf8_lossy(&rev_status);
    assert!(
        rev_status_txt.contains("guidelines=1 pass/1 fail"),
        "{rev_status_txt}"
    );

    let rev_show = run_anvil_ok(root, &["review", "show", &rev_id]);
    let rev_show_txt = String::from_utf8_lossy(&rev_show);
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

    let rev_show_json = run_anvil_ok(root, &["review", "show", &rev_id, "--json"]);
    let parsed_job: Value = serde_json::from_slice(&rev_show_json).unwrap();
    assert_eq!(parsed_job["id"], rev_id);
    assert_eq!(parsed_job["guideline_checks"].as_array().unwrap().len(), 2);
}

fn run_hook_stdin(args: &[&str], payload: &Value) -> Value {
    let mut child = Command::new(anvil_bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn anvil hook");
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        stdin
            .write_all(serde_json::to_string(payload).unwrap().as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "hook {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid JSON hook output")
}

#[test]
fn hook_pre_tool_use_and_stop_end_to_end() {
    let repo = init_git_repo();
    let root = repo.path();
    let root_str = root.to_string_lossy().into_owned();

    // 1. Bare Git repo (no anvil.json, no .anvil/): destructive git triggers force_ask, safe allows, zero .anvil/ pollution.
    let reset_resp = run_hook_stdin(
        &["hook", "pre-tool-use"],
        &serde_json::json!({
            "cwd": root_str,
            "toolCall": { "name": "run_command", "args": { "CommandLine": "git reset --hard HEAD" } }
        }),
    );
    assert_eq!(reset_resp["decision"], "force_ask");
    assert!(
        reset_resp["reason"]
            .as_str()
            .unwrap()
            .contains("Anvil Git Guard")
    );

    let safe_resp = run_hook_stdin(
        &["hook", "pre-tool-use"],
        &serde_json::json!({
            "cwd": root_str,
            "toolCall": { "name": "run_command", "args": { "CommandLine": "cargo test && git status" } }
        }),
    );
    assert_eq!(safe_resp["decision"], "allow");

    // Bare repo stays completely silent on writes and Stop, never creating `.anvil/`.
    let bare_write = run_hook_stdin(
        &["hook", "pre-tool-use"],
        &serde_json::json!({
            "cwd": root_str,
            "toolCall": { "name": "write_file", "args": { "Path": root.join("NOTES.md") } }
        }),
    );
    assert_eq!(bare_write["decision"], "allow");
    let bare_stop = run_hook_stdin(
        &["hook", "stop"],
        &serde_json::json!({
            "conversationId": "conv-bare",
            "cwd": root_str,
            "terminationReason": "NO_TOOL_CALL"
        }),
    );
    assert!(bare_stop.get("decision").is_none());
    assert!(!root.join(".anvil").exists());

    // 2. Repo with anvil.json: governance -> force_ask, unsolicited .md -> deny, normal edit -> allow.
    fs::write(
        root.join("anvil.json"),
        r#"{
            "markdown_guard": {
                "enabled": true,
                "allow_new_globs": ["README.md"],
                "governance_paths": ["AGENTS.md", "anvil.json"]
            },
            "comment_guard": { "forbid_suppressions": true },
            "structural_rules": [{
                "id": "no-anyhow",
                "files": ["src/**"],
                "forbid_imports": ["anyhow"],
                "remediation": "use typed errors"
            }],
            "stop_hook": { "mode": "policy", "max_retries": 2 }
        }"#,
    )
    .unwrap();
    run_git(root, &["add", "anvil.json"]);
    run_git(root, &["commit", "-m", "add anvil policy"]);

    let gov_resp = run_hook_stdin(
        &["hook", "pre-tool-use"],
        &serde_json::json!({
            "cwd": root_str,
            "toolCall": { "name": "edit_file", "args": { "Path": root.join("anvil.json") } }
        }),
    );
    assert_eq!(gov_resp["decision"], "force_ask");

    let md_resp = run_hook_stdin(
        &["hook", "pre-tool-use"],
        &serde_json::json!({
            "cwd": root_str,
            "toolCall": { "name": "write_file", "args": { "Path": root.join("PLAN.md") } }
        }),
    );
    assert_eq!(md_resp["decision"], "deny");

    // 3. Stop hook enforces structural_rules, caps retries at max_retries (2), and skips USER_CANCELED.
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "use anyhow::Result;\npub fn f() {}\n",
    )
    .unwrap();

    let canceled = run_hook_stdin(
        &["hook", "stop"],
        &serde_json::json!({
            "conversationId": "conv-cancel",
            "cwd": root_str,
            "terminationReason": "USER_CANCELED"
        }),
    );
    assert!(canceled.get("decision").is_none());

    let stop_payload = serde_json::json!({
        "conversationId": format!("conv-stop-{}", std::process::id()),
        "cwd": root_str,
        "terminationReason": "NO_TOOL_CALL"
    });
    let s1 = run_hook_stdin(&["hook", "stop"], &stop_payload);
    assert_eq!(s1["decision"], "continue");
    assert!(s1["reason"].as_str().unwrap().contains("no-anyhow"));

    let s2 = run_hook_stdin(&["hook", "stop"], &stop_payload);
    assert_eq!(s2["decision"], "continue");

    // 3rd Stop hits max_retries=2 circuit breaker and allows termination cleanly.
    let s3 = run_hook_stdin(&["hook", "stop"], &stop_payload);
    assert!(
        s3.get("decision").is_none(),
        "circuit breaker should allow stop: {s3}"
    );

    // 3b. `anvil hook explain` and `anvil verify --fast` expose PreToolUse & Stop checks without `.anvil/`.
    let exp_cmd_out = run_anvil_ok(
        root,
        &[
            "hook",
            "explain",
            "--cmd",
            "git reset --hard HEAD",
            "--json",
        ],
    );
    let exp_cmd: Value = serde_json::from_slice(&exp_cmd_out).unwrap();
    assert_eq!(exp_cmd["decision"], "force_ask");

    let exp_path_out = run_anvil_ok(root, &["hook", "explain", "--path", "PLAN.md"]);
    let exp_path_txt = String::from_utf8_lossy(&exp_path_out);
    assert!(exp_path_txt.starts_with("deny: Anvil Markdown Guard:"));

    let fast_dirty = run_anvil(root, &["verify", "--fast"]);
    assert!(!fast_dirty.status.success());
    let fast_json: Value = serde_json::from_slice(&fast_dirty.stdout).unwrap();
    assert_eq!(fast_json["clean"], false);
    assert!(
        fast_json["policy_violations"]
            .as_array()
            .is_some_and(|v| v.iter().any(|item| item["rule_id"] == "no-anyhow"))
    );
    assert!(!root.join(".anvil").exists());

    fs::write(root.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
    let fast_clean_out = run_anvil_ok(root, &["verify", "--fast"]);
    let fast_clean: Value = serde_json::from_slice(&fast_clean_out).unwrap();
    assert_eq!(fast_clean["clean"], true);
    assert!(!root.join(".anvil").exists());

    // 4. Active worktree lease denies out-of-scope edits on PreToolUse.
    run_anvil_ok(
        root,
        &[
            "intent",
            "create",
            "--id",
            "HOOK-1",
            "--title",
            "lease check",
            "--own",
            "src/**",
        ],
    );
    run_anvil_ok(root, &["worktree", "open", "HOOK-1", "--own", "src/**"]);
    let wt_root = root.join(".anvil/worktrees/HOOK-1");
    let out_of_scope = run_hook_stdin(
        &["hook", "pre-tool-use"],
        &serde_json::json!({
            "cwd": wt_root.to_string_lossy(),
            "toolCall": { "name": "edit_file", "args": { "Path": wt_root.join("README.md") } }
        }),
    );
    assert_eq!(out_of_scope["decision"], "deny");
    assert!(
        out_of_scope["reason"]
            .as_str()
            .unwrap()
            .contains("Anvil Lease Guard")
    );
}

#[test]
fn plugin_install_status_and_uninstall_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let plugin_dir = tmp.path().join("anvil");
    let p_str = plugin_dir.to_string_lossy().into_owned();

    // 1. Default install writes plugin.json, hooks.json, logo, and 3 skills — zero mcp_config.json.
    let install_out = run_anvil_ok(
        tmp.path(),
        &[
            "plugin",
            "install",
            "--dir",
            &p_str,
            "--anvil-bin",
            "/opt/my's/anvil",
            "--json",
        ],
    );
    let inst: Value = serde_json::from_slice(&install_out).unwrap();
    assert_eq!(inst["hooks_configured"], true);
    assert_eq!(inst["mcp_enabled"], false);
    assert_eq!(inst["skills"].as_array().unwrap().len(), 3);
    assert!(plugin_dir.join("plugin.json").is_file());
    assert!(plugin_dir.join("hooks.json").is_file());
    assert!(plugin_dir.join("assets/anvil-logo.jpg").is_file());
    assert!(plugin_dir.join("skills/verify/SKILL.md").is_file());
    assert!(plugin_dir.join("skills/code-review/SKILL.md").is_file());
    assert!(plugin_dir.join("skills/pr-bundle/SKILL.md").is_file());
    assert!(!plugin_dir.join("mcp_config.json").exists());

    let hooks_json: Value =
        serde_json::from_str(&fs::read_to_string(plugin_dir.join("hooks.json")).unwrap()).unwrap();
    assert_eq!(
        hooks_json["anvil-guard"]["PreToolUse"][0]["hooks"][0]["command"],
        "'/opt/my'\\''s/anvil' hook pre-tool-use"
    );
    assert_eq!(
        hooks_json["anvil-guard"]["Stop"][0]["command"],
        "'/opt/my'\\''s/anvil' hook stop"
    );

    // Missing `--anvil-bin` target reports broken hook health with extracted path.
    let broken_st: Value = serde_json::from_slice(&run_anvil_ok(
        tmp.path(),
        &["plugin", "status", "--dir", &p_str, "--json"],
    ))
    .unwrap();
    assert_eq!(broken_st["hook_bin"], "/opt/my's/anvil");
    assert_eq!(broken_st["hook_bin_exists"], false);
    assert_eq!(broken_st["hook_bin_matches_current"], false);
    assert_eq!(broken_st["hooks_healthy"], false);

    // Existing non-current binary reports healthy hooks but stale binary mismatch.
    let alt_bin = tmp.path().join("other-anvil");
    fs::write(&alt_bin, b"#!/bin/sh\n").unwrap();
    run_anvil_ok(
        tmp.path(),
        &[
            "plugin",
            "install",
            "--dir",
            &p_str,
            "--anvil-bin",
            &alt_bin.to_string_lossy(),
            "--json",
        ],
    );
    let stale_st: Value = serde_json::from_slice(&run_anvil_ok(
        tmp.path(),
        &["plugin", "status", "--dir", &p_str, "--json"],
    ))
    .unwrap();
    assert_eq!(stale_st["hook_bin_exists"], true);
    assert_eq!(stale_st["hook_bin_matches_current"], false);
    assert_eq!(stale_st["hooks_healthy"], true);
    let stale_text = String::from_utf8_lossy(&run_anvil_ok(
        tmp.path(),
        &["plugin", "status", "--dir", &p_str],
    ))
    .into_owned();
    assert!(stale_text.contains("hooks=stale"));

    // 2. `--with-mcp` adds mcp_config.json, and `status` reports installed state accurately.
    run_anvil_ok(
        tmp.path(),
        &["plugin", "install", "--dir", &p_str, "--with-mcp", "--json"],
    );
    assert!(plugin_dir.join("mcp_config.json").is_file());
    let status_out = run_anvil_ok(tmp.path(), &["plugin", "status", "--dir", &p_str, "--json"]);
    let st: Value = serde_json::from_slice(&status_out).unwrap();
    assert_eq!(st["installed"], true);
    assert_eq!(st["hooks_configured"], true);
    assert_eq!(st["hook_bin_exists"], true);
    assert_eq!(st["hook_bin_matches_current"], true);
    assert_eq!(st["hooks_healthy"], true);
    assert_eq!(st["mcp_enabled"], true);

    // 3. Reinstall without `--with-mcp` cleans up stale mcp_config.json.
    run_anvil_ok(
        tmp.path(),
        &["plugin", "install", "--dir", &p_str, "--json"],
    );
    assert!(!plugin_dir.join("mcp_config.json").exists());

    // 4. Uninstall refuses unrelated directory, then cleanly removes genuine anvil plugin dir.
    let unrelated = tmp.path().join("other");
    fs::create_dir_all(&unrelated).unwrap();
    fs::write(unrelated.join("plugin.json"), r#"{"name":"someone-else"}"#).unwrap();
    let bad_uninst = run_anvil(
        tmp.path(),
        &["plugin", "uninstall", "--dir", &unrelated.to_string_lossy()],
    );
    assert!(!bad_uninst.status.success());
    assert!(unrelated.exists());

    let uninst_out = run_anvil_ok(
        tmp.path(),
        &["plugin", "uninstall", "--dir", &p_str, "--json"],
    );
    let uninst: Value = serde_json::from_slice(&uninst_out).unwrap();
    assert_eq!(uninst["removed"], true);
    assert!(!plugin_dir.exists());
}
