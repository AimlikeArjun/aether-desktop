//! 1-Click Antigravity Connector & Embedded Skill Installer for Aether v4.0.
//!
//! Embeds `skill/aether-desktop/SKILL.md` directly into the `Aether.exe` binary and safely
//! registers Aether's zero-key Stdio MCP server (`Aether.exe --mcp`) into Antigravity's
//! global `mcp_config.json` without disturbing any pre-existing MCP server configurations.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// Embedded `aether-desktop` Antigravity skill compiled directly into `Aether.exe`.
pub const EMBEDDED_SKILL_MD: &str = include_str!("../skill/aether-desktop/SKILL.md");

/// Canonical MCP server key registered inside `mcp_config.json`.
pub const AETHER_MCP_SERVER_KEY: &str = "aether";

/// Summary returned after connecting Aether v4.0 to Antigravity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectReport {
    pub exe_path: PathBuf,
    pub primary_config_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_config_path: Option<PathBuf>,
    pub updated_config_paths: Vec<PathBuf>,
    pub skill_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_skill_path: Option<PathBuf>,
    pub preserved_servers: usize,
    pub summary: String,
}

impl fmt::Display for ConnectReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.summary)
    }
}

/// Resolve the active user home directory, honoring `AETHER_HOME_OVERRIDE` when set.
pub fn resolve_home_dir() -> Result<PathBuf, String> {
    if let Ok(override_dir) = std::env::var("AETHER_HOME_OVERRIDE") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    if let Some(home) = dirs::home_dir() {
        return Ok(home);
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.trim().is_empty() {
            return Ok(PathBuf::from(profile));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return Ok(PathBuf::from(home));
        }
    }
    Err("Could not determine user home directory".to_string())
}

/// Register `Aether.exe --mcp` in Antigravity's global `mcp_config.json` and install
/// the embedded `aether-desktop` `SKILL.md`.
///
/// If `exe_path` is `None`, automatically resolves `std::env::current_exe()`.
pub fn connect_antigravity(exe_path: Option<&Path>) -> Result<ConnectReport, String> {
    let home = resolve_home_dir()?;
    connect_antigravity_in_home(&home, exe_path)
}

/// Register Aether into Antigravity config paths rooted under a specific `home_dir`.
pub fn connect_antigravity_in_home(
    home_dir: &Path,
    exe_path: Option<&Path>,
) -> Result<ConnectReport, String> {
    let resolved_exe = match exe_path {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe()
            .map_err(|e| format!("Failed to detect current Aether executable path: {e}"))?,
    };
    let exe_str = normalize_exe_command_string(&resolved_exe);

    let gemini_dir = home_dir.join(".gemini");
    let primary_config_dir = gemini_dir.join("config");
    let primary_config_path = primary_config_dir.join("mcp_config.json");

    let mut updated_config_paths = Vec::with_capacity(2);
    let preserved_primary = merge_aether_mcp_entry(&primary_config_path, &exe_str)?;
    updated_config_paths.push(primary_config_path.clone());

    // Secondary Antigravity directory: update only if `<HOME>/.gemini/antigravity` exists.
    let secondary_dir = gemini_dir.join("antigravity");
    let (secondary_config_path, secondary_skill_path, preserved_secondary) =
        if secondary_dir.is_dir() {
            let sec_cfg = secondary_dir.join("mcp_config.json");
            let preserved = merge_aether_mcp_entry(&sec_cfg, &exe_str)?;
            updated_config_paths.push(sec_cfg.clone());

            let sec_skill = secondary_dir
                .join("skills")
                .join("aether-desktop")
                .join("SKILL.md");
            write_file_atomic(&sec_skill, EMBEDDED_SKILL_MD.as_bytes())?;
            (Some(sec_cfg), Some(sec_skill), preserved)
        } else {
            (None, None, 0)
        };

    // Always install embedded SKILL.md into `<HOME>/.gemini/config/skills/aether-desktop/SKILL.md`.
    let skill_path = primary_config_dir
        .join("skills")
        .join("aether-desktop")
        .join("SKILL.md");
    write_file_atomic(&skill_path, EMBEDDED_SKILL_MD.as_bytes())?;

    let preserved_servers = preserved_primary.max(preserved_secondary);
    let summary = format!(
        "Connected Aether v4.0 MCP (`{} --mcp`) in {} config file(s) (preserved {} existing server(s)) and installed skill to {}",
        exe_str,
        updated_config_paths.len(),
        preserved_servers,
        skill_path.display()
    );

    Ok(ConnectReport {
        exe_path: resolved_exe,
        primary_config_path,
        secondary_config_path,
        updated_config_paths,
        skill_path,
        secondary_skill_path,
        preserved_servers,
        summary,
    })
}

