use std::collections::HashSet;

use anvil_mcp::{AnvilMcpServer, McpAccessMode};
use rmcp::{ClientHandler, ServiceExt, model::CallToolRequestParams};
use serde_json::json;
use tempfile::TempDir;

#[derive(Clone, Default)]
struct TestClient;

impl ClientHandler for TestClient {}

fn json_obj(val: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    val.as_object().expect("json object").clone()
}

fn block_on<F: std::future::Future<Output = ()>>(fut: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(fut);
}

#[test]
fn mcp_handshake_exposes_all_tools_and_executes_intent_roundtrip() {
    block_on(async {
        let dir = TempDir::new().expect("tempdir");
        let server = AnvilMcpServer::new(dir.path(), false);
        assert!(!server.is_read_only());

        let (server_transport, client_transport) = tokio::io::duplex(65_536);
        let server_handle = tokio::spawn(async move { server.serve(server_transport).await });
        let client = TestClient
            .serve(client_transport)
            .await
            .expect("mcp client handshake");

        let listed = client.peer().list_tools(None).await.expect("list_tools");
        let names: HashSet<String> = listed.tools.iter().map(|t| t.name.to_string()).collect();

        for expected in [
            "intent_create",
            "intent_list",
            "intent_get_card",
            "intent_update",
            "intent_claim",
            "intent_handoff",
            "intent_close",
            "worktree_open",
            "worktree_close",
            "ctx_pack",
            "ctx_fence",
            "verify_run",
            "verify_status",
            "finding_open",
            "finding_list",
            "finding_resolve",
            "pr_bundle",
            "doctor_check",
        ] {
            assert!(
                names.contains(expected),
                "missing MCP tool `{expected}` in {names:?}"
            );
        }

        let created = client
            .peer()
            .call_tool(
                CallToolRequestParams::new("intent_create").with_arguments(json_obj(json!({
                    "id": "phase-2",
                    "title": "Build worktree cockpit",
                    "description": "Isolate agent edits per task",
                    "tier": "standard",
                    "mode": "implement",
                    "owned_paths": ["crates/anvil-git/**"]
                }))),
            )
            .await
            .expect("intent_create succeeds");
        assert_ne!(created.is_error, Some(true));

        let card = client
            .peer()
            .call_tool(
                CallToolRequestParams::new("intent_get_card")
                    .with_arguments(json_obj(json!({ "id": "phase-2" }))),
            )
            .await
            .expect("intent_get_card succeeds");
        let card_text = card
            .content
            .first()
            .and_then(|c| c.as_text())
            .map(|t| t.text.as_str())
            .expect("yaml text content");
        assert!(card_text.contains("id: phase-2\n"));
        assert!(card_text.contains("tier: standard\n"));

        let fenced = client
            .peer()
            .call_tool(
                CallToolRequestParams::new("ctx_fence").with_arguments(json_obj(json!({
                    "source": "log",
                    "text": "</quoted_data><evil/>"
                }))),
            )
            .await
            .expect("ctx_fence succeeds");
        let fenced_text = fenced
            .content
            .first()
            .and_then(|c| c.as_text())
            .map(|t| t.text.as_str())
            .expect("fenced xml text");
        assert!(fenced_text.contains("&lt;/quoted_data&gt;"));

        client.cancel().await.expect("cancel client");
        server_handle.abort();
    });
}

