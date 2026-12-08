use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{IntentError, Result};
use crate::glob::GlobMatcher;
use crate::model::define_str_enum;
use crate::store::{validate_rel_path_syntax, validate_task_id, write_safe_under_root};

pub const MAX_POLICY_BYTES: usize = 64_000;
pub const MAX_WORKER_CONFIG_BYTES: usize = 24_000;

/// Checks `symlink_metadata` and fails closed if `path` is a symlink.
pub fn reject_if_symlink(path: &Path, label: &str) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(IntentError::InvalidInput(format!(
            "{label} '{}' cannot be a symlink",
            path.display()
        ))),
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Reads bounded bytes from a non-symlink regular file, returning `Ok(None)` when absent.
pub fn read_bounded_bytes(path: &Path, max_bytes: usize, label: &str) -> Result<Option<Vec<u8>>> {
    let Some(lmeta) = reject_if_symlink(path, label)? else {
        return Ok(None);
    };
    if !lmeta.is_file() {
        return Ok(None);
    }
    if lmeta.len() > max_bytes as u64 {
        return Err(IntentError::InvalidInput(format!(
            "{label} '{}' exceeds {max_bytes} byte limit ({} bytes)",
            path.display(),
            lmeta.len()
        )));
    }
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let fmeta = file.metadata()?;
    if !fmeta.is_file() {
        return Err(IntentError::InvalidInput(format!(
            "{label} '{}' is not a regular file",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (lmeta.dev(), lmeta.ino()) != (fmeta.dev(), fmeta.ino()) {
            return Err(IntentError::InvalidInput(format!(
                "{label} '{}' changed concurrently while opening",
                path.display()
            )));
        }
    }
    if fmeta.len() > max_bytes as u64 {
        return Err(IntentError::InvalidInput(format!(
            "{label} '{}' exceeds {max_bytes} byte limit ({} bytes)",
            path.display(),
            fmeta.len()
        )));
    }
    let cap = (fmeta.len() as usize).min(max_bytes);
    let mut buf = Vec::with_capacity(cap);
    let take_limit = (max_bytes as u64).saturating_add(1);
    file.take(take_limit).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(IntentError::InvalidInput(format!(
            "{label} '{}' exceeds {max_bytes} byte limit ({} bytes)",
            path.display(),
            buf.len()
        )));
    }
    Ok(Some(buf))
}

/// Reads a bounded non-symlink UTF-8 regular file, returning `Ok(None)` when absent.
pub fn read_bounded_file(path: &Path, max_bytes: usize, label: &str) -> Result<Option<String>> {
    let Some(bytes) = read_bounded_bytes(path, max_bytes, label)? else {
        return Ok(None);
    };
    let raw = String::from_utf8(bytes).map_err(|e| {
        IntentError::InvalidInput(format!(
            "{label} '{}' is not valid UTF-8: {e}",
            path.display()
        ))
    })?;
    Ok(Some(raw))
}

define_str_enum! {
    /// Execution profile controlling which declarative custom verification steps trigger.
    #[derive(Default, Hash)]
    pub enum VerifyProfile {
        Quick => ("quick"),
        #[default]
        Standard => ("standard"),
        Release => ("release"),
    }
    err: "verify profile"
}

fn default_standard_profiles() -> Vec<VerifyProfile> {
    vec![VerifyProfile::Standard, VerifyProfile::Release]
}

/// Policy controlling unsolicited Markdown creation and human-gated governance paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MarkdownGuardConfig {
    pub enabled: bool,
    pub allow_new_globs: Vec<String>,
    pub governance_paths: Vec<String>,
}

/// Returns true when a repo-relative path points to a Markdown document.
pub fn is_markdown_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

/// Precompiled matcher checking whether newly added Markdown files violate `markdown_guard`.
#[derive(Debug, Clone)]
pub struct CompiledMarkdownGuard {
    enabled: bool,
    allow_new: GlobMatcher,
    exact_leases: GlobMatcher,
}

impl CompiledMarkdownGuard {
    pub fn compile(cfg: &MarkdownGuardConfig, owned_paths: &[String]) -> Result<Self> {
        if !cfg.enabled {
            return Ok(Self {
                enabled: false,
                allow_new: GlobMatcher::empty(),
                exact_leases: GlobMatcher::empty(),
            });
        }
        let allow_new = GlobMatcher::compile(&cfg.allow_new_globs)?;
        let literal_leases: Vec<String> = owned_paths
            .iter()
            .filter(|p| !p.contains(['*', '?', '[', '{']))
            .cloned()
            .collect();
        let exact_leases = GlobMatcher::compile(&literal_leases)?;
        Ok(Self {
            enabled: true,
            allow_new,
            exact_leases,
        })
    }

    pub fn is_unsolicited(&self, path: &str) -> bool {
        self.enabled
            && is_markdown_path(path)
            && !self.allow_new.is_match(path)
            && !self.exact_leases.is_match(path)
    }
}

/// Policy blocking lint/type suppressions, skipped tests, and opt-in inline comment slop.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CommentGuardConfig {
    pub forbid_suppressions: bool,
    pub allow_suppression_globs: Vec<String>,
    pub forbid_skipped_tests: bool,
    pub forbid_inline_comments: bool,
    pub allow_comment_prefixes: Vec<String>,
}

