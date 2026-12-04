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
fn cli_review_pack_ingest_apply_learnings_statusline_and_reviewer_mcp_end_to_end() {
    let repo = init_git_repo();
    let root = repo.path();

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"e2e_rev\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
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

    // 1. Enqueue commit review and verify statusline surfaces pending count.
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

    // 2. Pack AST review context via CLI.
    let pack = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "review",
            "pack",
            "--commit",
            &sha,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        pack.status.success(),
        "{}",
        String::from_utf8_lossy(&pack.stderr)
    );
    let pack_json: Value = serde_json::from_slice(&pack.stdout).unwrap();
    assert!(
        pack_json["ast_context_xml"]
            .as_str()
            .unwrap()
            .contains("check_idx")
    );

    // 3. Ingest structured CodeRabbit-style JSON via stdin.
    let rev_json = serde_json::json!({
        "verdict": "fail",
        "effort_score": 2,
        "risk_level": "high",
        "summary_md": "Off-by-one bounds check in check_idx",
        "walkthrough_layers": [{"path": "src/lib.rs", "layer": "Core", "summary": "Bounds helper"}],
        "mermaid_diagram": "flowchart LR\nCaller-->check_idx",
        "findings": [{
            "severity": "high",
            "category": "bug",
            "confidence": "high",
            "file": "src/lib.rs",
            "line_start": 2,
            "line_end": 2,
            "mechanism": "i <= len permits out-of-bounds index equal to len",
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
    let fid = ing_val["opened_findings"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 4. Comment, apply patch, add learning, verify insights, and verify pr-bundle --with-walkthrough.
    let cmt = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "finding",
            "comment",
            &fid,
            "--body",
            "Confirmed off-by-one",
        ])
        .output()
        .unwrap();
    assert!(cmt.status.success());

    let apply = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "finding",
            "apply",
            &fid,
        ])
        .output()
        .unwrap();
    assert!(
        apply.status.success(),
        "{}",
        String::from_utf8_lossy(&apply.stderr)
    );
    let applied_val: Value = serde_json::from_slice(&apply.stdout).unwrap();
    assert_eq!(applied_val["status"], "resolved");
    let diff_out = Command::new("git")
        .args(["diff"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&diff_out.stdout).contains("+    i < len"));

    let pr = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "pr-bundle",
            "--with-walkthrough",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(pr.status.success());
    let pr_json: Value = serde_json::from_slice(&pr.stdout).unwrap();
    assert!(
        pr_json["walkthrough"]["mermaid_diagram"]
            .as_str()
            .unwrap()
            .contains("flowchart LR")
    );

    let lrn = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "learning",
            "add",
            "--glob",
            "src/**",
            "--pattern",
            "doc comment",
            "--rationale",
            "Internal helpers skip docs",
        ])
        .output()
        .unwrap();
    assert!(lrn.status.success());

    let ins = Command::new(anvil_bin())
        .args([
            "--workspace",
            root.to_str().unwrap(),
            "review",
            "insights",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(ins.status.success());
    let ins_json: Value = serde_json::from_slice(&ins.stdout).unwrap();
    assert_eq!(ins_json["active_learnings"], 1);

    // 5. Verify `anvil mcp --reviewer` stdio JSON-RPC exposes review tools without repo mutations.
    let mut child = Command::new(anvil_bin())
        .args(["mcp", "--workspace", root.to_str().unwrap(), "--reviewer"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "rev-e2e", "version": "0.1"}}
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let list_resp: Value = serde_json::from_str(&line).unwrap();
    let names: Vec<&str> = list_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"review_pack"));
    assert!(names.contains(&"review_ingest"));
    assert!(names.contains(&"finding_open"));
    assert!(!names.contains(&"worktree_open"));
    assert!(!names.contains(&"intent_close"));
    drop(stdin);
    let _ = child.wait();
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
