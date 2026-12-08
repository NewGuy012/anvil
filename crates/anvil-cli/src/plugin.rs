use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anvil_intent::{
    read_bounded_file, reject_if_symlink, shell_quote_posix, write_safe_under_root,
};
use anvil_review::CORE_SKILLS;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const PLUGIN_NAME: &str = "anvil";
const PLUGIN_LOGO_BYTES: &[u8] = include_bytes!("../../../docs/assets/anvil-logo.jpg");

/// Result of `anvil plugin install`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInstallReport {
    pub plugin_dir: String,
    pub anvil_bin: String,
    pub version: String,
    pub hooks_configured: bool,
    pub mcp_enabled: bool,
    pub skills: Vec<String>,
    pub files_written: Vec<String>,
}

/// Result of `anvil plugin status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginStatusReport {
    pub installed: bool,
    pub plugin_dir: String,
    pub installed_version: Option<String>,
    pub current_version: String,
    pub current_bin: Option<String>,
    pub hooks_configured: bool,
    pub hook_bin: Option<String>,
    pub hook_bin_exists: bool,
    pub hook_bin_matches_current: bool,
    pub hooks_healthy: bool,
    pub mcp_enabled: bool,
    pub skills: Vec<String>,
}

/// Result of `anvil plugin uninstall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginUninstallReport {
    pub removed: bool,
    pub plugin_dir: String,
}

/// Resolves the target Antigravity plugin directory (`--dir` or `~/.gemini/config/plugins/anvil`).
pub fn resolve_plugin_dir(override_dir: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = override_dir {
        return Ok(dir.to_path_buf());
    }
    let home = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .context("HOME is not set; pass --dir to specify the Antigravity plugin directory")?;
    Ok(PathBuf::from(home)
        .join(".gemini")
        .join("config")
        .join("plugins")
        .join(PLUGIN_NAME))
}

fn resolve_anvil_binary(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    let exe = env::current_exe().context("failed to locate current anvil executable")?;
    Ok(fs::canonicalize(&exe).unwrap_or(exe))
}

/// Installs or updates the global Antigravity `anvil` plugin bundle.
pub fn plugin_install(
    override_dir: Option<&Path>,
    explicit_bin: Option<&Path>,
    with_mcp: bool,
) -> Result<PluginInstallReport> {
    let dir = resolve_plugin_dir(override_dir)?;
    reject_if_symlink(&dir, "plugin directory")?;
    fs::create_dir_all(&dir)?;

    let bin_path = resolve_anvil_binary(explicit_bin)?;
    let bin_str = bin_path.display().to_string();
    let quoted_bin = shell_quote_posix(&bin_str)?;
    let version = env!("CARGO_PKG_VERSION").to_string();

    let manifest = json!({
        "name": PLUGIN_NAME,
        "displayName": "Anvil",
        "description": "Zero-ceremony guardrails for Antigravity: inline destructive-Git confirmation, fast anvil.json policy & anti-tautology Stop checks, and on-demand /verify, /code-review, and /pr-bundle skills.",
        "version": version,
        "logo": "assets/anvil-logo.jpg",
        "suggestedPrompts": [
            "Run /verify on this repository and report verified facts",
            "Run /code-review on my current branch changes",
            "Build a clean /pr-bundle summary for this branch"
        ]
    });

    let hooks = json!({
        "anvil-guard": {
            "PreToolUse": [
                {
                    "matcher": "run_command",
                    "hooks": [{
                        "type": "command",
                        "command": format!("{quoted_bin} hook pre-tool-use"),
                        "timeout": 10
                    }]
                },
                {
                    "matcher": "edit_file|write_file|write_to_file|replace_file_content|multi_replace_file_content",
                    "hooks": [{
                        "type": "command",
                        "command": format!("{quoted_bin} hook pre-tool-use"),
                        "timeout": 10
                    }]
                }
            ],
            "Stop": [{
                "type": "command",
                "command": format!("{quoted_bin} hook stop"),
                "timeout": 120
            }]
        }
    });

    let mut files_written = Vec::new();
    let write_rel = |rel: &str, bytes: &[u8], files: &mut Vec<String>| -> Result<()> {
        write_safe_under_root(&dir, Path::new(rel), bytes, false)?;
        files.push(rel.to_string());
        Ok(())
    };

    write_rel(
        "plugin.json",
        serde_json::to_string_pretty(&manifest)?.as_bytes(),
        &mut files_written,
    )?;
    write_rel(
        "assets/anvil-logo.jpg",
        PLUGIN_LOGO_BYTES,
        &mut files_written,
    )?;
    write_rel(
        "hooks.json",
        serde_json::to_string_pretty(&hooks)?.as_bytes(),
        &mut files_written,
    )?;

    let mut skills = Vec::new();
    for (name, content) in CORE_SKILLS {
        let rel = format!("skills/{name}/SKILL.md");
        write_rel(&rel, content.as_bytes(), &mut files_written)?;
        skills.push((*name).to_string());
    }

    let mcp_path = dir.join("mcp_config.json");
    if with_mcp {
        let mcp = json!({
            "mcpServers": {
                "anvil": {
                    "command": bin_str,
                    "args": ["mcp", "--workspace", "."],
                    "env": { "RUST_LOG": "warn" }
                }
            }
        });
        write_rel(
            "mcp_config.json",
            serde_json::to_string_pretty(&mcp)?.as_bytes(),
            &mut files_written,
        )?;
    } else if reject_if_symlink(&mcp_path, "mcp_config.json")?.is_some() {
        fs::remove_file(&mcp_path)?;
    }

    Ok(PluginInstallReport {
        plugin_dir: dir.display().to_string(),
        anvil_bin: bin_str,
        version,
        hooks_configured: true,
        mcp_enabled: with_mcp,
        skills,
        files_written,
    })
}