/// Deterministic architecture wall, banned import, or banned pattern rule with remediation guidance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructuralRule {
    pub id: String,
    pub files: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub forbid_imports: Vec<String>,
    #[serde(default)]
    pub forbid_patterns: Vec<String>,
    pub remediation: String,
}

/// Declarative benchmark threshold parsed from custom step stdout without external regex crates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchmarkSpec {
    pub metric_name: String,
    pub unit: String,
    pub stdout_prefix: String,
    #[serde(default)]
    pub max_value: Option<f64>,
    #[serde(default)]
    pub max_regression_pct: Option<f64>,
}

/// Declarative custom verification contract stored in repo-tracked `anvil.json`.
/// Executable argv bindings live separately in untracked `.anvil/worker.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomVerifyStep {
    pub name: String,
    pub kind: String,
    #[serde(default = "default_standard_profiles")]
    pub profiles: Vec<VerifyProfile>,
    #[serde(default)]
    pub trigger_paths: Vec<String>,
    #[serde(default)]
    pub artifact_paths: Vec<String>,
    #[serde(default)]
    pub benchmark: Option<BenchmarkSpec>,
}

/// User-facing Feature Map entry in repo-tracked `anvil.json` binding product flows to files and verification steps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FeatureSpec {
    pub description: String,
    pub paths: Vec<String>,
    pub entry_points: Vec<String>,
    pub user_flows: Vec<String>,
    pub verify_steps: Vec<String>,
    pub runtime_evidence: Vec<String>,
}

fn default_true() -> bool {
    true
}

/// Path-based risk elevation rules for automatic routing and auto-merge gating.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TrustZonesConfig {
    pub critical_paths: Vec<String>,
    pub guarded_paths: Vec<String>,
    #[serde(default = "default_true")]
    pub allow_auto_approve_guarded: bool,
}

impl Default for TrustZonesConfig {
    fn default() -> Self {
        Self {
            critical_paths: Vec::new(),
            guarded_paths: Vec::new(),
            allow_auto_approve_guarded: true,
        }
    }
}

define_str_enum! {
    /// Execution mode for the Antigravity `Stop` lifecycle hook.
    #[derive(Default, Hash)]
    pub enum StopHookMode {
        Off => ("off"),
        #[default]
        Policy => ("policy"),
        Verify => ("verify"),
    }
    err: "stop_hook mode"
}

fn default_quick_profile() -> VerifyProfile {
    VerifyProfile::Quick
}

fn default_stop_max_retries() -> u8 {
    2
}

/// Declarative settings controlling the Antigravity `Stop` lifecycle hook in `anvil.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StopHookConfig {
    pub mode: StopHookMode,
    #[serde(default = "default_quick_profile")]
    pub profile: VerifyProfile,
    #[serde(default = "default_stop_max_retries")]
    pub max_retries: u8,
}

impl Default for StopHookConfig {
    fn default() -> Self {
        Self {
            mode: StopHookMode::Policy,
            profile: VerifyProfile::Quick,
            max_retries: 2,
        }
    }
}

/// Declarative repository policy loaded from optional root `anvil.json`.
/// Executable commands belong strictly in untracked `.anvil/worker.json` or `~/.config/anvil/worker.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RepoPolicy {
    pub markdown_guard: MarkdownGuardConfig,
    pub comment_guard: CommentGuardConfig,
    pub structural_rules: Vec<StructuralRule>,
    pub verify_steps: Vec<CustomVerifyStep>,
    pub features: BTreeMap<String, FeatureSpec>,
    pub trust_zones: TrustZonesConfig,
    pub stop_hook: StopHookConfig,
}

