use std::path::PathBuf;
use std::sync::Arc;

use anvil_ctx::{PackOptions, ctx_fence, ctx_pack};
use anvil_git::{compute_lines_blake3, resolve_task_root, worktree_close, worktree_open};
use anvil_intent::{
    AttentionState, CreateLearningInput, CreateTaskInput, FindingCategory, FindingConfidence,
    FindingSeverity, FindingStatus, IntentStore, ListTasksFilter, OpenFindingInput,
    ReviewJobStatus, TaskMode, TaskStatus, TaskTier, UpdateTaskInput, route_task,
};
use anvil_review::{
    IngestReviewInput, ReviewPackOptions, apply_finding_patch, build_review_packet,
    compact_findings, doctor_check, finding_comment, finding_comment_list, finding_list,
    finding_open, finding_resolve, generate_insights, ingest_review_output,
    pr_bundle_with_walkthrough, task_close,
};
use anvil_verify::{VerifyOptions, verify_run, verify_status};
use rmcp::{
    ErrorData, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use serde::Serialize;

use crate::error::{McpServerError, Result as McpResult};
use crate::params::{
    CtxFenceParams, CtxPackParams, FindingApplyParams, FindingCommentListParams,
    FindingCommentParams, FindingCompactParams, FindingListParams, FindingOpenParams,
    FindingResolveParams, IntentClaimParams, IntentCloseParams, IntentCreateParams,
    IntentGetCardParams, IntentHandoffParams, IntentListParams, IntentUpdateParams,
    LearningAddParams, LearningListParams, LearningRemoveParams, PrBundleParams,
    ReviewIngestParams, ReviewInsightsParams, ReviewPackParams, ReviewStatusParams, VerifyParams,
    VerifyStatusParams, WorktreeCloseParams, WorktreeOpenParams,
};

/// Access profile governing which MCP tools are exposed to the connected agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpAccessMode {
    /// Strict read-only inspection; omits all mutating and review-writing tools.
    ReadOnly,
    /// Reviewer mode: read-only on repo/tasks/worktrees, plus review ledger recording tools.
    Reviewer,
    /// Full read-write control plane.
    ReadWrite,
}

/// Official `rmcp` MCP server exposing `anvil` tools with optional `--read-only` or `--reviewer` tool omission.
#[derive(Debug, Clone)]
pub struct AnvilMcpServer {
    workspace_root: Arc<PathBuf>,
    access_mode: McpAccessMode,
    tool_router: ToolRouter<Self>,
}

impl AnvilMcpServer {
    /// Creates an `AnvilMcpServer` bound to `workspace_root`; `read_only` physically omits mutating tools.
    pub fn new(workspace_root: impl Into<PathBuf>, read_only: bool) -> Self {
        let mode = if read_only {
            McpAccessMode::ReadOnly
        } else {
            McpAccessMode::ReadWrite
        };
        Self::with_mode(workspace_root, mode)
    }

    /// Creates an `AnvilMcpServer` configured with an explicit `McpAccessMode`.
    pub fn with_mode(workspace_root: impl Into<PathBuf>, access_mode: McpAccessMode) -> Self {
        let tool_router = match access_mode {
            McpAccessMode::ReadOnly => Self::read_only_router(),
            McpAccessMode::Reviewer => Self::read_only_router() + Self::reviewer_router(),
            McpAccessMode::ReadWrite => {
                Self::read_only_router() + Self::reviewer_router() + Self::mutating_router()
            }
        };
        Self {
            workspace_root: Arc::new(workspace_root.into()),
            access_mode,
            tool_router,
        }
    }

    pub fn is_read_only(&self) -> bool {
        self.access_mode == McpAccessMode::ReadOnly
    }

    pub fn access_mode(&self) -> McpAccessMode {
        self.access_mode
    }

    /// Runs the MCP server over stdio until the client disconnects.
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

    async fn run_text<F>(&self, f: F) -> std::result::Result<CallToolResult, ErrorData>
    where
        F: FnOnce(PathBuf) -> McpResult<String> + Send + 'static,
    {
        let root = (*self.workspace_root).clone();
        let text = tokio::task::spawn_blocking(move || f(root))
            .await
            .map_err(|e| ErrorData::from(McpServerError::Join(e)))?
            .map_err(ErrorData::from)?;
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
    }