#[derive(Default)]
struct HooksHealth {
    configured: bool,
    hook_bin: Option<String>,
    bin_exists: bool,
    bin_matches_current: bool,
    healthy: bool,
}

fn unquote_first_posix_token(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    let mut tok = String::new();
    let mut chars = trimmed.chars();
    while let Some(c) = chars.next() {
        if c.is_ascii_whitespace() {
            break;
        }
        match c {
            '\'' => loop {
                match chars.next() {
                    Some('\'') => break,
                    Some(ch) => tok.push(ch),
                    None => return None,
                }
            },
            '"' => loop {
                match chars.next() {
                    Some('"') => break,
                    Some('\\') => match chars.next() {
                        Some(esc @ ('"' | '\\' | '$' | '`')) => tok.push(esc),
                        Some(other) => {
                            tok.push('\\');
                            tok.push(other);
                        }
                        None => return None,
                    },
                    Some(ch) => tok.push(ch),
                    None => return None,
                }
            },
            '\\' => {
                tok.push(chars.next()?);
            }
            other => tok.push(other),
        }
    }
    (!tok.is_empty()).then_some(tok)
}

fn binary_exists(bin: &str) -> bool {
    if bin.is_empty() || bin.contains('\0') {
        return false;
    }
    if bin.contains(['/', '\\']) {
        return fs::metadata(Path::new(bin)).is_ok_and(|m| m.is_file());
    }
    env::var_os("PATH")
        .map(|paths| {
            env::split_paths(&paths)
                .any(|dir| fs::metadata(dir.join(bin)).is_ok_and(|m| m.is_file()))
        })
        .unwrap_or(false)
}

