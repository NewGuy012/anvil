use std::path::PathBuf;
use std::sync::Arc;

use anvil_ctx::{PackOptions, ctx_fence, ctx_pack};
use anvil_git::{worktree_close, worktree_open};
use anvil_intent::{
    CreateTaskInput, FindingSeverity, FindingStatus, IntentStore, ListTasksFilter,
    OpenFindingInput, TaskMode, TaskStatus, TaskTier, UpdateTaskInput, route_task,
};
use anvil_review::{doctor_check, finding_list, finding_open, finding_resolve, pr_bundle};
use anvil_verify::{VerifyOptions, verify_run, verify_status};
use rmcp::{
    ErrorData, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};

use crate::error::{McpServerError, Result as McpResult};
use crate::params::{
    CtxFenceParams, CtxPackParams, FindingListParams, FindingOpenParams, FindingResolveParams,
    IntentCreateParams, IntentGetCardParams, IntentListParams, IntentUpdateParams, PrBundleParams,
    VerifyParams, VerifyStatusParams, WorktreeCloseParams, WorktreeOpenParams,
};

/// Official `rmcp` MCP server exposing `anvil` tools with optional `--read-only` tool omission.
#[derive(Debug, Clone)]
pub struct AnvilMcpServer {
    workspace_root: Arc<PathBuf>,
    read_only: bool,
    tool_router: ToolRouter<Self>,
}