    async fn run_json<T, F>(&self, f: F) -> std::result::Result<CallToolResult, ErrorData>
    where
        T: Serialize,
        F: FnOnce(PathBuf) -> McpResult<T> + Send + 'static,
    {
        self.run_text(move |root| Ok(serde_json::to_string_pretty(&f(root)?)?))
            .await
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
        self.run_json(move |root| {
            let status = params
                .status
                .as_deref()
                .map(str::parse::<TaskStatus>)
                .transpose()?;
            let tier = params
                .tier
                .as_deref()
                .map(str::parse::<TaskTier>)
                .transpose()?;
            let mode = params
                .mode
                .as_deref()
                .map(str::parse::<TaskMode>)
                .transpose()?;
            Ok(
                IntentStore::open_readonly(root)?.list_tasks(ListTasksFilter {
                    status,
                    tier,
                    mode,
                })?,
            )
        })
        .await
    }

    #[tool(
        name = "intent_get_card",
        description = "Return a compact YAML task card including computed ScaleRoute policy, worktree lease, and findings summary."
    )]
    async fn intent_get_card(
        &self,
        Parameters(params): Parameters<IntentGetCardParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_text(move |root| Ok(IntentStore::open_readonly(root)?.get_card_yaml(&params.id)?))
            .await
    }

    #[tool(
        name = "ctx_pack",
        description = "Pack scoped Rust files into a token-efficient XML bundle with Tree-sitter AST public signatures and full source only for targeted files."
    )]
    async fn ctx_pack_tool(
        &self,
        Parameters(params): Parameters<CtxPackParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_text(move |root| {
            Ok(ctx_pack(
                root,
                PackOptions {
                    scope_paths: params.scope_paths.unwrap_or_default(),
                    target_files: params.target_files.unwrap_or_default(),
                    include_private: params.include_private.unwrap_or(false),
                    max_bytes: params.max_bytes,
                },
            )?
            .xml)
        })
        .await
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
        Ok(CallToolResult::success(vec![ContentBlock::text(
            fenced.xml,
        )]))
    }

    #[tool(
        name = "verify_status",
        description = "Inspect whether the latest HEAD-stamped verification report is still clean or invalidated by edits or HEAD changes."
    )]
    async fn verify_status_tool(
        &self,
        Parameters(params): Parameters<VerifyStatusParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| Ok(verify_status(root, params.task_id.as_deref())?))
            .await
    }

    #[tool(
        name = "finding_list",
        description = "List SARIF-lite adversarial review findings from .anvil/state.db."
    )]
    async fn finding_list_tool(
        &self,
        Parameters(params): Parameters<FindingListParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(finding_list(
                root,
                params.task_id.as_deref(),
                params.open_only.unwrap_or(false),
            )?)
        })
        .await
    }

    #[tool(
        name = "pr_bundle",
        description = "Build a transcript-free 3-section (Outcome, Verification, Risk) PR bundle from the Intent card, git diff <base>...HEAD, and HEAD-stamped verification report."
    )]
    async fn pr_bundle_tool(
        &self,
        Parameters(params): Parameters<PrBundleParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(pr_bundle_with_walkthrough(
                root,
                params.task_id.as_deref(),
                params.base_ref.as_deref(),
                params.with_walkthrough.unwrap_or(false),
            )?)
        })
        .await
    }

    #[tool(
        name = "doctor_check",
        description = "Audit repository hygiene: AGENTS.md limits, CLAUDE.md symlink, flat .agents/rules/*.md triggers, skills, mcp_config.json, and absence of deprecated workflows or rotting plans."
    )]
    async fn doctor_check_tool(&self) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| Ok(doctor_check(root)?)).await
    }

    #[tool(
        name = "review_pack",
        description = "Assemble a CodeRabbit-style AST-enriched review packet (git diff, enclosing AST, blast radius, verify status, REVIEW.md guidelines, and learnings)."
    )]
    async fn review_pack_tool(
        &self,
        Parameters(params): Parameters<ReviewPackParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(build_review_packet(
                root,
                ReviewPackOptions {
                    task_id: params.task_id,
                    commit_sha: params.commit_sha,
                    base_ref: params.base_ref,
                    review_type: params.review_type,
                    include_workdir: params.include_workdir.unwrap_or(false),
                    max_bytes: params.max_bytes,
                },
            )?)
        })
        .await
    }

    #[tool(
        name = "review_status",
        description = "List queued and completed code review jobs from .anvil/state.db."
    )]
    async fn review_status_tool(
        &self,
        Parameters(params): Parameters<ReviewStatusParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            let status = params
                .status
                .as_deref()
                .map(str::parse::<ReviewJobStatus>)
                .transpose()?;
            Ok(IntentStore::open_readonly(root)?
                .list_review_jobs(params.task_id.as_deref(), status)?)
        })
        .await
    }

    #[tool(
        name = "finding_comment_list",
        description = "List chronological discussion/rebuttal comments attached to a finding."
    )]
    async fn finding_comment_list_tool(
        &self,
        Parameters(params): Parameters<FindingCommentListParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| Ok(finding_comment_list(root, &params.finding_id)?))
            .await
    }

    #[tool(
        name = "learning_list",
        description = "List reviewer learning rules (false-positive suppressions and repo conventions) from .anvil/state.db."
    )]
    async fn learning_list_tool(
        &self,
        Parameters(params): Parameters<LearningListParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(IntentStore::open_readonly(root)?
                .list_learnings(params.active_only.unwrap_or(true))?)
        })
        .await
    }

    #[tool(
        name = "review_insights",
        description = "Mine .anvil/state.db findings, rebuttals, and review history for hotspot files and candidate learnings."
    )]
    async fn review_insights_tool(
        &self,
        Parameters(params): Parameters<ReviewInsightsParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(generate_insights(
                root,
                params.min_occurrences.unwrap_or(1),
            )?)
        })
        .await
    }
}

