use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;

use anvil_ctx::{PackOptions, ctx_fence, ctx_pack};
use anvil_git::{worktree_close, worktree_open};
use anvil_intent::{
    AttentionState, CreateLearningInput, CreateTaskInput, FindingSeverity, FindingStatus,
    IntentStore, ListTasksFilter, OpenFindingInput, UpdateTaskInput, VerifyProfile,
    merge_feature_paths,
};
use anvil_review::{
    DoctorOptions, FindingFilter, IngestReviewInput, ReviewPackOptions, apply_finding_patch,
    build_review_packet, compact_findings, doctor_check_with_options, filter_and_sort_findings,
    finding_comment, finding_comment_list, finding_list, finding_open, finding_resolve,
    format_findings_markdown, format_findings_text, generate_insights, ingest_review_output,
    pr_bundle_with_walkthrough, task_close,
};
use anvil_verify::{VerifyOptions, verify_run, verify_status};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::error::Result;
use crate::params::{
    CtxFenceParams, CtxPackParams, DoctorCheckParams, FieldDef, FieldKind, FindingApplyParams,
    FindingCommentListParams, FindingCommentParams, FindingCompactParams, FindingListParams,
    FindingOpenParams, FindingResolveParams, IntentClaimParams, IntentCloseParams,
    IntentCreateParams, IntentGetCardParams, IntentHandoffParams, IntentListParams,
    IntentUpdateParams, LearningAddParams, LearningListParams, LearningRemoveParams,
    PrBundleParams, ReviewIngestParams, ReviewInsightsParams, ReviewPackParams, ReviewStatusParams,
    VerifyParams, VerifyStatusParams, WorktreeCloseParams, WorktreeOpenParams, build_input_schema,
    field,
};

const PROTOCOL_VERSION: &str = "2025-11-25";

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

impl McpAccessMode {
    fn allows(self, required: Self) -> bool {
        match self {
            Self::ReadOnly => required == Self::ReadOnly,
            Self::Reviewer => matches!(required, Self::ReadOnly | Self::Reviewer),
            Self::ReadWrite => true,
        }
    }
}

struct ToolDef {
    name: &'static str,
    min_mode: McpAccessMode,
    description: &'static str,
    fields: &'static [FieldDef],
}

const TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "intent_list",
        min_mode: McpAccessMode::ReadOnly,
        description: "List tasks from the local anvil IntentStore (.anvil/state.db) with optional status, tier, or mode filters.",
        fields: &[
            field(
                "status",
                FieldKind::Str,
                false,
                "Optional status filter: open, in_progress, blocked, in_review, done, cancelled.",
            ),
            field(
                "tier",
                FieldKind::Str,
                false,
                "Optional tier filter: quick, standard, arch.",
            ),
            field(
                "mode",
                FieldKind::Str,
                false,
                "Optional mode filter: read_only, implement.",
            ),
        ],
    },
    ToolDef {
        name: "intent_get_card",
        min_mode: McpAccessMode::ReadOnly,
        description: "Return a compact YAML task card including computed ScaleRoute policy, worktree lease, and findings summary.",
        fields: &[field("id", FieldKind::Str, true, "Task ID (e.g. ANV-1).")],
    },
    ToolDef {
        name: "ctx_pack",
        min_mode: McpAccessMode::ReadOnly,
        description: "Pack scoped Rust files into a token-efficient XML bundle with Tree-sitter AST public signatures and full source only for targeted files.",
        fields: &[
            field(
                "scope_paths",
                FieldKind::StrList,
                false,
                "Scoped subdirectories or globs relative to workspace root.",
            ),
            field(
                "target_files",
                FieldKind::StrList,
                false,
                "Targeted files whose full source should be included alongside the AST symbol map.",
            ),
            field(
                "include_private",
                FieldKind::Bool,
                false,
                "Include non-pub items in the symbol map (default false).",
            ),
            field(
                "max_bytes",
                FieldKind::Int,
                false,
                "Optional byte budget cap on packed XML.",
            ),
            field(
                "feature",
                FieldKind::Str,
                false,
                "Optional Feature Map key in anvil.json (`features.<name>`) to scope files and include FeatureContext metadata.",
            ),
        ],
    },
    ToolDef {
        name: "ctx_fence",
        min_mode: McpAccessMode::ReadOnly,
        description: "Wrap untrusted external logs, issues, or pasted snippets inside an XML-escaped <quoted_data> block.",
        fields: &[
            field(
                "source",
                FieldKind::Str,
                true,
                "Origin label (e.g. github_issue, ci_log, user_paste).",
            ),
            field(
                "label",
                FieldKind::Str,
                false,
                "Optional item label or identifier.",
            ),
            field(
                "text",
                FieldKind::Str,
                true,
                "Untrusted raw text to wrap in `<quoted_data>`.",
            ),
        ],
    },
    ToolDef {
        name: "verify_status",
        min_mode: McpAccessMode::ReadOnly,
        description: "Inspect whether the latest HEAD-stamped verification report is still clean or invalidated by edits or HEAD changes.",
        fields: &[field("task_id", FieldKind::Str, false, "")],
    },
    ToolDef {
        name: "finding_list",
        min_mode: McpAccessMode::ReadOnly,
        description: "List SARIF-lite adversarial review findings from .anvil/state.db with optional filtering and formatting.",
        fields: &[
            field("task_id", FieldKind::Str, false, ""),
            field("open_only", FieldKind::Bool, false, ""),
            field(
                "status",
                FieldKind::Str,
                false,
                "Optional status filter: open, resolved, wont_fix.",
            ),
            field(
                "min_severity",
                FieldKind::Str,
                false,
                "Optional minimum severity: info, low, medium, high, critical.",
            ),
            field(
                "review_job_id",
                FieldKind::Str,
                false,
                "Optional parent review job ID filter (e.g. REV-1).",
            ),
            field(
                "format",
                FieldKind::Str,
                false,
                "Output format: json (default), markdown, or text.",
            ),
        ],
    },
    ToolDef {
        name: "pr_bundle",
        min_mode: McpAccessMode::ReadOnly,
        description: "Build a transcript-free 3-section (Outcome, Verification, Risk) PR bundle from the Intent card, git diff <base>...HEAD, and HEAD-stamped verification report.",
        fields: &[
            field("task_id", FieldKind::Str, false, ""),
            field("base_ref", FieldKind::Str, false, ""),
            field("with_walkthrough", FieldKind::Bool, false, ""),
        ],
    },
    ToolDef {
        name: "doctor_check",
        min_mode: McpAccessMode::ReadOnly,
        description: "Audit repository hygiene: AGENTS.md limits, CLAUDE.md symlink, flat .agents/rules/*.md triggers, skills, mcp_config.json, anvil.json policy/feature maps, and optional deep --garden audit.",
        fields: &[field(
            "garden",
            FieldKind::Bool,
            false,
            "Run deep codebase gardening audit (full policy scan, feature coverage, unwired verify_steps, stale worktrees).",
        )],
    },
    ToolDef {
        name: "review_pack",
        min_mode: McpAccessMode::ReadOnly,
        description: "Assemble a CodeRabbit-style AST-enriched review packet (git diff, enclosing AST, blast radius, verify status, REVIEW.md guidelines, and learnings).",
        fields: &[
            field("task_id", FieldKind::Str, false, ""),
            field("commit_sha", FieldKind::Str, false, ""),
            field("base_ref", FieldKind::Str, false, ""),
            field(
                "review_type",
                FieldKind::Str,
                false,
                "Review type or lens: standard, security, design, tests, duplication, complexity, exhaustive, panel, or custom type.",
            ),
            field("include_workdir", FieldKind::Bool, false, ""),
            field("max_bytes", FieldKind::Int, false, ""),
        ],
    },
    ToolDef {
        name: "review_status",
        min_mode: McpAccessMode::ReadOnly,
        description: "List queued and completed code review jobs from .anvil/state.db.",
        fields: &[
            field("task_id", FieldKind::Str, false, ""),
            field(
                "status",
                FieldKind::Str,
                false,
                "Filter by status: pending, running, completed, failed, superseded.",
            ),
        ],
    },
    ToolDef {
        name: "finding_comment_list",
        min_mode: McpAccessMode::ReadOnly,
        description: "List chronological discussion/rebuttal comments attached to a finding.",
        fields: &[field("finding_id", FieldKind::Str, true, "")],
    },
    ToolDef {
        name: "learning_list",
        min_mode: McpAccessMode::ReadOnly,
        description: "List reviewer learning rules (false-positive suppressions and repo conventions) from .anvil/state.db.",
        fields: &[field("active_only", FieldKind::Bool, false, "")],
    },
    ToolDef {
        name: "review_insights",
        min_mode: McpAccessMode::ReadOnly,
        description: "Mine .anvil/state.db findings, rebuttals, and review history for hotspot files and candidate learnings.",
        fields: &[field("min_occurrences", FieldKind::Int, false, "")],
    },
    ToolDef {
        name: "finding_open",
        min_mode: McpAccessMode::Reviewer,
        description: "Open an adversarial review finding in the SARIF-lite findings ledger with optional line_end, category, confidence, and suggested_patch.",
        fields: &[
            field("task_id", FieldKind::Str, false, ""),
            field(
                "severity",
                FieldKind::Str,
                true,
                "Severity: critical, high, medium, low, info.",
            ),
            field(
                "title",
                FieldKind::Str,
                false,
                "Optional short plain-English headline (<= 80 chars).",
            ),
            field(
                "guideline_ref",
                FieldKind::Str,
                false,
                "Optional REVIEW.md rule, anvil.json rule, acceptance criterion, or lens enforced.",
            ),
            field(
                "file",
                FieldKind::Str,
                true,
                "Relative file path where the issue exists.",
            ),
            field(
                "line",
                FieldKind::Int,
                false,
                "Optional 1-based start line number.",
            ),
            field(
                "line_end",
                FieldKind::Int,
                false,
                "Optional 1-based inclusive end line number.",
            ),
            field(
                "category",
                FieldKind::Str,
                false,
                "Category: bug, security, concurrency, error_handling, performance, test_gap, design, nitpick.",
            ),
            field(
                "confidence",
                FieldKind::Str,
                false,
                "Confidence: high, medium, low.",
            ),
            field(
                "mechanism",
                FieldKind::Str,
                true,
                "Failure mechanism / bug description.",
            ),
            field(
                "repro_cmd",
                FieldKind::Str,
                false,
                "Optional deterministic reproduction command.",
            ),
            field(
                "suggested_patch",
                FieldKind::Str,
                false,
                "Optional replacement snippet for line..=line_end.",
            ),
            field(
                "commit_sha",
                FieldKind::Str,
                false,
                "Optional commit SHA reviewed.",
            ),
            field(
                "review_job_id",
                FieldKind::Str,
                false,
                "Optional parent review job ID.",
            ),
            field(
                "reviewer_model",
                FieldKind::Str,
                false,
                "Reviewer model family that identified the issue (e.g. claude, gemini, gpt-oss).",
            ),
        ],
    },
    ToolDef {
        name: "finding_comment",
        min_mode: McpAccessMode::Reviewer,
        description: "Attach a discussion or false-positive rebuttal comment to an adversarial finding.",
        fields: &[
            field("finding_id", FieldKind::Str, true, ""),
            field(
                "author",
                FieldKind::Str,
                true,
                "Author label (e.g. reviewer, developer, agent).",
            ),
            field("body", FieldKind::Str, true, ""),
        ],
    },
    ToolDef {
        name: "review_ingest",
        min_mode: McpAccessMode::Reviewer,
        description: "Synthesize single or multi-model panel review JSON outputs, deduplicate overlapping findings, suppress learnings, and store walkthrough + findings.",
        fields: &[
            field("job_id", FieldKind::Str, false, ""),
            field("task_id", FieldKind::Str, false, ""),
            field("commit_sha", FieldKind::Str, false, ""),
            field("base_ref", FieldKind::Str, false, ""),
            field("review_type", FieldKind::Str, false, ""),
            field("agent_backend", FieldKind::Str, false, ""),
            field("prompt_hash", FieldKind::Str, false, ""),
            field(
                "panel_outputs",
                FieldKind::StrList,
                true,
                "One or more JSON payloads emitted by single or panel reviewers.",
            ),
        ],
    },
    ToolDef {
        name: "learning_add",
        min_mode: McpAccessMode::Reviewer,
        description: "Persist a reviewer learning rule to suppress recurring false positives or encode codebase conventions.",
        fields: &[
            field(
                "path_glob",
                FieldKind::Str,
                true,
                "Glob pattern targeting files (e.g. `crates/anvil-cli/**`).",
            ),
            field(
                "pattern",
                FieldKind::Str,
                true,
                "Substring or mechanism pattern to match/suppress.",
            ),
            field("rationale", FieldKind::Str, true, ""),
            field("source_finding_id", FieldKind::Str, false, ""),
        ],
    },
    ToolDef {
        name: "intent_create",
        min_mode: McpAccessMode::ReadWrite,
        description: "Create a new task in .anvil/state.db and .anvil/events.jsonl with Task-Scale Router policy.",
        fields: &[
            field("id", FieldKind::Str, false, "Optional custom slug ID."),
            field("title", FieldKind::Str, true, "Concise task title."),
            field(
                "description",
                FieldKind::Str,
                false,
                "Task description and scope.",
            ),
            field(
                "tier",
                FieldKind::Str,
                false,
                "Task scale tier: quick, standard, or arch (auto-routed if omitted).",
            ),
            field(
                "mode",
                FieldKind::Str,
                false,
                "Execution mode: read_only or implement (defaults to implement).",
            ),
            field(
                "acceptance_criteria",
                FieldKind::StrList,
                false,
                "Measurable acceptance criteria.",
            ),
            field(
                "owned_paths",
                FieldKind::StrList,
                false,
                "Optional owned path globs for parallel isolation.",
            ),
        ],
    },
    ToolDef {
        name: "intent_update",
        min_mode: McpAccessMode::ReadWrite,
        description: "Update task status, mode, tier, acceptance criteria, or owned_paths in .anvil/state.db.",
        fields: &[
            field("id", FieldKind::Str, true, "Task ID to update."),
            field(
                "expected_revision",
                FieldKind::Int,
                false,
                "Optional optimistic concurrency revision check.",
            ),
            field("title", FieldKind::Str, false, ""),
            field("description", FieldKind::Str, false, ""),
            field("tier", FieldKind::Str, false, ""),
            field("mode", FieldKind::Str, false, ""),
            field("status", FieldKind::Str, false, ""),
            field("acceptance_criteria", FieldKind::StrList, false, ""),
            field("owned_paths", FieldKind::StrList, false, ""),
        ],
    },
    ToolDef {
        name: "intent_claim",
        min_mode: McpAccessMode::ReadWrite,
        description: "Acquire or renew a timed claim lease on a task to coordinate multi-agent execution.",
        fields: &[
            field("id", FieldKind::Str, true, ""),
            field(
                "actor",
                FieldKind::Str,
                true,
                "Worker or agent claiming the task.",
            ),
            field(
                "ttl_secs",
                FieldKind::Int,
                false,
                "Lease duration in seconds (default 1800).",
            ),
            field("if_unowned", FieldKind::Bool, false, ""),
            field("force", FieldKind::Bool, false, ""),
        ],
    },
    ToolDef {
        name: "intent_handoff",
        min_mode: McpAccessMode::ReadWrite,
        description: "Release a task claim and leave a structured handoff note and attention flag.",
        fields: &[
            field("id", FieldKind::Str, true, ""),
            field(
                "note",
                FieldKind::Str,
                true,
                "Structured summary for the next human or agent.",
            ),
            field(
                "attention",
                FieldKind::Str,
                false,
                "Attention state: needs_human (default), needs_agent, or none.",
            ),
            field("attention_msg", FieldKind::Str, false, ""),
        ],
    },
    ToolDef {
        name: "intent_close",
        min_mode: McpAccessMode::ReadWrite,
        description: "Close a task with verification evidence; requires clean HEAD verification and zero open findings unless forced.",
        fields: &[
            field("id", FieldKind::Str, true, ""),
            field(
                "evidence",
                FieldKind::Str,
                true,
                "Verification proof summary.",
            ),
            field("force", FieldKind::Bool, false, ""),
        ],
    },
    ToolDef {
        name: "worktree_open",
        min_mode: McpAccessMode::ReadWrite,
        description: "Create an isolated Git worktree under .anvil/worktrees/<task_id> bound to a task and optional owned_paths allowlist.",
        fields: &[
            field(
                "task_id",
                FieldKind::Str,
                true,
                "Task ID to bind this isolated Git worktree to.",
            ),
            field(
                "branch",
                FieldKind::Str,
                false,
                "Optional branch name (defaults to `anvil/<task_id>`).",
            ),
            field(
                "owned_paths",
                FieldKind::StrList,
                false,
                "Optional owned path globs restricting edits in this worktree.",
            ),
            field(
                "base_ref",
                FieldKind::Str,
                false,
                "Optional base Git ref (defaults to HEAD).",
            ),
            field(
                "feature",
                FieldKind::Str,
                false,
                "Optional Feature Map key in anvil.json (`features.<name>`) whose paths are merged into owned_paths.",
            ),
        ],
    },
    ToolDef {
        name: "worktree_close",
        min_mode: McpAccessMode::ReadWrite,
        description: "Close and prune an anvil worktree and remove its path lease.",
        fields: &[
            field("task_id", FieldKind::Str, true, ""),
            field("delete_branch", FieldKind::Bool, false, ""),
        ],
    },
    ToolDef {
        name: "verify_run",
        min_mode: McpAccessMode::ReadWrite,
        description: "Run HEAD-stamped verification across Rust (cargo check/clippy/test + AST anti-tautology), Python (uv ruff format, ty check, ruff check, pytest/unittest), or TypeScript (bun fmt, bun check, bun lint, bun test); returns epistemic output (verified_facts, inferences, unverified_assumptions, blocker).",
        fields: &[
            field(
                "task_id",
                FieldKind::Str,
                false,
                "Optional task ID (verifies the task's worktree if open and records per-task stats).",
            ),
            field(
                "package",
                FieldKind::Str,
                false,
                "Optional Cargo package scope (`-p <package>`).",
            ),
            field(
                "lang",
                FieldKind::Str,
                false,
                "Optional toolchain language override (`rust`, `python`, `typescript`); auto-detected if omitted.",
            ),
            field(
                "base_ref",
                FieldKind::Str,
                false,
                "Base ref for AST anti-tautology diff scanning.",
            ),
            field(
                "profile",
                FieldKind::Str,
                false,
                "Verification tier profile (`quick`, `standard`, `release`; default `standard`).",
            ),
            field(
                "update_baselines",
                FieldKind::Bool,
                false,
                "Persist benchmark measurements as updated baselines in `.anvil/verify/benchmarks.json`.",
            ),
            field(
                "scan_all_tests",
                FieldKind::Bool,
                false,
                "Scan all tests in the repository instead of only diff-modified tests.",
            ),
            field(
                "scan_all_policy",
                FieldKind::Bool,
                false,
                "Scan all tracked files against anvil.json structural/comment rules instead of only diff-modified files.",
            ),
        ],
    },
    ToolDef {
        name: "finding_resolve",
        min_mode: McpAccessMode::ReadWrite,
        description: "Resolve (or mark wont_fix) an adversarial finding, stamping resolved_sha.",
        fields: &[
            field("id", FieldKind::Str, true, ""),
            field(
                "status",
                FieldKind::Str,
                false,
                "Resolution status: resolved (default) or wont_fix.",
            ),
            field(
                "resolved_sha",
                FieldKind::Str,
                false,
                "Commit SHA resolving the finding (defaults to current HEAD).",
            ),
            field("resolution_note", FieldKind::Str, false, ""),
        ],
    },
    ToolDef {
        name: "finding_compact",
        min_mode: McpAccessMode::ReadWrite,
        description: "Verify open findings against current HEAD/worktree, consolidate duplicates, resolve applied patches, and re-anchor shifted line numbers.",
        fields: &[
            field("task_id", FieldKind::Str, false, ""),
            field("dry_run", FieldKind::Bool, false, ""),
        ],
    },
    ToolDef {
        name: "finding_apply",
        min_mode: McpAccessMode::ReadWrite,
        description: "Apply a finding's suggested_patch inside the task's owned_paths lease and resolve the finding.",
        fields: &[
            field("finding_id", FieldKind::Str, true, ""),
            field(
                "resolve_after",
                FieldKind::Bool,
                false,
                "Resolve the finding immediately after applying its suggested_patch (default true).",
            ),
        ],
    },
    ToolDef {
        name: "learning_remove",
        min_mode: McpAccessMode::ReadWrite,
        description: "Deactivate a reviewer learning rule by ID.",
        fields: &[field("id", FieldKind::Str, true, "")],
    },
];