impl AnvilMcpServer {
    /// Creates a new `AnvilMcpServer` bound to `workspace_root`.
    /// When `read_only` is `true`, mutating tools are physically excluded from the tool router.
    pub fn new(workspace_root: impl Into<PathBuf>, read_only: bool) -> Self {
        let tool_router = if read_only {
            Self::read_only_router()
        } else {
            Self::read_only_router() + Self::mutating_router()
        };
        Self {
            workspace_root: Arc::new(workspace_root.into()),
            read_only,
            tool_router,
        }
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Runs the MCP server over standard input/output until the client closes the connection.
    pub async fn serve_stdio(self) -> McpResult<()> {
        let running = self
            .serve(rmcp::transport::io::stdio())
            .await
            .map_err(|e| McpServerError::Transport(e.to_string()))?;
        running
            .waiting()
            .await
            .map_err(|e| McpServerError::Transport(e.to_string()))?;
        Ok(())
    }

    async fn run_blocking<T, F>(&self, f: F) -> Result<T, ErrorData>
    where
        T: Send + 'static,
        F: FnOnce(PathBuf) -> McpResult<T> + Send + 'static,
    {
        let root = (*self.workspace_root).clone();
        let res = tokio::task::spawn_blocking(move || f(root))
            .await
            .map_err(|e| ErrorData::from(McpServerError::Join(e)))?;
        res.map_err(ErrorData::from)
    }
}

#[tool_router(router = read_only_router)]
impl AnvilMcpServer {
    #[tool(
        name = "intent_list",
        description = "List tasks from the local anvil IntentStore (.anvil/state.db) with optional status, tier, or mode filters."
    )]
    async fn intent_list(
        &self,
        Parameters(params): Parameters<IntentListParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let out = self
            .run_blocking(move |root| {
                let status = params.status.as_deref().map(str::parse::<TaskStatus>).transpose()?;
                let tier = params.tier.as_deref().map(str::parse::<TaskTier>).transpose()?;
                let mode = params.mode.as_deref().map(str::parse::<TaskMode>).transpose()?;
                let store = IntentStore::open_readonly(root)?;
                let tasks = store.list_tasks(ListTasksFilter { status, tier, mode })?;
                Ok(serde_json::to_string_pretty(&tasks)?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(out)]))
    }

    #[tool(
        name = "intent_get_card",
        description = "Return a compact YAML task card including computed ScaleRoute policy, worktree lease, and findings summary."
    )]
    async fn intent_get_card(
        &self,
        Parameters(params): Parameters<IntentGetCardParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let yaml = self
            .run_blocking(move |root| {
                let store = IntentStore::open_readonly(root)?;
                Ok(store.get_card_yaml(&params.id)?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(yaml)]))
    }

    #[tool(
        name = "ctx_pack",
        description = "Pack scoped Rust files into a token-efficient XML bundle with Tree-sitter AST public signatures and full source only for targeted files."
    )]
    async fn ctx_pack_tool(
        &self,
        Parameters(params): Parameters<CtxPackParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let xml = self
            .run_blocking(move |root| {
                let res = ctx_pack(
                    root,
                    PackOptions {
                        scope_paths: params.scope_paths.unwrap_or_default(),
                        target_files: params.target_files.unwrap_or_default(),
                        include_private: params.include_private.unwrap_or(false),
                        max_bytes: params.max_bytes,
                    },
                )?;
                Ok(res.xml)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(xml)]))
    }

    #[tool(
        name = "ctx_fence",
        description = "Wrap untrusted external logs, issues, or pasted snippets inside an XML-escaped <quoted_data> block."
    )]
    async fn ctx_fence_tool(
        &self,
        Parameters(params): Parameters<CtxFenceParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let fenced = ctx_fence(&params.source, params.label.as_deref(), &params.text);
        Ok(CallToolResult::success(vec![ContentBlock::text(fenced.xml)]))
    }

    #[tool(
        name = "verify_status",
        description = "Inspect whether the latest HEAD-stamped verification report is still clean or invalidated by edits or HEAD changes."
    )]
    async fn verify_status_tool(
        &self,
        Parameters(params): Parameters<VerifyStatusParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let json = self
            .run_blocking(move |root| {
                let report = verify_status(root, params.task_id.as_deref())?;
                Ok(serde_json::to_string_pretty(&report)?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }

    #[tool(
        name = "finding_list",
        description = "List SARIF-lite adversarial review findings from .anvil/state.db."
    )]
    async fn finding_list_tool(
        &self,
        Parameters(params): Parameters<FindingListParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let json = self
            .run_blocking(move |root| {
                let findings = finding_list(
                    root,
                    params.task_id.as_deref(),
                    params.open_only.unwrap_or(false),
                )?;
                Ok(serde_json::to_string_pretty(&findings)?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }

    #[tool(
        name = "pr_bundle",
        description = "Build a transcript-free 3-section (Outcome, Verification, Risk) PR bundle from the Intent card, git diff <base>...HEAD, and HEAD-stamped verification report."
    )]
    async fn pr_bundle_tool(
        &self,
        Parameters(params): Parameters<PrBundleParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let json = self
            .run_blocking(move |root| {
                let bundle =
                    pr_bundle(root, params.task_id.as_deref(), params.base_ref.as_deref())?;
                Ok(serde_json::to_string_pretty(&bundle)?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }

    #[tool(
        name = "doctor_check",
        description = "Audit repository hygiene: AGENTS.md limits, CLAUDE.md symlink, flat .agents/rules/*.md triggers, skills, mcp_config.json, and absence of deprecated workflows or rotting plans."
    )]
    async fn doctor_check_tool(&self) -> std::result::Result<CallToolResult, ErrorData> {
        let json = self
            .run_blocking(move |root| {
                let report = doctor_check(root)?;
                Ok(serde_json::to_string_pretty(&report)?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }
}

#[tool_router(router = mutating_router)]
impl AnvilMcpServer {
    #[tool(
        name = "intent_create",
        description = "Create a new task in .anvil/state.db and .anvil/events.jsonl with Task-Scale Router policy."
    )]
    async fn intent_create(
        &self,
        Parameters(params): Parameters<IntentCreateParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let json = self
            .run_blocking(move |root| {
                let tier = params.tier.as_deref().map(str::parse::<TaskTier>).transpose()?;
                let mode = params.mode.as_deref().map(str::parse::<TaskMode>).transpose()?;
                let store = IntentStore::open(root)?;
                let task = store.create_task(CreateTaskInput {
                    id: params.id,
                    title: params.title,
                    description: params.description.unwrap_or_default(),
                    tier,
                    mode,
                    acceptance_criteria: params.acceptance_criteria.unwrap_or_default(),
                    owned_paths: params.owned_paths.unwrap_or_default(),
                })?;
                let scale_route = route_task(task.tier, task.mode);
                Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "task": task,
                    "scale_route": scale_route,
                }))?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }

    #[tool(
        name = "intent_update",
        description = "Update task status, mode, tier, acceptance criteria, or owned_paths in .anvil/state.db."
    )]
    async fn intent_update(
        &self,
        Parameters(params): Parameters<IntentUpdateParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let json = self
            .run_blocking(move |root| {
                let tier = params.tier.as_deref().map(str::parse::<TaskTier>).transpose()?;
                let mode = params.mode.as_deref().map(str::parse::<TaskMode>).transpose()?;
                let status = params.status.as_deref().map(str::parse::<TaskStatus>).transpose()?;
                let store = IntentStore::open(root)?;
                let updated = store.update_task(UpdateTaskInput {
                    id: params.id,
                    title: params.title,
                    description: params.description,
                    tier,
                    mode,
                    status,
                    acceptance_criteria: params.acceptance_criteria,
                    owned_paths: params.owned_paths,
                    ..Default::default()
                })?;
                Ok(serde_json::to_string_pretty(&updated)?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }

    #[tool(
        name = "worktree_open",
        description = "Create an isolated Git worktree under .anvil/worktrees/<task_id> bound to a task and optional owned_paths allowlist."
    )]
    async fn worktree_open_tool(
        &self,
        Parameters(params): Parameters<WorktreeOpenParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let json = self
            .run_blocking(move |root| {
                let lease = worktree_open(
                    root,
                    &params.task_id,
                    params.branch.as_deref(),
                    params.owned_paths.unwrap_or_default(),
                    params.base_ref.as_deref(),
                )?;
                Ok(serde_json::to_string_pretty(&lease)?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }

    #[tool(
        name = "worktree_close",
        description = "Close and prune an anvil worktree and remove its path lease."
    )]
    async fn worktree_close_tool(
        &self,
        Parameters(params): Parameters<WorktreeCloseParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let json = self
            .run_blocking(move |root| {
                worktree_close(root, &params.task_id, params.delete_branch.unwrap_or(false))?;
                Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "closed": true,
                    "task_id": params.task_id,
                }))?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }

    #[tool(
        name = "verify_run",
        description = "Run cargo check, cargo clippy -- -D warnings, cargo test, and AST anti-tautology test lints; returns HEAD-stamped epistemic output (verified_facts, inferences, unverified_assumptions, blocker)."
    )]
    async fn verify_run_tool(
        &self,
        Parameters(params): Parameters<VerifyParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let json = self
            .run_blocking(move |root| {
                let report = verify_run(
                    root,
                    VerifyOptions {
                        task_id: params.task_id,
                        package: params.package,
                        base_ref: params.base_ref,
                        scan_all_tests: params.scan_all_tests.unwrap_or(false),
                    },
                )?;
                Ok(serde_json::to_string_pretty(&report)?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }

    #[tool(
        name = "finding_open",
        description = "Open an adversarial review finding in the SARIF-lite findings ledger."
    )]
    async fn finding_open_tool(
        &self,
        Parameters(params): Parameters<FindingOpenParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let json = self
            .run_blocking(move |root| {
                let severity: FindingSeverity = params.severity.parse()?;
                let finding = finding_open(
                    root,
                    OpenFindingInput {
                        task_id: params.task_id,
                        severity,
                        file: params.file,
                        line: params.line,
                        mechanism: params.mechanism,
                        repro_cmd: params.repro_cmd,
                        reviewer_model: params.reviewer_model,
                    },
                )?;
                Ok(serde_json::to_string_pretty(&finding)?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }

    #[tool(
        name = "finding_resolve",
        description = "Resolve (or mark wont_fix) an adversarial finding, stamping resolved_sha."
    )]
    async fn finding_resolve_tool(
        &self,
        Parameters(params): Parameters<FindingResolveParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let json = self
            .run_blocking(move |root| {
                let status = params
                    .status
                    .as_deref()
                    .map(str::parse::<FindingStatus>)
                    .transpose()?
                    .unwrap_or(FindingStatus::Resolved);
                let finding = finding_resolve(
                    root,
                    &params.id,
                    status,
                    params.resolved_sha,
                    params.resolution_note,
                )?;
                Ok(serde_json::to_string_pretty(&finding)?)
            })
            .await?;
        Ok(CallToolResult::success(vec![ContentBlock::text(json)]))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for AnvilMcpServer {
    fn get_info(&self) -> ServerConfig {
        let mode_note = if self.read_only {
            "read-only mode (mutating tools physically omitted)"
        } else {
            "read-write mode"
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions(format!(
                "Anvil local MCP server ({mode_note}) for workspace {}",
                self.workspace_root.display()
            ))
    }
}