#[tool_router(router = reviewer_router)]
impl AnvilMcpServer {
    #[tool(
        name = "finding_open",
        description = "Open an adversarial review finding in the SARIF-lite findings ledger with optional line_end, category, confidence, and suggested_patch."
    )]
    async fn finding_open_tool(
        &self,
        Parameters(params): Parameters<FindingOpenParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            let severity: FindingSeverity = params.severity.parse()?;
            let category = params
                .category
                .as_deref()
                .map(str::parse::<FindingCategory>)
                .transpose()?;
            let confidence = params
                .confidence
                .as_deref()
                .map(str::parse::<FindingConfidence>)
                .transpose()?;
            let target_root = resolve_task_root(&root, params.task_id.as_deref());
            let hunk_hash = match params.line {
                Some(l) if l > 0 => {
                    compute_lines_blake3(&target_root, &params.file, l, params.line_end)
                        .ok()
                        .flatten()
                }
                _ => None,
            };
            Ok(finding_open(
                root,
                OpenFindingInput {
                    task_id: params.task_id,
                    severity,
                    file: params.file,
                    line: params.line,
                    line_end: params.line_end,
                    category,
                    confidence,
                    mechanism: params.mechanism,
                    repro_cmd: params.repro_cmd,
                    reviewer_model: params.reviewer_model,
                    hunk_hash,
                    suggested_patch: params.suggested_patch,
                    commit_sha: params.commit_sha,
                    review_job_id: params.review_job_id,
                },
            )?)
        })
        .await
    }

    #[tool(
        name = "finding_comment",
        description = "Attach a discussion or false-positive rebuttal comment to an adversarial finding."
    )]
    async fn finding_comment_tool(
        &self,
        Parameters(params): Parameters<FindingCommentParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(finding_comment(
                root,
                &params.finding_id,
                &params.author,
                &params.body,
            )?)
        })
        .await
    }

    #[tool(
        name = "review_ingest",
        description = "Synthesize single or multi-model panel review JSON outputs, deduplicate overlapping findings, suppress learnings, and store walkthrough + findings."
    )]
    async fn review_ingest_tool(
        &self,
        Parameters(params): Parameters<ReviewIngestParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(ingest_review_output(
                root,
                IngestReviewInput {
                    job_id: params.job_id,
                    task_id: params.task_id,
                    commit_sha: params.commit_sha,
                    base_ref: params.base_ref,
                    review_type: params.review_type,
                    agent_backend: params.agent_backend,
                    prompt_hash: params.prompt_hash,
                    duration_ms: None,
                    panel_outputs: params.panel_outputs,
                },
            )?)
        })
        .await
    }

    #[tool(
        name = "learning_add",
        description = "Persist a reviewer learning rule to suppress recurring false positives or encode codebase conventions."
    )]
    async fn learning_add_tool(
        &self,
        Parameters(params): Parameters<LearningAddParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(IntentStore::open(root)?.add_learning(CreateLearningInput {
                path_glob: params.path_glob,
                pattern: params.pattern,
                rationale: params.rationale,
                source_finding_id: params.source_finding_id,
            })?)
        })
        .await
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
        self.run_json(move |root| {
            let tier = params
                .tier
                .as_deref()
                .map(str::parse::<TaskTier>)
                .transpose()?;
            let mode = params
                .mode
                .as_deref()
                .map(str::parse::<TaskMode>)
                .transpose()?;
            let task = IntentStore::open(root)?.create_task(CreateTaskInput {
                id: params.id,
                title: params.title,
                description: params.description.unwrap_or_default(),
                tier,
                mode,
                acceptance_criteria: params.acceptance_criteria.unwrap_or_default(),
                owned_paths: params.owned_paths.unwrap_or_default(),
            })?;
            let scale_route = route_task(task.tier, task.mode);
            Ok(serde_json::json!({ "task": task, "scale_route": scale_route }))
        })
        .await
    }

    #[tool(
        name = "intent_update",
        description = "Update task status, mode, tier, acceptance criteria, or owned_paths in .anvil/state.db."
    )]
    async fn intent_update(
        &self,
        Parameters(params): Parameters<IntentUpdateParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            let tier = params
                .tier
                .as_deref()
                .map(str::parse::<TaskTier>)
                .transpose()?;
            let mode = params
                .mode
                .as_deref()
                .map(str::parse::<TaskMode>)
                .transpose()?;
            let status = params
                .status
                .as_deref()
                .map(str::parse::<TaskStatus>)
                .transpose()?;
            Ok(IntentStore::open(root)?.update_task(UpdateTaskInput {
                id: params.id,
                expected_revision: params.expected_revision,
                title: params.title,
                description: params.description,
                tier,
                mode,
                status,
                acceptance_criteria: params.acceptance_criteria,
                owned_paths: params.owned_paths,
                ..Default::default()
            })?)
        })
        .await
    }

    #[tool(
        name = "intent_claim",
        description = "Acquire or renew a timed claim lease on a task to coordinate multi-agent execution."
    )]
    async fn intent_claim_tool(
        &self,
        Parameters(params): Parameters<IntentClaimParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(IntentStore::open(root)?.claim_task(
                &params.id,
                &params.actor,
                params.ttl_secs.unwrap_or(1800),
                params.if_unowned.unwrap_or(false),
                params.force.unwrap_or(false),
            )?)
        })
        .await
    }

    #[tool(
        name = "intent_handoff",
        description = "Release a task claim and leave a structured handoff note and attention flag."
    )]
    async fn intent_handoff_tool(
        &self,
        Parameters(params): Parameters<IntentHandoffParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            let attention = params
                .attention
                .as_deref()
                .map(str::parse::<AttentionState>)
                .transpose()?
                .unwrap_or(AttentionState::NeedsHuman);
            Ok(IntentStore::open(root)?.handoff_task(
                &params.id,
                &params.note,
                attention,
                params.attention_msg,
            )?)
        })
        .await
    }

    #[tool(
        name = "intent_close",
        description = "Close a task with verification evidence; requires clean HEAD verification and zero open findings unless forced."
    )]
    async fn intent_close_tool(
        &self,
        Parameters(params): Parameters<IntentCloseParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(task_close(
                root,
                &params.id,
                &params.evidence,
                params.force.unwrap_or(false),
            )?)
        })
        .await
    }

    #[tool(
        name = "worktree_open",
        description = "Create an isolated Git worktree under .anvil/worktrees/<task_id> bound to a task and optional owned_paths allowlist."
    )]
    async fn worktree_open_tool(
        &self,
        Parameters(params): Parameters<WorktreeOpenParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(worktree_open(
                root,
                &params.task_id,
                params.branch.as_deref(),
                params.owned_paths.unwrap_or_default(),
                params.base_ref.as_deref(),
            )?)
        })
        .await
    }

    #[tool(
        name = "worktree_close",
        description = "Close and prune an anvil worktree and remove its path lease."
    )]
    async fn worktree_close_tool(
        &self,
        Parameters(params): Parameters<WorktreeCloseParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            worktree_close(root, &params.task_id, params.delete_branch.unwrap_or(false))?;
            Ok(serde_json::json!({ "closed": true, "task_id": params.task_id }))
        })
        .await
    }

    #[tool(
        name = "verify_run",
        description = "Run HEAD-stamped verification across Rust (cargo check/clippy/test + AST anti-tautology), Python (uv ruff format, ty check, ruff check, pytest/unittest), or TypeScript (bun fmt, bun check, bun lint, bun test); returns epistemic output (verified_facts, inferences, unverified_assumptions, blocker)."
    )]
    async fn verify_run_tool(
        &self,
        Parameters(params): Parameters<VerifyParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(verify_run(
                root,
                VerifyOptions {
                    task_id: params.task_id,
                    package: params.package,
                    lang: params.lang,
                    base_ref: params.base_ref,
                    scan_all_tests: params.scan_all_tests.unwrap_or(false),
                },
            )?)
        })
        .await
    }

    #[tool(
        name = "finding_resolve",
        description = "Resolve (or mark wont_fix) an adversarial finding, stamping resolved_sha."
    )]
    async fn finding_resolve_tool(
        &self,
        Parameters(params): Parameters<FindingResolveParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            let status = params
                .status
                .as_deref()
                .map(str::parse::<FindingStatus>)
                .transpose()?
                .unwrap_or(FindingStatus::Resolved);
            Ok(finding_resolve(
                root,
                &params.id,
                status,
                params.resolved_sha,
                params.resolution_note,
            )?)
        })
        .await
    }

    #[tool(
        name = "finding_compact",
        description = "Verify open findings against current HEAD/worktree, consolidate duplicates, resolve applied patches, and re-anchor shifted line numbers."
    )]
    async fn finding_compact_tool(
        &self,
        Parameters(params): Parameters<FindingCompactParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(compact_findings(
                root,
                params.task_id.as_deref(),
                params.dry_run.unwrap_or(false),
            )?)
        })
        .await
    }

    #[tool(
        name = "finding_apply",
        description = "Apply a finding's suggested_patch inside the task's owned_paths lease and resolve the finding."
    )]
    async fn finding_apply_tool(
        &self,
        Parameters(params): Parameters<FindingApplyParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| {
            Ok(apply_finding_patch(
                root,
                &params.finding_id,
                params.resolve_after.unwrap_or(true),
            )?)
        })
        .await
    }

    #[tool(
        name = "learning_remove",
        description = "Deactivate a reviewer learning rule by ID."
    )]
    async fn learning_remove_tool(
        &self,
        Parameters(params): Parameters<LearningRemoveParams>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        self.run_json(move |root| Ok(IntentStore::open(root)?.deactivate_learning(&params.id)?))
            .await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for AnvilMcpServer {
    fn get_info(&self) -> ServerConfig {
        let mode_note = match self.access_mode {
            McpAccessMode::ReadOnly => "read-only mode (mutating tools physically omitted)",
            McpAccessMode::Reviewer => "reviewer mode (repo read-only + review ledger tools)",
            McpAccessMode::ReadWrite => "read-write mode",
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            format!(
                "Anvil local MCP server ({mode_note}) for workspace {}",
                self.workspace_root.display()
            ),
        )
    }
}
