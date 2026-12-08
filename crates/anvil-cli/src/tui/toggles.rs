use std::path::Path;

use anvil_git::{HooksStatus, hooks_configure, hooks_status};
use anvil_intent::{
    BUILTIN_AGENT_PRESET_NAMES, StopHookMode, VerifyProfile, builtin_agent_preset,
    load_repo_policy, load_worker_config, read_bounded_file, save_worker_config,
    update_repo_policy, write_safe_under_root,
};
use anvil_review::{load_review_config, set_review_auto_enqueue};
use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

use crate::plugin::{plugin_install, plugin_status};

const MCP_CONFIG_REL: &str = ".agents/mcp_config.json";
const MAX_MCP_CONFIG_BYTES: usize = 64 * 1024;
const REPO_MCP_SERVERS: [&str; 3] = ["anvil", "anvil-readonly", "anvil-reviewer"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HooksState {
    pub selected: usize,
    pub status: HooksStatus,
}

impl HooksState {
    pub fn load(workspace_root: &Path) -> Self {
        Self {
            selected: 0,
            status: hooks_status(workspace_root).unwrap_or_default(),
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        self.selected = if delta >= 0 {
            (self.selected + 1) % 2
        } else if self.selected == 0 {
            1
        } else {
            0
        };
    }

    pub fn toggle_selected(&mut self, workspace_root: &Path) -> Result<String> {
        let exe = std::env::current_exe().ok();
        let (next_core, next_pre_push, label) = if self.selected == 0 {
            let next = !self.status.core_installed();
            (
                next,
                self.status.pre_push,
                if next {
                    "Installed Git pre-commit + post-commit hooks"
                } else {
                    "Removed Anvil Git pre-commit + post-commit hooks"
                },
            )
        } else {
            let next = !self.status.pre_push;
            (
                self.status.core_installed(),
                next,
                if next {
                    "Installed Git pre-push verification gate"
                } else {
                    "Removed Anvil Git pre-push hook"
                },
            )
        };
        self.status = hooks_configure(workspace_root, exe.as_deref(), next_core, next_pre_push)?;
        Ok(label.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToggleId {
    StopHookMode,
    StopHookProfile,
    MarkdownGuard,
    ForbidSuppressions,
    ForbidSkippedTests,
    ForbidInlineComments,
    AutoApproveGuarded,
    AutoEnqueueReview,
    AutoRunWorker,
    PanelPreset(String),
    GitHooksCore,
    GitHookPrePush,
    RepoMcp(String),
    GlobalPluginMcp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToggleRow {
    pub id: ToggleId,
    pub label: String,
    pub source: &'static str,
    pub value: String,
    pub enabled_style: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TogglesState {
    pub selected: usize,
    pub rows: Vec<ToggleRow>,
}

impl TogglesState {
    pub fn load(workspace_root: &Path, plugin_dir_override: Option<&Path>) -> Self {
        let policy = load_repo_policy(workspace_root).ok().flatten();
        let review_cfg = load_review_config(workspace_root)
            .map(|(c, _)| c)
            .unwrap_or_default();
        let worker_cfg = load_worker_config(workspace_root).unwrap_or_default();
        let hooks = hooks_status(workspace_root).unwrap_or_default();
        let mcp_states = read_repo_mcp_states(workspace_root);
        let plugin = plugin_status(plugin_dir_override).ok();

        let mut rows = Vec::new();
        let stop = policy.as_ref().map(|p| &p.stop_hook);
        let stop_mode = stop.map(|s| s.mode).unwrap_or(StopHookMode::Policy);
        let stop_prof = stop.map(|s| s.profile).unwrap_or(VerifyProfile::Quick);
        let has_policy = policy.is_some();

        rows.push(ToggleRow {
            id: ToggleId::StopHookMode,
            label: "Stop hook mode".to_string(),
            source: "anvil.json",
            value: if has_policy {
                stop_mode.to_string()
            } else {
                format!("{stop_mode} (needs [I] init)")
            },
            enabled_style: has_policy && stop_mode != StopHookMode::Off,
        });
        rows.push(ToggleRow {
            id: ToggleId::StopHookProfile,
            label: "Stop hook verify profile".to_string(),
            source: "anvil.json",
            value: stop_prof.to_string(),
            enabled_style: has_policy,
        });

        let md_on = policy.as_ref().is_some_and(|p| p.markdown_guard.enabled);
        rows.push(bool_row(
            ToggleId::MarkdownGuard,
            "Markdown guard (block stray .md)",
            "anvil.json",
            md_on,
        ));
        let sup_on = policy
            .as_ref()
            .is_some_and(|p| p.comment_guard.forbid_suppressions);
        rows.push(bool_row(
            ToggleId::ForbidSuppressions,
            "Forbid lint/type suppressions",
            "anvil.json",
            sup_on,
        ));
        let skip_on = policy
            .as_ref()
            .is_some_and(|p| p.comment_guard.forbid_skipped_tests);
        rows.push(bool_row(
            ToggleId::ForbidSkippedTests,
            "Forbid skipped tests",
            "anvil.json",
            skip_on,
        ));
        let inline_on = policy
            .as_ref()
            .is_some_and(|p| p.comment_guard.forbid_inline_comments);
        rows.push(bool_row(
            ToggleId::ForbidInlineComments,
            "Forbid non-whitelisted inline comments",
            "anvil.json",
            inline_on,
        ));
        let guarded_on = policy
            .as_ref()
            .is_none_or(|p| p.trust_zones.allow_auto_approve_guarded);
        rows.push(bool_row(
            ToggleId::AutoApproveGuarded,
            "Allow auto-approve on guarded_paths",
            "anvil.json",
            guarded_on,
        ));

        rows.push(bool_row(
            ToggleId::AutoEnqueueReview,
            "Auto-enqueue review on commit",
            "REVIEW.md",
            review_cfg.auto_enqueue_on_commit,
        ));
        rows.push(bool_row(
            ToggleId::AutoRunWorker,
            "Auto-run headless review worker",
            ".anvil/worker.json",
            worker_cfg.auto_run_worker,
        ));
        for preset in BUILTIN_AGENT_PRESET_NAMES {
            let active = worker_cfg.panel_agents.iter().any(|a| a.name == *preset);
            rows.push(bool_row(
                ToggleId::PanelPreset((*preset).to_string()),
                &format!("Panel reviewer preset: {preset}"),
                ".anvil/worker.json",
                active,
            ));
        }

        rows.push(ToggleRow {
            id: ToggleId::GitHooksCore,
            label: "Git hooks (pre-commit + post-commit)".to_string(),
            source: ".git/hooks/",
            value: if hooks.core_installed() {
                "INSTALLED".to_string()
            } else {
                "OFF".to_string()
            },
            enabled_style: hooks.core_installed(),
        });
        rows.push(ToggleRow {
            id: ToggleId::GitHookPrePush,
            label: "Git pre-push verification gate".to_string(),
            source: ".git/hooks/",
            value: if hooks.pre_push {
                "INSTALLED".to_string()
            } else {
                "OFF".to_string()
            },
            enabled_style: hooks.pre_push,
        });

        for name in REPO_MCP_SERVERS {
            let enabled = mcp_states.iter().any(|(k, on)| k == name && *on);
            rows.push(ToggleRow {
                id: ToggleId::RepoMcp(name.to_string()),
                label: format!("Repo MCP server: {name}"),
                source: ".agents/mcp_config.json",
                value: if enabled {
                    "ENABLED".to_string()
                } else {
                    "DISABLED".to_string()
                },
                enabled_style: enabled,
            });
        }

        let plugin_mcp = plugin.as_ref().is_some_and(|p| p.mcp_enabled);
        let plugin_installed = plugin.as_ref().is_some_and(|p| p.installed);
        rows.push(ToggleRow {
            id: ToggleId::GlobalPluginMcp,
            label: "Global plugin MCP (--with-mcp)".to_string(),
            source: "~/.gemini/config/plugins/anvil",
            value: if !plugin_installed {
                "NOT INSTALLED (Enable)".to_string()
            } else if plugin_mcp {
                "ENABLED".to_string()
            } else {
                "DISABLED".to_string()
            },
            enabled_style: plugin_installed && plugin_mcp,
        });

        Self { selected: 0, rows }
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.rows.is_empty() {
            self.selected = 0;
            return;
        }
        let next = self.selected.saturating_add_signed(delta);
        if delta < 0 && self.selected > 0 || delta > 0 && next < self.rows.len() {
            self.selected = next;
        }
    }

    pub fn toggle_selected(
        &mut self,
        workspace_root: &Path,
        plugin_dir_override: Option<&Path>,
    ) -> Result<String> {
        let Some(row) = self.rows.get(self.selected).cloned() else {
            return Ok("No toggle selected.".to_string());
        };
        let keep_idx = self.selected;
        let msg = apply_toggle(workspace_root, plugin_dir_override, &row.id)?;
        *self = Self::load(workspace_root, plugin_dir_override);
        self.selected = keep_idx.min(self.rows.len().saturating_sub(1));
        Ok(msg)
    }
}

fn bool_row(id: ToggleId, label: &str, source: &'static str, on: bool) -> ToggleRow {
    ToggleRow {
        id,
        label: label.to_string(),
        source,
        value: if on {
            "ON".to_string()
        } else {
            "OFF".to_string()
        },
        enabled_style: on,
    }
}

fn apply_toggle(
    workspace_root: &Path,
    plugin_dir_override: Option<&Path>,
    id: &ToggleId,
) -> Result<String> {
    match id {
        ToggleId::StopHookMode => {
            let p = update_repo_policy(workspace_root, |pol| {
                pol.stop_hook.mode = match pol.stop_hook.mode {
                    StopHookMode::Off => StopHookMode::Policy,
                    StopHookMode::Policy => StopHookMode::Verify,
                    StopHookMode::Verify => StopHookMode::Off,
                };
                Ok(())
            })?;
            Ok(format!("stop_hook.mode -> {}", p.stop_hook.mode))
        }
        ToggleId::StopHookProfile => {
            let p = update_repo_policy(workspace_root, |pol| {
                pol.stop_hook.profile = match pol.stop_hook.profile {
                    VerifyProfile::Quick => VerifyProfile::Standard,
                    VerifyProfile::Standard => VerifyProfile::Release,
                    VerifyProfile::Release => VerifyProfile::Quick,
                };
                Ok(())
            })?;
            Ok(format!("stop_hook.profile -> {}", p.stop_hook.profile))
        }
        ToggleId::MarkdownGuard => {
            let p = update_repo_policy(workspace_root, |pol| {
                pol.markdown_guard.enabled = !pol.markdown_guard.enabled;
                Ok(())
            })?;
            Ok(format!(
                "markdown_guard.enabled -> {}",
                p.markdown_guard.enabled
            ))
        }
        ToggleId::ForbidSuppressions => {
            let p = update_repo_policy(workspace_root, |pol| {
                pol.comment_guard.forbid_suppressions = !pol.comment_guard.forbid_suppressions;
                Ok(())
            })?;
            Ok(format!(
                "comment_guard.forbid_suppressions -> {}",
                p.comment_guard.forbid_suppressions
            ))
        }
        ToggleId::ForbidSkippedTests => {
            let p = update_repo_policy(workspace_root, |pol| {
                pol.comment_guard.forbid_skipped_tests = !pol.comment_guard.forbid_skipped_tests;
                Ok(())
            })?;
            Ok(format!(
                "comment_guard.forbid_skipped_tests -> {}",
                p.comment_guard.forbid_skipped_tests
            ))
        }
        ToggleId::ForbidInlineComments => {
            let p = update_repo_policy(workspace_root, |pol| {
                pol.comment_guard.forbid_inline_comments =
                    !pol.comment_guard.forbid_inline_comments;
                Ok(())
            })?;
            Ok(format!(
                "comment_guard.forbid_inline_comments -> {}",
                p.comment_guard.forbid_inline_comments
            ))
        }
        ToggleId::AutoApproveGuarded => {
            let p = update_repo_policy(workspace_root, |pol| {
                pol.trust_zones.allow_auto_approve_guarded =
                    !pol.trust_zones.allow_auto_approve_guarded;
                Ok(())
            })?;
            Ok(format!(
                "trust_zones.allow_auto_approve_guarded -> {}",
                p.trust_zones.allow_auto_approve_guarded
            ))
        }
        ToggleId::AutoEnqueueReview => {
            let (cur, _) = load_review_config(workspace_root)?;
            let next = set_review_auto_enqueue(workspace_root, !cur.auto_enqueue_on_commit)?;
            Ok(format!(
                "REVIEW.md auto_enqueue_on_commit -> {}",
                next.auto_enqueue_on_commit
            ))
        }
        ToggleId::AutoRunWorker => {
            let mut cfg = load_worker_config(workspace_root)?;
            cfg.auto_run_worker = !cfg.auto_run_worker;
            save_worker_config(workspace_root, &cfg)?;
            Ok(format!(
                ".anvil/worker.json auto_run_worker -> {}",
                cfg.auto_run_worker
            ))
        }
        ToggleId::PanelPreset(preset) => {
            let mut cfg = load_worker_config(workspace_root)?;
            let existed = cfg.panel_agents.iter().any(|a| a.name == *preset);
            if existed {
                cfg.panel_agents.retain(|a| a.name != *preset);
            } else if let Some(spec) = builtin_agent_preset(preset) {
                cfg.panel_agents.push(spec);
            }
            save_worker_config(workspace_root, &cfg)?;
            Ok(if existed {
                format!("Removed `{preset}` from .anvil/worker.json panel_agents")
            } else {
                format!("Added `{preset}` to .anvil/worker.json panel_agents")
            })
        }
        ToggleId::GitHooksCore => {
            let mut hs = HooksState::load(workspace_root);
            hs.selected = 0;
            hs.toggle_selected(workspace_root)
        }
        ToggleId::GitHookPrePush => {
            let mut hs = HooksState::load(workspace_root);
            hs.selected = 1;
            hs.toggle_selected(workspace_root)
        }
        ToggleId::RepoMcp(server) => {
            let enabled = toggle_repo_mcp_server(workspace_root, server)?;
            Ok(format!(
                ".agents/mcp_config.json `{server}` -> {} (reload Antigravity MCP to apply)",
                if enabled { "enabled" } else { "disabled" }
            ))
        }
        ToggleId::GlobalPluginMcp => {
            let cur = plugin_status(plugin_dir_override)?;
            let next = !cur.mcp_enabled;
            plugin_install(plugin_dir_override, None, next)?;
            Ok(format!(
                "Global plugin MCP -> {} (reload Antigravity MCP to apply)",
                if next { "enabled" } else { "disabled" }
            ))
        }
    }
}

fn read_repo_mcp_states(workspace_root: &Path) -> Vec<(String, bool)> {
    let path = workspace_root.join(MCP_CONFIG_REL);
    let Ok(Some(raw)) = read_bounded_file(&path, MAX_MCP_CONFIG_BYTES, MCP_CONFIG_REL) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(servers) = val.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    REPO_MCP_SERVERS
        .iter()
        .filter_map(|name| {
            servers.get(*name).map(|entry| {
                let disabled = entry
                    .get("disabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                ((*name).to_string(), !disabled)
            })
        })
        .collect()
}

fn default_mcp_entry(name: &str) -> Value {
    let mut args = vec!["mcp", "--workspace", "."];
    match name {
        "anvil-readonly" => args.push("--read-only"),
        "anvil-reviewer" => args.push("--reviewer"),
        _ => {}
    }
    let mut obj = Map::new();
    obj.insert("command".to_string(), json!("anvil"));
    obj.insert("args".to_string(), json!(args));
    if name == "anvil" {
        obj.insert("env".to_string(), json!({ "RUST_LOG": "warn" }));
    } else {
        obj.insert("disabled".to_string(), json!(true));
    }
    Value::Object(obj)
}

fn toggle_repo_mcp_server(workspace_root: &Path, server: &str) -> Result<bool> {
    let path = workspace_root.join(MCP_CONFIG_REL);
    let mut root_val = match read_bounded_file(&path, MAX_MCP_CONFIG_BYTES, MCP_CONFIG_REL)? {
        Some(raw) => serde_json::from_str::<Value>(&raw)
            .with_context(|| format!("invalid JSON in {MCP_CONFIG_REL}"))?,
        None => {
            let mut servers = Map::new();
            for name in REPO_MCP_SERVERS {
                servers.insert(name.to_string(), default_mcp_entry(name));
            }
            json!({ "mcpServers": servers })
        }
    };

    let root_obj = root_val
        .as_object_mut()
        .context(".agents/mcp_config.json must be a JSON object")?;
    let servers = root_obj
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .context("mcpServers must be a JSON object")?;

    let entry = servers
        .entry(server.to_string())
        .or_insert_with(|| default_mcp_entry(server));
    let entry_obj = entry
        .as_object_mut()
        .with_context(|| format!("mcpServers.{server} must be a JSON object"))?;

    let was_disabled = entry_obj
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let next_enabled = was_disabled;
    if next_enabled {
        entry_obj.remove("disabled");
    } else {
        entry_obj.insert("disabled".to_string(), Value::Bool(true));
    }

    let mut out = serde_json::to_string_pretty(&root_val)?;
    out.push('\n');
    write_safe_under_root(
        workspace_root,
        Path::new(MCP_CONFIG_REL),
        out.as_bytes(),
        false,
    )?;
    Ok(next_enabled)
}