fn paths_match(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

fn inspect_hooks_health(hooks_path: &Path, current_bin: Option<&Path>) -> HooksHealth {
    let Ok(Some(raw)) = read_bounded_file(hooks_path, 64 * 1024, "hooks.json") else {
        return HooksHealth::default();
    };
    let mut health = HooksHealth {
        configured: true,
        ..Default::default()
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return health;
    };
    let Some(guard) = val.get("anvil-guard").and_then(Value::as_object) else {
        return health;
    };

    let mut commands = Vec::new();
    let mut pre_count = 0usize;
    if let Some(pre) = guard.get("PreToolUse").and_then(Value::as_array) {
        for matcher in pre {
            let Some(hooks) = matcher.get("hooks").and_then(Value::as_array) else {
                return health;
            };
            for h in hooks {
                let Some(cmd) = h.get("command").and_then(Value::as_str) else {
                    return health;
                };
                pre_count += 1;
                commands.push(cmd);
            }
        }
    }
    let mut stop_count = 0usize;
    if let Some(stop) = guard.get("Stop").and_then(Value::as_array) {
        for h in stop {
            let Some(cmd) = h.get("command").and_then(Value::as_str) else {
                return health;
            };
            stop_count += 1;
            commands.push(cmd);
        }
    }
    if pre_count == 0 || stop_count == 0 {
        return health;
    }

    let mut bins = Vec::with_capacity(commands.len());
    for cmd in commands {
        match unquote_first_posix_token(cmd) {
            Some(b) => bins.push(b),
            None => return health,
        }
    }
    let first = &bins[0];
    let all_same = bins.iter().all(|b| b == first);
    health.hook_bin = Some(first.clone());
    health.bin_exists = bins.iter().all(|b| binary_exists(b));
    health.bin_matches_current =
        all_same && current_bin.is_some_and(|cur| paths_match(Path::new(first), cur));
    health.healthy = all_same && health.bin_exists;
    health
}

/// Inspects the installation status of the global Antigravity `anvil` plugin.
pub fn plugin_status(override_dir: Option<&Path>) -> Result<PluginStatusReport> {
    let dir = resolve_plugin_dir(override_dir)?;
    let current_version = env!("CARGO_PKG_VERSION").to_string();
    let current_bin_path = resolve_anvil_binary(None).ok();
    let current_bin = current_bin_path.as_ref().map(|p| p.display().to_string());
    let not_installed = || PluginStatusReport {
        installed: false,
        plugin_dir: dir.display().to_string(),
        installed_version: None,
        current_version: current_version.clone(),
        current_bin: current_bin.clone(),
        hooks_configured: false,
        hook_bin: None,
        hook_bin_exists: false,
        hook_bin_matches_current: false,
        hooks_healthy: false,
        mcp_enabled: false,
        skills: Vec::new(),
    };

    if reject_if_symlink(&dir, "plugin directory")?.is_none() || !dir.is_dir() {
        return Ok(not_installed());
    }

    let manifest_raw = read_bounded_file(&dir.join("plugin.json"), 64 * 1024, "plugin.json")?;
    let Some(raw) = manifest_raw else {
        return Ok(not_installed());
    };
    let parsed: Value = serde_json::from_str(&raw).context("invalid plugin.json")?;
    let installed_version = parsed
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string);
    let hooks = inspect_hooks_health(&dir.join("hooks.json"), current_bin_path.as_deref());
    let mcp_enabled = dir.join("mcp_config.json").is_file();

    let mut skills = Vec::new();
    let skills_dir = dir.join("skills");
    if skills_dir.is_dir() {
        for entry in fs::read_dir(&skills_dir)? {
            let entry = entry?;
            if entry.path().join("SKILL.md").is_file() {
                skills.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        skills.sort();
    }

    Ok(PluginStatusReport {
        installed: true,
        plugin_dir: dir.display().to_string(),
        installed_version,
        current_version,
        current_bin,
        hooks_configured: hooks.configured,
        hook_bin: hooks.hook_bin,
        hook_bin_exists: hooks.bin_exists,
        hook_bin_matches_current: hooks.bin_matches_current,
        hooks_healthy: hooks.healthy,
        mcp_enabled,
        skills,
    })
}

/// Safely removes the installed `anvil` Antigravity plugin directory after validating ownership.
pub fn plugin_uninstall(override_dir: Option<&Path>) -> Result<PluginUninstallReport> {
    let dir = resolve_plugin_dir(override_dir)?;
    if reject_if_symlink(&dir, "plugin directory")?.is_none() {
        return Ok(PluginUninstallReport {
            removed: false,
            plugin_dir: dir.display().to_string(),
        });
    }
    let manifest_path = dir.join("plugin.json");
    let Some(raw) = read_bounded_file(&manifest_path, 64 * 1024, "plugin.json")? else {
        bail!(
            "refusing to remove '{}': missing plugin.json belonging to '{PLUGIN_NAME}'",
            dir.display()
        );
    };
    let parsed: Value = serde_json::from_str(&raw).context("invalid plugin.json")?;
    if parsed.get("name").and_then(Value::as_str) != Some(PLUGIN_NAME) {
        bail!(
            "refusing to remove '{}': plugin.json name is not '{PLUGIN_NAME}'",
            dir.display()
        );
    }
    fs::remove_dir_all(&dir)?;
    Ok(PluginUninstallReport {
        removed: true,
        plugin_dir: dir.display().to_string(),
    })
}
