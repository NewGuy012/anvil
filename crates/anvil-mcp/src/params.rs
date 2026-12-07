use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Debug, Clone, Copy)]
pub(crate) enum FieldKind {
    Str,
    Bool,
    Int,
    StrList,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FieldDef {
    pub name: &'static str,
    pub kind: FieldKind,
    pub required: bool,
    pub description: &'static str,
}

pub(crate) const fn field(
    name: &'static str,
    kind: FieldKind,
    required: bool,
    description: &'static str,
) -> FieldDef {
    FieldDef {
        name,
        kind,
        required,
        description,
    }
}

pub(crate) fn build_input_schema(fields: &[FieldDef]) -> Value {
    let mut props = Map::new();
    let mut req = Vec::new();
    for f in fields {
        let base_type = match f.kind {
            FieldKind::Str => "string",
            FieldKind::Bool => "boolean",
            FieldKind::Int => "integer",
            FieldKind::StrList => "array",
        };
        let mut prop = Map::new();
        if f.required {
            prop.insert("type".to_string(), Value::String(base_type.to_string()));
            req.push(Value::String(f.name.to_string()));
        } else {
            prop.insert("type".to_string(), json!([base_type, "null"]));
        }
        if matches!(f.kind, FieldKind::StrList) {
            prop.insert("items".to_string(), json!({ "type": "string" }));
        }
        if !f.description.is_empty() {
            prop.insert(
                "description".to_string(),
                Value::String(f.description.to_string()),
            );
        }
        props.insert(f.name.to_string(), Value::Object(prop));
    }
    if !props.contains_key("workspace") {
        props.insert(
            "workspace".to_string(),
            json!({
                "type": ["string", "null"],
                "description": "Optional workspace directory override for this tool call."
            }),
        );
    }
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": Value::Object(props),
        "required": req,
    })
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct IntentListParams {
    pub status: Option<String>,
    pub tier: Option<String>,
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IntentGetCardParams {
    pub id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IntentCreateParams {
    pub id: Option<String>,
    pub title: String,
    pub description: Option<String>,
    pub tier: Option<String>,
    pub mode: Option<String>,
    pub acceptance_criteria: Option<Vec<String>>,
    pub owned_paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IntentUpdateParams {
    pub id: String,
    pub expected_revision: Option<i64>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub tier: Option<String>,
    pub mode: Option<String>,
    pub status: Option<String>,
    pub acceptance_criteria: Option<Vec<String>>,
    pub owned_paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IntentClaimParams {
    pub id: String,
    pub actor: String,
    pub ttl_secs: Option<u64>,
    pub if_unowned: Option<bool>,
    pub force: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IntentHandoffParams {
    pub id: String,
    pub note: String,
    pub attention: Option<String>,
    pub attention_msg: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IntentCloseParams {
    pub id: String,
    pub evidence: String,
    pub force: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorktreeOpenParams {
    pub task_id: String,
    pub branch: Option<String>,
    pub owned_paths: Option<Vec<String>>,
    pub base_ref: Option<String>,
    pub feature: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorktreeCloseParams {
    pub task_id: String,
    pub delete_branch: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct CtxPackParams {
    pub scope_paths: Option<Vec<String>>,
    pub target_files: Option<Vec<String>>,
    pub include_private: Option<bool>,
    pub max_bytes: Option<usize>,
    pub feature: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct DoctorCheckParams {
    pub garden: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CtxFenceParams {
    pub source: String,
    pub label: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct VerifyParams {
    pub task_id: Option<String>,
    pub package: Option<String>,
    pub lang: Option<String>,
    pub base_ref: Option<String>,
    pub profile: Option<String>,
    pub update_baselines: Option<bool>,
    pub scan_all_tests: Option<bool>,
    pub scan_all_policy: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct VerifyStatusParams {
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FindingOpenParams {
    pub task_id: Option<String>,
    pub severity: String,
    pub title: Option<String>,
    pub guideline_ref: Option<String>,
    pub file: String,
    pub line: Option<u32>,
    pub line_end: Option<u32>,
    pub category: Option<String>,
    pub confidence: Option<String>,
    pub mechanism: String,
    pub repro_cmd: Option<String>,
    pub suggested_patch: Option<String>,
    pub commit_sha: Option<String>,
    pub review_job_id: Option<String>,
    pub reviewer_model: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct FindingListParams {
    pub task_id: Option<String>,
    pub open_only: Option<bool>,
    pub status: Option<String>,
    pub min_severity: Option<String>,
    pub review_job_id: Option<String>,
    pub format: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FindingResolveParams {
    pub id: String,
    pub status: Option<String>,
    pub resolved_sha: Option<String>,
    pub resolution_note: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FindingCommentParams {
    pub finding_id: String,
    pub author: String,
    pub body: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FindingCommentListParams {
    pub finding_id: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct FindingCompactParams {
    pub task_id: Option<String>,
    pub dry_run: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FindingApplyParams {
    pub finding_id: String,
    pub resolve_after: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ReviewPackParams {
    pub task_id: Option<String>,
    pub commit_sha: Option<String>,
    pub base_ref: Option<String>,
    pub review_type: Option<String>,
    pub include_workdir: Option<bool>,
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReviewIngestParams {
    pub job_id: Option<String>,
    pub task_id: Option<String>,
    pub commit_sha: Option<String>,
    pub base_ref: Option<String>,
    pub review_type: Option<String>,
    pub agent_backend: Option<String>,
    pub prompt_hash: Option<String>,
    pub panel_outputs: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ReviewStatusParams {
    pub task_id: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ReviewInsightsParams {
    pub min_occurrences: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct LearningListParams {
    pub active_only: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LearningAddParams {
    pub path_glob: String,
    pub pattern: String,
    pub rationale: String,
    pub source_finding_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LearningRemoveParams {
    pub id: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct PrBundleParams {
    pub task_id: Option<String>,
    pub base_ref: Option<String>,
    pub with_walkthrough: Option<bool>,
}