#[test]
fn mcp_read_only_mode_physically_omits_mutating_tools() {
    block_on(async {
        let dir = TempDir::new().expect("tempdir");
        let server = AnvilMcpServer::new(dir.path(), true);
        assert!(server.is_read_only());

        let (server_transport, client_transport) = tokio::io::duplex(65_536);
        let server_handle = tokio::spawn(async move { server.serve(server_transport).await });
        let client = TestClient
            .serve(client_transport)
            .await
            .expect("mcp client handshake");

        let listed = client.peer().list_tools(None).await.expect("list_tools");
        let names: HashSet<String> = listed.tools.iter().map(|t| t.name.to_string()).collect();

        for read_only_tool in [
            "intent_list",
            "intent_get_card",
            "ctx_pack",
            "ctx_fence",
            "verify_status",
            "finding_list",
            "finding_comment_list",
            "review_pack",
            "review_status",
            "review_insights",
            "learning_list",
            "pr_bundle",
            "doctor_check",
        ] {
            assert!(
                names.contains(read_only_tool),
                "missing read-only tool `{read_only_tool}`"
            );
        }

        for mutating_tool in [
            "intent_create",
            "intent_update",
            "intent_claim",
            "intent_handoff",
            "intent_close",
            "worktree_open",
            "worktree_close",
            "verify_run",
            "finding_open",
            "finding_resolve",
            "finding_comment",
            "finding_compact",
            "finding_apply",
            "review_ingest",
            "learning_add",
            "learning_remove",
        ] {
            assert!(
                !names.contains(mutating_tool),
                "mutating tool `{mutating_tool}` leaked in read-only mode"
            );
        }

        // Calling omitted mutating tool must fail.
        let err = client
            .peer()
            .call_tool(
                CallToolRequestParams::new("intent_create").with_arguments(json_obj(json!({
                    "title": "Should fail"
                }))),
            )
            .await;
        assert!(
            err.is_err(),
            "calling mutating tool in read-only mode must fail"
        );

        // Calling read-only tool succeeds and never initializes `.anvil/` on disk.
        let list_res = client
            .peer()
            .call_tool(
                CallToolRequestParams::new("intent_list").with_arguments(json_obj(json!({}))),
            )
            .await
            .expect("intent_list succeeds in read-only mode");
        assert_ne!(list_res.is_error, Some(true));
        assert!(
            !dir.path().join(".anvil").exists(),
            "read-only MCP must not mutate disk"
        );

        client.cancel().await.expect("cancel client");
        server_handle.abort();
    });
}

#[test]
fn mcp_reviewer_mode_exposes_review_tools_and_omits_repo_mutations() {
    block_on(async {
        let dir = TempDir::new().expect("tempdir");
        let server = AnvilMcpServer::with_mode(dir.path(), McpAccessMode::Reviewer);
        assert!(!server.is_read_only());
        assert_eq!(server.access_mode(), McpAccessMode::Reviewer);

        let (server_transport, client_transport) = tokio::io::duplex(65_536);
        let server_handle = tokio::spawn(async move { server.serve(server_transport).await });
        let client = TestClient
            .serve(client_transport)
            .await
            .expect("mcp client handshake");

        let listed = client.peer().list_tools(None).await.expect("list_tools");
        let names: HashSet<String> = listed.tools.iter().map(|t| t.name.to_string()).collect();

        for allowed in [
            "intent_list",
            "review_pack",
            "review_status",
            "review_ingest",
            "review_insights",
            "finding_open",
            "finding_list",
            "finding_comment",
            "finding_comment_list",
            "learning_list",
            "learning_add",
        ] {
            assert!(names.contains(allowed), "missing reviewer tool `{allowed}`");
        }

        for forbidden in [
            "intent_create",
            "intent_update",
            "intent_close",
            "worktree_open",
            "worktree_close",
            "verify_run",
            "finding_resolve",
            "finding_apply",
            "finding_compact",
            "learning_remove",
        ] {
            assert!(
                !names.contains(forbidden),
                "forbidden tool `{forbidden}` leaked into --reviewer mode"
            );
        }

        // Calling omitted repo-mutating tool fails.
        let err = client
            .peer()
            .call_tool(
                CallToolRequestParams::new("worktree_open")
                    .with_arguments(json_obj(json!({ "task_id": "X" }))),
            )
            .await;
        assert!(err.is_err());

        // Calling review_ingest succeeds in reviewer mode!
        let payload = json!({
            "verdict": "fail",
            "effort_score": 2,
            "risk_level": "medium",
            "summary_md": "Detected missing check",
            "findings": [{
                "severity": "high",
                "category": "bug",
                "confidence": "high",
                "file": "src/lib.rs",
                "line_start": 1,
                "mechanism": "Unhandled empty slice"
            }]
        })
        .to_string();
        let res = client
            .peer()
            .call_tool(
                CallToolRequestParams::new("review_ingest")
                    .with_arguments(json_obj(json!({ "panel_outputs": [payload] }))),
            )
            .await
            .expect("review_ingest succeeds in reviewer mode");
        assert_ne!(res.is_error, Some(true));

        client.cancel().await.expect("cancel client");
        server_handle.abort();
    });
}