/// Check whether `"aether"` is currently registered in the user's Antigravity `mcp_config.json`.
pub fn is_antigravity_connected() -> bool {
    let Ok(home) = resolve_home_dir() else {
        return false;
    };
    is_antigravity_connected_in_home(&home)
}

/// Check whether `"aether"` is registered in `mcp_config.json` under `home_dir`.
pub fn is_antigravity_connected_in_home(home_dir: &Path) -> bool {
    let primary = home_dir
        .join(".gemini")
        .join("config")
        .join("mcp_config.json");
    if config_has_aether_entry(&primary) {
        return true;
    }
    let secondary = home_dir
        .join(".gemini")
        .join("antigravity")
        .join("mcp_config.json");
    config_has_aether_entry(&secondary)
}

fn config_has_aether_entry(config_path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(config_path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    val.get("mcpServers")
        .and_then(Value::as_object)
        .and_then(|servers| servers.get(AETHER_MCP_SERVER_KEY))
        .and_then(Value::as_object)
        .and_then(|entry| entry.get("command"))
        .and_then(Value::as_str)
        .map(|cmd| !cmd.trim().is_empty())
        .unwrap_or(false)
}

/// Strip Windows extended-length verbatim prefix (`\\?\`) if returned by `current_exe()`,
/// keeping clean standard paths in `mcp_config.json`.
fn normalize_exe_command_string(path: &Path) -> String {
    let raw = path.to_string_lossy().to_string();
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        raw
    }
}

/// Merge `"aether": {"command": exe_str, "args": ["--mcp"]}` into `config_path`,
/// preserving all other MCP servers and top-level JSON fields.
///
/// Returns the count of pre-existing non-`aether` MCP servers preserved.
fn merge_aether_mcp_entry(config_path: &Path, exe_str: &str) -> Result<usize, String> {
    let mut root_map: Map<String, Value> = if config_path.exists() {
        let content = fs::read_to_string(config_path).map_err(|e| {
            format!(
                "Failed reading existing MCP config {}: {e}",
                config_path.display()
            )
        })?;
        let trimmed = content.trim();
        if trimmed.is_empty() {
            Map::new()
        } else {
            let parsed: Value = serde_json::from_str(trimmed).map_err(|e| {
                format!(
                    "Existing MCP config {} contains invalid JSON ({e}); refusing to overwrite",
                    config_path.display()
                )
            })?;
            match parsed {
                Value::Object(map) => map,
                _ => {
                    return Err(format!(
                        "Existing MCP config {} root must be a JSON object",
                        config_path.display()
                    ));
                }
            }
        }
    } else {
        Map::new()
    };

    let servers_val = root_map
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));

    let servers_obj = servers_val.as_object_mut().ok_or_else(|| {
        format!(
            "`mcpServers` in {} is not a JSON object",
            config_path.display()
        )
    })?;

    let preserved_other_servers = servers_obj
        .keys()
        .filter(|k| k.as_str() != AETHER_MCP_SERVER_KEY)
        .count();

    servers_obj.insert(
        AETHER_MCP_SERVER_KEY.to_string(),
        json!({
            "command": exe_str,
            "args": ["--mcp"]
        }),
    );

    let mut serialized = serde_json::to_string_pretty(&Value::Object(root_map))
        .map_err(|e| format!("Failed serializing MCP config JSON: {e}"))?;
    serialized.push('\n');

    write_file_atomic(config_path, serialized.as_bytes())?;
    Ok(preserved_other_servers)
}