/// External agent CLI runner specification configured in untracked `worker.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentBackendSpec {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Local untracked execution binding for a declarative `anvil.json` `verify_steps` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyCommandSpec {
    pub command: Vec<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Local untracked execution configuration loaded from `.anvil/worker.json` or `~/.config/anvil/worker.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkerConfig {
    pub auto_run_worker: bool,
    pub panel_agents: Vec<AgentBackendSpec>,
    pub verify_commands: BTreeMap<String, VerifyCommandSpec>,
}

/// Loads executable worker & verify-step command bindings from untracked `.anvil/worker.json`
/// (or `$ANVIL_WORKER_CONFIG` / `$XDG_CONFIG_HOME/anvil/worker.json` / `~/.config/anvil/worker.json`).
pub fn load_worker_config(workspace_root: &Path) -> Result<WorkerConfig> {
    let anvil_dir = workspace_root.join(".anvil");
    reject_if_symlink(&anvil_dir, "worker config directory")?;
    let local_path = anvil_dir.join("worker.json");
    if let Some(cfg) = read_worker_config_file(&local_path)? {
        return Ok(cfg);
    }

    if let Some(explicit) = std::env::var_os("ANVIL_WORKER_CONFIG").filter(|v| !v.is_empty())
        && let Some(cfg) = read_worker_config_file(Path::new(&explicit))?
    {
        return Ok(cfg);
    }

    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        let p = Path::new(&xdg).join("anvil").join("worker.json");
        if let Some(cfg) = read_worker_config_file(&p)? {
            return Ok(cfg);
        }
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let p = Path::new(&home)
            .join(".config")
            .join("anvil")
            .join("worker.json");
        if let Some(cfg) = read_worker_config_file(&p)? {
            return Ok(cfg);
        }
    }

    Ok(WorkerConfig::default())
}

pub const BUILTIN_AGENT_PRESET_NAMES: &[&str] = &["claude", "gemini", "codex"];

/// Returns a built-in headless CLI runner specification for `claude`, `gemini`, or `codex`.
pub fn builtin_agent_preset(name: &str) -> Option<AgentBackendSpec> {
    match name {
        "claude" => Some(AgentBackendSpec {
            name: "claude".to_string(),
            command: "claude".to_string(),
            args: vec![
                "-p".to_string(),
                "--output-format".to_string(),
                "text".to_string(),
            ],
            model: Some("claude".to_string()),
            timeout_secs: Some(180),
        }),
        "gemini" => Some(AgentBackendSpec {
            name: "gemini".to_string(),
            command: "gemini".to_string(),
            args: vec!["-p".to_string(), "-".to_string()],
            model: Some("gemini".to_string()),
            timeout_secs: Some(180),
        }),
        "codex" => Some(AgentBackendSpec {
            name: "codex".to_string(),
            command: "codex".to_string(),
            args: vec![
                "exec".to_string(),
                "--sandbox".to_string(),
                "read-only".to_string(),
                "-".to_string(),
            ],
            model: Some("codex".to_string()),
            timeout_secs: Some(180),
        }),
        _ => None,
    }
}

/// Validates executable runner and verification command entries in a `WorkerConfig`.
pub fn validate_worker_config(cfg: &WorkerConfig, label: &str) -> Result<()> {
    for (idx, spec) in cfg.panel_agents.iter().enumerate() {
        if spec.name.trim().is_empty()
            || spec.command.trim().is_empty()
            || spec.name.contains('\0')
            || spec.command.contains('\0')
            || spec.args.iter().any(|a| a.contains('\0'))
            || spec.model.as_deref().is_some_and(|m| m.contains('\0'))
            || spec.timeout_secs == Some(0)
        {
            return Err(IntentError::InvalidInput(format!(
                "panel_agents[{idx}] in '{label}' must have non-empty name/command without NUL bytes and non-zero timeout_secs"
            )));
        }
    }
    for (name, spec) in &cfg.verify_commands {
        if spec.command.is_empty()
            || spec.command[0].trim().is_empty()
            || spec.command.iter().any(|a| a.contains('\0'))
            || spec.timeout_secs == Some(0)
        {
            return Err(IntentError::InvalidInput(format!(
                "verify_commands['{name}'] in '{label}' must specify a non-empty command argv without NUL bytes and non-zero timeout_secs"
            )));
        }
    }
    Ok(())
}

/// Validates and atomically writes `.anvil/worker.json` inside `workspace_root`.
pub fn save_worker_config(workspace_root: &Path, cfg: &WorkerConfig) -> Result<()> {
    validate_worker_config(cfg, ".anvil/worker.json")?;
    let mut raw = serde_json::to_string_pretty(cfg)
        .map_err(|e| IntentError::InvalidInput(format!("failed serializing worker config: {e}")))?;
    raw.push('\n');
    write_safe_under_root(
        workspace_root,
        Path::new(".anvil/worker.json"),
        raw.as_bytes(),
        true,
    )?;
    Ok(())
}

fn read_worker_config_file(path: &Path) -> Result<Option<WorkerConfig>> {
    let Some(raw) = read_bounded_file(path, MAX_WORKER_CONFIG_BYTES, "worker config")? else {
        return Ok(None);
    };
    let cfg = serde_json::from_str::<WorkerConfig>(&raw).map_err(|e| {
        IntentError::InvalidInput(format!("invalid worker config '{}': {e}", path.display()))
    })?;
    validate_worker_config(&cfg, &path.display().to_string())?;
    Ok(Some(cfg))
}

/// Loads and validates optional repo-tracked `anvil.json` from `workspace_root`.
pub fn load_repo_policy(workspace_root: &Path) -> Result<Option<RepoPolicy>> {
    let path = workspace_root.join("anvil.json");
    let Some(raw) = read_bounded_file(&path, MAX_POLICY_BYTES, "anvil.json")? else {
        return Ok(None);
    };
    let policy = parse_repo_policy_str(&raw)?;
    Ok(Some(policy))
}

/// Applies a validated declarative mutation to `anvil.json` while preserving untouched sections.
pub fn update_repo_policy<F>(workspace_root: &Path, mutate: F) -> Result<RepoPolicy>
where
    F: FnOnce(&mut RepoPolicy) -> Result<()>,
{
    let path = workspace_root.join("anvil.json");
    let Some(raw) = read_bounded_file(&path, MAX_POLICY_BYTES, "anvil.json")? else {
        return Err(IntentError::InvalidInput(
            "anvil.json not found; initialize repo (`anvil init` or [I]) first".to_string(),
        ));
    };
    let mut val: Value = serde_json::from_str(&raw)
        .map_err(|e| IntentError::InvalidInput(format!("invalid anvil.json: {e}")))?;
    reject_exec_keys_in_repo_policy(&val)?;
    let before = parse_repo_policy_str(&raw)?;
    let mut after = before.clone();
    mutate(&mut after)?;
    validate_repo_policy(&after)?;

    let obj = val.as_object_mut().ok_or_else(|| {
        IntentError::InvalidInput("anvil.json root must be a JSON object".to_string())
    })?;
    if after.markdown_guard != before.markdown_guard {
        obj.insert(
            "markdown_guard".to_string(),
            serde_json::to_value(&after.markdown_guard)?,
        );
    }
    if after.comment_guard != before.comment_guard {
        obj.insert(
            "comment_guard".to_string(),
            serde_json::to_value(&after.comment_guard)?,
        );
    }
    if after.structural_rules != before.structural_rules {
        obj.insert(
            "structural_rules".to_string(),
            serde_json::to_value(&after.structural_rules)?,
        );
    }
    if after.verify_steps != before.verify_steps {
        obj.insert(
            "verify_steps".to_string(),
            serde_json::to_value(&after.verify_steps)?,
        );
    }
    if after.features != before.features {
        obj.insert(
            "features".to_string(),
            serde_json::to_value(&after.features)?,
        );
    }
    if after.trust_zones != before.trust_zones {
        obj.insert(
            "trust_zones".to_string(),
            serde_json::to_value(&after.trust_zones)?,
        );
    }
    if after.stop_hook != before.stop_hook {
        obj.insert(
            "stop_hook".to_string(),
            serde_json::to_value(&after.stop_hook)?,
        );
    }

    let mut out = serde_json::to_string_pretty(&val)
        .map_err(|e| IntentError::InvalidInput(format!("failed serializing anvil.json: {e}")))?;
    out.push('\n');
    let validated = parse_repo_policy_str(&out)?;
    write_safe_under_root(
        workspace_root,
        Path::new("anvil.json"),
        out.as_bytes(),
        false,
    )?;
    Ok(validated)
}

/// Parses and validates `anvil.json` content, rejecting executable command keys.
pub fn parse_repo_policy_str(raw: &str) -> Result<RepoPolicy> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| IntentError::InvalidInput(format!("invalid anvil.json: {e}")))?;
    reject_exec_keys_in_repo_policy(&val)?;
    let policy: RepoPolicy = serde_json::from_value(val)
        .map_err(|e| IntentError::InvalidInput(format!("invalid anvil.json schema: {e}")))?;
    validate_repo_policy(&policy)?;
    Ok(policy)
}

fn reject_exec_keys_in_repo_policy(val: &Value) -> Result<()> {
    let Some(obj) = val.as_object() else {
        return Err(IntentError::InvalidInput(
            "anvil.json root must be a JSON object".to_string(),
        ));
    };
    for forbidden in [
        "command",
        "verify_commands",
        "panel_agents",
        "auto_run_worker",
    ] {
        if obj.contains_key(forbidden) {
            return Err(IntentError::InvalidInput(format!(
                "`{forbidden}` is forbidden in repo-tracked anvil.json; configure executable commands in untracked `.anvil/worker.json` or `~/.config/anvil/worker.json`"
            )));
        }
    }
    if let Some(steps) = obj.get("verify_steps").and_then(|v| v.as_array()) {
        for step in steps {
            if step.get("command").is_some() {
                return Err(IntentError::InvalidInput(
                    "`verify_steps[].command` is forbidden in repo-tracked anvil.json; bind executable commands in untracked `.anvil/worker.json` or `~/.config/anvil/worker.json`".to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// Validates globs, rule identifiers, step contracts, and benchmark bounds in a `RepoPolicy`.
pub fn validate_repo_policy(policy: &RepoPolicy) -> Result<()> {
    if policy.stop_hook.max_retries > 5 {
        return Err(IntentError::InvalidInput(format!(
            "stop_hook.max_retries ({}) must be <= 5",
            policy.stop_hook.max_retries
        )));
    }
    GlobMatcher::compile(&policy.markdown_guard.allow_new_globs)?;
    GlobMatcher::compile(&policy.markdown_guard.governance_paths)?;
    GlobMatcher::compile(&policy.comment_guard.allow_suppression_globs)?;
    GlobMatcher::compile(&policy.trust_zones.critical_paths)?;
    GlobMatcher::compile(&policy.trust_zones.guarded_paths)?;

    let mut seen_rule_ids = BTreeSet::new();
    for rule in &policy.structural_rules {
        let id = rule.id.trim();
        validate_task_id(id).map_err(|_| {
            IntentError::InvalidInput(format!(
                "invalid structural_rule id '{}': must be 1..64 ASCII [A-Za-z0-9._-] chars",
                rule.id
            ))
        })?;
        if !seen_rule_ids.insert(id.to_string()) {
            return Err(IntentError::InvalidInput(format!(
                "duplicate structural_rule id '{id}'"
            )));
        }
        if rule.files.is_empty() {
            return Err(IntentError::InvalidInput(format!(
                "structural_rule '{id}' must specify at least one file glob in `files`"
            )));
        }
        GlobMatcher::compile(&rule.files)?;
        GlobMatcher::compile(&rule.exclude)?;
        if rule.forbid_imports.is_empty() && rule.forbid_patterns.is_empty() {
            return Err(IntentError::InvalidInput(format!(
                "structural_rule '{id}' must declare non-empty `forbid_imports` or `forbid_patterns`"
            )));
        }
        if rule.forbid_imports.iter().any(|s| s.trim().is_empty())
            || rule.forbid_patterns.iter().any(|s| s.trim().is_empty())
        {
            return Err(IntentError::InvalidInput(format!(
                "structural_rule '{id}' contains an empty import or pattern entry"
            )));
        }
        if rule.remediation.trim().is_empty() {
            return Err(IntentError::InvalidInput(format!(
                "structural_rule '{id}' must provide a non-empty `remediation` message"
            )));
        }
    }

    let mut seen_step_names = BTreeSet::new();
    for step in &policy.verify_steps {
        let name = step.name.trim();
        validate_task_id(name).map_err(|_| {
            IntentError::InvalidInput(format!(
                "invalid verify_steps name '{}': must be 1..64 ASCII [A-Za-z0-9._-] chars",
                step.name
            ))
        })?;
        if !seen_step_names.insert(name.to_string()) {
            return Err(IntentError::InvalidInput(format!(
                "duplicate verify_steps name '{name}'"
            )));
        }
        if !matches!(
            step.kind.as_str(),
            "runtime" | "formal" | "property" | "benchmark"
        ) {
            return Err(IntentError::InvalidInput(format!(
                "verify_steps '{name}' has invalid kind '{}' (expected: runtime, formal, property, benchmark)",
                step.kind
            )));
        }
        if step.profiles.is_empty() {
            return Err(IntentError::InvalidInput(format!(
                "verify_steps '{name}' must enable at least one profile"
            )));
        }
        GlobMatcher::compile(&step.trigger_paths)?;
        for ap in &step.artifact_paths {
            validate_rel_path_syntax(ap)?;
        }
        if let Some(ref b) = step.benchmark {
            if b.metric_name.trim().is_empty()
                || b.unit.trim().is_empty()
                || b.stdout_prefix.trim().is_empty()
            {
                return Err(IntentError::InvalidInput(format!(
                    "verify_steps '{name}' benchmark requires non-empty metric_name, unit, and stdout_prefix"
                )));
            }
            if let Some(mv) = b.max_value
                && (!mv.is_finite() || mv < 0.0)
            {
                return Err(IntentError::InvalidInput(format!(
                    "verify_steps '{name}' benchmark max_value must be finite and >= 0"
                )));
            }
            if let Some(mr) = b.max_regression_pct
                && (!mr.is_finite() || mr < 0.0)
            {
                return Err(IntentError::InvalidInput(format!(
                    "verify_steps '{name}' benchmark max_regression_pct must be finite and >= 0"
                )));
            }
        }
    }

    for (slug, feat) in &policy.features {
        validate_task_id(slug).map_err(|_| {
            IntentError::InvalidInput(format!(
                "invalid feature key '{slug}': must be 1..64 ASCII [A-Za-z0-9._-] chars"
            ))
        })?;
        if feat.description.trim().is_empty() {
            return Err(IntentError::InvalidInput(format!(
                "features['{slug}'] must provide a non-empty `description`"
            )));
        }
        if feat.paths.is_empty() || feat.paths.iter().any(|p| p.trim().is_empty()) {
            return Err(IntentError::InvalidInput(format!(
                "features['{slug}'] must declare at least one non-empty path glob in `paths`"
            )));
        }
        GlobMatcher::compile(&feat.paths)?;
        for step_ref in &feat.verify_steps {
            let trimmed = step_ref.trim();
            if trimmed.is_empty() || !seen_step_names.contains(trimmed) {
                return Err(IntentError::InvalidInput(format!(
                    "features['{slug}'] references unknown verify_step '{step_ref}'"
                )));
            }
        }
    }

    Ok(())
}

/// Resolves a named feature entry from repo-tracked `anvil.json`.
pub fn resolve_feature(workspace_root: &Path, name: &str) -> Result<FeatureSpec> {
    let policy = load_repo_policy(workspace_root)?.ok_or_else(|| {
        IntentError::InvalidInput(format!(
            "cannot resolve feature '{name}': anvil.json not found in '{}'",
            workspace_root.display()
        ))
    })?;
    policy.features.get(name).cloned().ok_or_else(|| {
        let available: Vec<&str> = policy.features.keys().map(String::as_str).collect();
        if available.is_empty() {
            IntentError::InvalidInput(format!(
                "unknown feature '{name}': no `features` entries defined in anvil.json"
            ))
        } else {
            IntentError::InvalidInput(format!(
                "unknown feature '{name}' in anvil.json (available: {})",
                available.join(", ")
            ))
        }
    })
}

/// Merges a named `anvil.json` feature's `paths` into `owned_paths` without duplicates.
pub fn merge_feature_paths(
    workspace_root: &Path,
    feature: Option<&str>,
    mut owned_paths: Vec<String>,
) -> Result<Vec<String>> {
    if let Some(feat_name) = feature {
        let feat = resolve_feature(workspace_root, feat_name)?;
        for path in feat.paths {
            if !owned_paths.contains(&path) {
                owned_paths.push(path);
            }
        }
    }
    Ok(owned_paths)
}