/// Synchronous stdio JSON-RPC 2.0 MCP server exposing `anvil` tools with access-mode filtering.
#[derive(Debug, Clone)]
pub struct AnvilMcpServer {
    workspace_root: PathBuf,
    access_mode: McpAccessMode,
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
        Self {
            workspace_root: workspace_root.into(),
            access_mode,
        }
    }

    pub fn is_read_only(&self) -> bool {
        self.access_mode == McpAccessMode::ReadOnly
    }

    pub fn access_mode(&self) -> McpAccessMode {
        self.access_mode
    }

    /// Runs the MCP server synchronously over standard I/O until EOF.
    pub fn serve_stdio(&self) -> Result<()> {
        let stdin = io::stdin();
        let stdout = io::stdout();
        self.serve_io(BufReader::new(stdin.lock()), BufWriter::new(stdout.lock()))
    }

    /// Reads line-delimited JSON-RPC 2.0 frames from `reader` and writes responses to `writer`.
    pub fn serve_io<R: BufRead, W: Write>(&self, mut reader: R, mut writer: W) -> Result<()> {
        loop {
            let resp = match read_rpc_frame(&mut reader, MAX_RPC_FRAME_BYTES)? {
                FrameRead::Eof => break,
                FrameRead::TooLarge => Some(rpc_error(
                    Value::Null,
                    -32700,
                    format!("JSON-RPC frame exceeds {MAX_RPC_FRAME_BYTES} byte limit"),
                )),
                FrameRead::Line(line) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    self.handle_json_line(trimmed)
                }
            };
            if let Some(resp) = resp {
                serde_json::to_writer(&mut writer, &resp)?;
                writer.write_all(b"\n")?;
                writer.flush()?;
            }
        }
        Ok(())
    }

    /// Processes a single JSON-RPC 2.0 request line, returning `None` for notifications.
    pub fn handle_json_line(&self, line: &str) -> Option<Value> {
        let req: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => return Some(rpc_error(Value::Null, -32700, format!("parse error: {e}"))),
        };
        self.handle_request(req)
    }

    /// Processes a single parsed JSON-RPC 2.0 request value.
    pub fn handle_request(&self, req: Value) -> Option<Value> {
        let id = req.get("id").cloned();
        let Some(method) = req.get("method").and_then(Value::as_str) else {
            return id.map(|req_id| rpc_error(req_id, -32600, "missing JSON-RPC method"));
        };
        // JSON-RPC notifications omit `id` and expect no reply.
        let req_id = id?;

        if req.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(rpc_error(req_id, -32600, "unsupported jsonrpc version"));
        }

        let params = req.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => Some(rpc_ok(req_id, self.initialize_result(&params))),
            "ping" => Some(rpc_ok(req_id, json!({}))),
            "tools/list" => Some(rpc_ok(req_id, json!({ "tools": self.list_tools() }))),
            "tools/call" => match self.handle_tool_call(params) {
                Ok(text) => Some(rpc_ok(
                    req_id,
                    json!({
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    }),
                )),
                Err((code, msg)) => Some(rpc_error(req_id, code, msg)),
            },
            _ => Some(rpc_error(
                req_id,
                -32601,
                format!("method '{method}' not found"),
            )),
        }
    }

    fn initialize_result(&self, params: &Value) -> Value {
        let version = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(PROTOCOL_VERSION);
        let mode_note = match self.access_mode {
            McpAccessMode::ReadOnly => "read-only mode (mutating tools physically omitted)",
            McpAccessMode::Reviewer => "reviewer mode (repo read-only + review ledger tools)",
            McpAccessMode::ReadWrite => "read-write mode",
        };
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "anvil-mcp", "version": env!("CARGO_PKG_VERSION") },
            "instructions": format!(
                "Anvil local MCP server ({mode_note}) for workspace {}",
                self.workspace_root.display()
            ),
        })
    }

    fn list_tools(&self) -> Vec<Value> {
        TOOLS
            .iter()
            .filter(|t| self.access_mode.allows(t.min_mode))
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": build_input_schema(t.fields),
                })
            })
            .collect()
    }

    fn handle_tool_call(&self, params: Value) -> std::result::Result<String, (i64, String)> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| (-32602, "missing tool name".to_string()))?;
        let tool = TOOLS
            .iter()
            .find(|t| t.name == name && self.access_mode.allows(t.min_mode))
            .ok_or_else(|| (-32602, format!("tool '{name}' not found")))?;
        let mut args = match params.get("arguments") {
            None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
            Some(v) => v.clone(),
        };
        let root = self.resolve_call_workspace(&mut args)?;
        self.dispatch_tool(&root, tool.name, args)
            .map_err(|e| (e.rpc_code(), e.to_string()))
    }

    fn resolve_call_workspace(
        &self,
        args: &mut Value,
    ) -> std::result::Result<PathBuf, (i64, String)> {
        let Some(raw) = args.as_object_mut().and_then(|obj| obj.remove("workspace")) else {
            return Ok(self.workspace_root.clone());
        };
        if raw.is_null() {
            return Ok(self.workspace_root.clone());
        }
        let Some(path_str) = raw.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err((
                -32602,
                "workspace override must be a non-empty directory path".to_string(),
            ));
        };
        if path_str.contains('\0') {
            return Err((
                -32602,
                "workspace override must not contain NUL bytes".to_string(),
            ));
        }
        let path = PathBuf::from(path_str);
        match anvil_intent::reject_if_symlink(&path, "workspace") {
            Ok(Some(meta)) if meta.is_dir() => std::fs::canonicalize(&path)
                .map_err(|e| (-32602, format!("invalid workspace '{path_str}': {e}"))),
            Ok(_) => Err((
                -32602,
                format!("workspace '{path_str}' is not an existing directory"),
            )),
            Err(e) => Err((-32602, e.to_string())),
        }
    }

    fn dispatch_tool(&self, root: &std::path::Path, name: &str, args: Value) -> Result<String> {
        match name {
            "intent_list" => run_json::<IntentListParams, _, _>(args, |p| {
                let status = parse_opt(p.status.as_deref())?;
                let tier = parse_opt(p.tier.as_deref())?;
                let mode = parse_opt(p.mode.as_deref())?;
                Ok(
                    IntentStore::open_readonly(root)?.list_tasks(ListTasksFilter {
                        status,
                        tier,
                        mode,
                    })?,
                )
            }),
            "intent_get_card" => run_text::<IntentGetCardParams, _>(args, |p| {
                Ok(IntentStore::open_readonly(root)?.get_card_yaml(&p.id)?)
            }),
            "ctx_pack" => run_text::<CtxPackParams, _>(args, |p| {
                Ok(ctx_pack(
                    root,
                    PackOptions {
                        scope_paths: p.scope_paths.unwrap_or_default(),
                        target_files: p.target_files.unwrap_or_default(),
                        include_private: p.include_private.unwrap_or(false),
                        max_bytes: p.max_bytes,
                        feature: p.feature,
                    },
                )?
                .xml)
            }),
            "ctx_fence" => run_text::<CtxFenceParams, _>(args, |p| {
                Ok(ctx_fence(&p.source, p.label.as_deref(), &p.text).xml)
            }),
            "verify_status" => run_json::<VerifyStatusParams, _, _>(args, |p| {
                Ok(verify_status(root, p.task_id.as_deref())?)
            }),
            "finding_list" => run_text::<FindingListParams, _>(args, |p| {
                let status = parse_opt(p.status.as_deref())?;
                let min_severity = parse_opt(p.min_severity.as_deref())?;
                let raw = finding_list(root, p.task_id.as_deref(), p.open_only.unwrap_or(false))?;
                let filtered = filter_and_sort_findings(
                    raw,
                    &FindingFilter {
                        status,
                        min_severity,
                        review_job_id: p.review_job_id,
                    },
                );
                match p.format.as_deref().map(str::trim) {
                    None | Some("") | Some("json") => Ok(serde_json::to_string_pretty(&filtered)?),
                    Some("markdown") | Some("md") => Ok(format_findings_markdown(&filtered)),
                    Some("text") => Ok(format_findings_text(&filtered)),
                    Some(other) => Err(anvil_intent::IntentError::InvalidInput(format!(
                        "invalid finding_list format '{other}'; expected json, markdown, or text"
                    ))
                    .into()),
                }
            }),
            "pr_bundle" => run_json::<PrBundleParams, _, _>(args, |p| {
                Ok(pr_bundle_with_walkthrough(
                    root,
                    p.task_id.as_deref(),
                    p.base_ref.as_deref(),
                    p.with_walkthrough.unwrap_or(false),
                )?)
            }),
            "doctor_check" => run_json::<DoctorCheckParams, _, _>(args, |p| {
                Ok(doctor_check_with_options(
                    root,
                    DoctorOptions {
                        garden: p.garden.unwrap_or(false),
                    },
                )?)
            }),
            "review_pack" => run_json::<ReviewPackParams, _, _>(args, |p| {
                Ok(build_review_packet(
                    root,
                    ReviewPackOptions {
                        task_id: p.task_id,
                        commit_sha: p.commit_sha,
                        base_ref: p.base_ref,
                        review_type: p.review_type,
                        include_workdir: p.include_workdir.unwrap_or(false),
                        max_bytes: p.max_bytes,
                    },
                )?)
            }),
            "review_status" => run_json::<ReviewStatusParams, _, _>(args, |p| {
                let status = parse_opt(p.status.as_deref())?;
                Ok(IntentStore::open_readonly(root)?
                    .list_review_jobs(p.task_id.as_deref(), status)?)
            }),
            "finding_comment_list" => run_json::<FindingCommentListParams, _, _>(args, |p| {
                Ok(finding_comment_list(root, &p.finding_id)?)
            }),
            "learning_list" => run_json::<LearningListParams, _, _>(args, |p| {
                Ok(IntentStore::open_readonly(root)?
                    .list_learnings(p.active_only.unwrap_or(true))?)
            }),
            "review_insights" => run_json::<ReviewInsightsParams, _, _>(args, |p| {
                Ok(generate_insights(root, p.min_occurrences.unwrap_or(1))?)
            }),
            "finding_open" => run_json::<FindingOpenParams, _, _>(args, |p| {
                let severity: FindingSeverity = p.severity.parse()?;
                let category = parse_opt(p.category.as_deref())?;
                let confidence = parse_opt(p.confidence.as_deref())?;
                Ok(finding_open(
                    root,
                    OpenFindingInput {
                        task_id: p.task_id,
                        severity,
                        title: p.title,
                        guideline_ref: p.guideline_ref,
                        file: p.file,
                        line: p.line,
                        line_end: p.line_end,
                        category,
                        confidence,
                        mechanism: p.mechanism,
                        repro_cmd: p.repro_cmd,
                        reviewer_model: p.reviewer_model,
                        hunk_hash: None,
                        suggested_patch: p.suggested_patch,
                        commit_sha: p.commit_sha,
                        review_job_id: p.review_job_id,
                    },
                )?)
            }),
            "finding_comment" => run_json::<FindingCommentParams, _, _>(args, |p| {
                Ok(finding_comment(root, &p.finding_id, &p.author, &p.body)?)
            }),
            "review_ingest" => run_json::<ReviewIngestParams, _, _>(args, |p| {
                Ok(ingest_review_output(
                    root,
                    IngestReviewInput {
                        job_id: p.job_id,
                        task_id: p.task_id,
                        commit_sha: p.commit_sha,
                        base_ref: p.base_ref,
                        review_type: p.review_type,
                        agent_backend: p.agent_backend,
                        prompt_hash: p.prompt_hash,
                        duration_ms: None,
                        panel_outputs: p.panel_outputs,
                    },
                )?)
            }),
            "learning_add" => run_json::<LearningAddParams, _, _>(args, |p| {
                Ok(IntentStore::open(root)?.add_learning(CreateLearningInput {
                    path_glob: p.path_glob,
                    pattern: p.pattern,
                    rationale: p.rationale,
                    source_finding_id: p.source_finding_id,
                })?)
            }),
            "intent_create" => run_json::<IntentCreateParams, _, _>(args, |p| {
                let tier = parse_opt(p.tier.as_deref())?;
                let mode = parse_opt(p.mode.as_deref())?;
                let store = IntentStore::open(root)?;
                let task = store.create_task(CreateTaskInput {
                    id: p.id,
                    title: p.title,
                    description: p.description.unwrap_or_default(),
                    tier,
                    mode,
                    acceptance_criteria: p.acceptance_criteria.unwrap_or_default(),
                    owned_paths: p.owned_paths.unwrap_or_default(),
                })?;
                let scale_route = store.get_card(&task.id)?.scale_route;
                Ok(json!({ "task": task, "scale_route": scale_route }))
            }),
            "intent_update" => run_json::<IntentUpdateParams, _, _>(args, |p| {
                let tier = parse_opt(p.tier.as_deref())?;
                let mode = parse_opt(p.mode.as_deref())?;
                let status = parse_opt(p.status.as_deref())?;
                Ok(IntentStore::open(root)?.update_task(UpdateTaskInput {
                    id: p.id,
                    expected_revision: p.expected_revision,
                    title: p.title,
                    description: p.description,
                    tier,
                    mode,
                    status,
                    acceptance_criteria: p.acceptance_criteria,
                    owned_paths: p.owned_paths,
                    ..Default::default()
                })?)
            }),
            "intent_claim" => run_json::<IntentClaimParams, _, _>(args, |p| {
                Ok(IntentStore::open(root)?.claim_task(
                    &p.id,
                    &p.actor,
                    p.ttl_secs.unwrap_or(1800),
                    p.if_unowned.unwrap_or(false),
                    p.force.unwrap_or(false),
                )?)
            }),
            "intent_handoff" => run_json::<IntentHandoffParams, _, _>(args, |p| {
                let attention =
                    parse_opt(p.attention.as_deref())?.unwrap_or(AttentionState::NeedsHuman);
                Ok(IntentStore::open(root)?.handoff_task(
                    &p.id,
                    &p.note,
                    attention,
                    p.attention_msg,
                )?)
            }),
            "intent_close" => run_json::<IntentCloseParams, _, _>(args, |p| {
                Ok(task_close(
                    root,
                    &p.id,
                    &p.evidence,
                    p.force.unwrap_or(false),
                )?)
            }),
            "worktree_open" => run_json::<WorktreeOpenParams, _, _>(args, |p| {
                let owned_paths = merge_feature_paths(
                    root,
                    p.feature.as_deref(),
                    p.owned_paths.unwrap_or_default(),
                )?;
                Ok(worktree_open(
                    root,
                    &p.task_id,
                    p.branch.as_deref(),
                    owned_paths,
                    p.base_ref.as_deref(),
                )?)
            }),
            "worktree_close" => run_json::<WorktreeCloseParams, _, _>(args, |p| {
                worktree_close(root, &p.task_id, p.delete_branch.unwrap_or(false))?;
                Ok(json!({ "closed": true, "task_id": p.task_id }))
            }),
            "verify_run" => run_json::<VerifyParams, _, _>(args, |p| {
                let profile: VerifyProfile = parse_opt(p.profile.as_deref())?.unwrap_or_default();
                Ok(verify_run(
                    root,
                    VerifyOptions {
                        task_id: p.task_id,
                        package: p.package,
                        lang: p.lang,
                        base_ref: p.base_ref,
                        profile,
                        update_baselines: p.update_baselines.unwrap_or(false),
                        scan_all_tests: p.scan_all_tests.unwrap_or(false),
                        scan_all_policy: p.scan_all_policy.unwrap_or(false),
                    },
                )?)
            }),
            "finding_resolve" => run_json::<FindingResolveParams, _, _>(args, |p| {
                let status = parse_opt(p.status.as_deref())?.unwrap_or(FindingStatus::Resolved);
                Ok(finding_resolve(
                    root,
                    &p.id,
                    status,
                    p.resolved_sha,
                    p.resolution_note,
                )?)
            }),
            "finding_compact" => run_json::<FindingCompactParams, _, _>(args, |p| {
                Ok(compact_findings(
                    root,
                    p.task_id.as_deref(),
                    p.dry_run.unwrap_or(false),
                )?)
            }),
            "finding_apply" => run_json::<FindingApplyParams, _, _>(args, |p| {
                Ok(apply_finding_patch(
                    root,
                    &p.finding_id,
                    p.resolve_after.unwrap_or(true),
                )?)
            }),
            "learning_remove" => run_json::<LearningRemoveParams, _, _>(args, |p| {
                Ok(IntentStore::open(root)?.deactivate_learning(&p.id)?)
            }),
            _ => unreachable!("tool checked against TOOLS"),
        }
    }
}