/// Write `bytes` to `target` safely by writing a sibling temporary file first,
/// creating parent directories as needed.
fn write_file_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed creating parent directory {}: {e}",
                parent.display()
            )
        })?;
    }

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("aether.tmp");
    let tmp_path = target.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));

    fs::write(&tmp_path, bytes)
        .map_err(|e| format!("Failed writing temp file {}: {e}", tmp_path.display()))?;

    if let Err(_rename_err) = fs::rename(&tmp_path, target) {
        // Fallback on Windows filesystems if atomic overwrite across locks is denied
        fs::write(target, bytes)
            .map_err(|e| format!("Failed writing {}: {e}", target.display()))?;
        let _ = fs::remove_file(&tmp_path);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    struct TempHome {
        path: PathBuf,
    }

    impl TempHome {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("aether-installer-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).expect("create temp home");
            Self { path }
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn fresh_connect_creates_primary_mcp_config_and_skill() {
        let tmp = TempHome::new();
        assert!(!is_antigravity_connected_in_home(&tmp.path));

        let fake_exe = PathBuf::from(r"C:\Users\Dev\AppData\Local\Aether\Aether.exe");
        let report = connect_antigravity_in_home(&tmp.path, Some(&fake_exe))
            .expect("connect_antigravity should succeed");

        assert!(is_antigravity_connected_in_home(&tmp.path));
        assert_eq!(report.preserved_servers, 0);
        assert_eq!(report.updated_config_paths.len(), 1);
        assert!(report.secondary_config_path.is_none());

        // Verify primary mcp_config.json structure
        let cfg_raw = fs::read_to_string(&report.primary_config_path).unwrap();
        let cfg_json: Value = serde_json::from_str(&cfg_raw).unwrap();
        assert_eq!(
            cfg_json["mcpServers"]["aether"]["command"],
            r"C:\Users\Dev\AppData\Local\Aether\Aether.exe"
        );
        assert_eq!(cfg_json["mcpServers"]["aether"]["args"], json!(["--mcp"]));

        // Verify embedded SKILL.md was written identically
        let installed_skill = fs::read_to_string(&report.skill_path).unwrap();
        assert_eq!(installed_skill, EMBEDDED_SKILL_MD);
        assert!(installed_skill.contains("name: aether-desktop"));
        assert!(installed_skill.contains("aether_swarm_run"));
        assert!(installed_skill.contains("skydive"));
        assert!(installed_skill.contains("burst"));
        assert!(installed_skill.contains("team"));
    }

    #[test]
    fn connect_preserves_existing_mcp_servers_and_updates_secondary_antigravity_dir() {
        let tmp = TempHome::new();
        let primary_dir = tmp.path.join(".gemini").join("config");
        let secondary_dir = tmp.path.join(".gemini").join("antigravity");
        fs::create_dir_all(&primary_dir).unwrap();
        fs::create_dir_all(&secondary_dir).unwrap();

        let primary_cfg = primary_dir.join("mcp_config.json");
        fs::write(
            &primary_cfg,
            serde_json::to_string_pretty(&json!({
                "theme": "obsidian",
                "mcpServers": {
                    "github": {
                        "command": "gh-mcp",
                        "args": ["serve"]
                    },
                    "supabase": {
                        "command": "npx",
                        "args": ["-y", "@supabase/mcp-server"]
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let secondary_cfg = secondary_dir.join("mcp_config.json");
        fs::write(
            &secondary_cfg,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "filesystem": {
                        "command": "fs-mcp",
                        "args": []
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let fake_exe = PathBuf::from(r"\\?\C:\Program Files\Aether\Aether.exe");
        let report = connect_antigravity_in_home(&tmp.path, Some(&fake_exe))
            .expect("merge into existing configs");

        assert_eq!(report.preserved_servers, 2);
        assert_eq!(report.updated_config_paths.len(), 2);
        assert!(report.secondary_config_path.is_some());
        assert!(report.secondary_skill_path.as_ref().unwrap().is_file());

        // Primary preserved github, supabase, and top-level theme, and stripped `\\?\`
        let p_val: Value =
            serde_json::from_str(&fs::read_to_string(&primary_cfg).unwrap()).unwrap();
        assert_eq!(p_val["theme"], "obsidian");
        assert_eq!(p_val["mcpServers"]["github"]["command"], "gh-mcp");
        assert_eq!(p_val["mcpServers"]["supabase"]["command"], "npx");
        assert_eq!(
            p_val["mcpServers"]["aether"]["command"],
            r"C:\Program Files\Aether\Aether.exe"
        );
        assert_eq!(p_val["mcpServers"]["aether"]["args"], json!(["--mcp"]));

        // Secondary preserved filesystem and added aether
        let s_val: Value =
            serde_json::from_str(&fs::read_to_string(&secondary_cfg).unwrap()).unwrap();
        assert_eq!(s_val["mcpServers"]["filesystem"]["command"], "fs-mcp");
        assert_eq!(
            s_val["mcpServers"]["aether"]["command"],
            r"C:\Program Files\Aether\Aether.exe"
        );
    }

    #[test]
    fn refuses_to_clobber_corrupt_mcp_config_json() {
        let tmp = TempHome::new();
        let primary_dir = tmp.path.join(".gemini").join("config");
        fs::create_dir_all(&primary_dir).unwrap();
        let primary_cfg = primary_dir.join("mcp_config.json");
        fs::write(&primary_cfg, "{ broken json").unwrap();

        let err = connect_antigravity_in_home(&tmp.path, Some(Path::new("Aether.exe")))
            .expect_err("corrupt JSON must return Err rather than wiping user config");
        assert!(err.contains("invalid JSON"));
        assert_eq!(fs::read_to_string(&primary_cfg).unwrap(), "{ broken json");
    }
}
