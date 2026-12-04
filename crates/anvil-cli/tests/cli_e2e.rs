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
        let out = Command::new("git").args(args).current_dir(root).output().unwrap();
        assert!(out.status.success());
    }
    fs::write(root.join(".gitignore"), ".anvil/\n/target/\n").unwrap();
    fs::write(root.join("README.md"), "# cli test\n").unwrap();
    let add = Command::new("git").args(["add", "."]).current_dir(root).output().unwrap();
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
    assert!(create.status.success(), "{}", String::from_utf8_lossy(&create.stderr));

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
    assert!(sl_text.contains("[T-E2E | standard |"), "unexpected statusline: {sl_text}");
    assert!(sl_text.contains("0 open findings]"), "unexpected statusline: {sl_text}");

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
    let init_resp: Value = serde_json::from_str(&init_line).expect("valid initialize JSON-RPC response");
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
    let list_resp: Value = serde_json::from_str(&list_line).expect("valid tools/list JSON-RPC response");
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
        .args(["--workspace", workspace_root.to_str().unwrap(), "doctor", "--json"])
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
        .args(["--workspace", fresh.path().to_str().unwrap(), "init", "--json"])
        .output()
        .expect("run anvil init");
    assert!(init.status.success());
    let doc = Command::new(anvil_bin())
        .args(["--workspace", fresh.path().to_str().unwrap(), "doctor", "--json"])
        .output()
        .expect("run anvil doctor on initialized dir");
    assert!(doc.status.success(), "{}", String::from_utf8_lossy(&doc.stdout));
}