const MAX_RPC_FRAME_BYTES: usize = 8 * 1024 * 1024;

enum FrameRead {
    Eof,
    Line(String),
    TooLarge,
}

fn read_rpc_frame<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<FrameRead> {
    let mut buf = Vec::new();
    let mut oversized = false;
    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            if buf.is_empty() && !oversized {
                return Ok(FrameRead::Eof);
            }
            break;
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if !oversized && buf.len() + take <= max_bytes {
                buf.extend_from_slice(&avail[..take]);
            } else {
                oversized = true;
            }
            reader.consume(take);
            break;
        }
        let len = avail.len();
        if !oversized && buf.len() + len <= max_bytes {
            buf.extend_from_slice(avail);
        } else {
            oversized = true;
        }
        reader.consume(len);
    }
    if oversized {
        return Ok(FrameRead::TooLarge);
    }
    String::from_utf8(buf)
        .map(FrameRead::Line)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn parse_opt<T: std::str::FromStr>(raw: Option<&str>) -> std::result::Result<Option<T>, T::Err> {
    raw.map(str::parse::<T>).transpose()
}

fn run_text<P: DeserializeOwned, F: FnOnce(P) -> Result<String>>(
    args: Value,
    f: F,
) -> Result<String> {
    f(serde_json::from_value(args)?)
}

fn run_json<P: DeserializeOwned, T: Serialize, F: FnOnce(P) -> Result<T>>(
    args: Value,
    f: F,
) -> Result<String> {
    Ok(serde_json::to_string_pretty(&f(serde_json::from_value(
        args,
    )?)?)?)
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message.into() } })
}
