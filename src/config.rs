//! Persistent atomic configuration store for Aether v4.0 (`%APPDATA%\Aether\config.json`
//! on Windows, `~/.config/aether/config.json` on Linux/macOS).
//!
//! Stores the user's selected [`OperatingMode`] (default [`OperatingMode::Skydive`]),
//! movable Prompt Bar screen coordinates, custom Quick Drawer tasks, and zero-cost
//! Live Voice Push-to-Talk settings.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::protocol::{builtin_quick_tasks, LiveProvider, OperatingMode, PaceMode, QuickTask};

/// Maximum number of user-created custom Quick Drawer tasks persisted in `config.json`.
pub const MAX_CUSTOM_TASKS: usize = 64;

/// Default Push-to-Talk shortcut matching Freefall (`Ctrl+Space`).
pub const DEFAULT_PTT_HOTKEY: &str = "Ctrl+Space";

/// Default adaptive desktop video feed frame rate (frames per second) for Live Stream.
pub const DEFAULT_LIVE_FPS: u8 = 2;

fn default_true() -> bool {
    true
}

fn default_false() -> bool {
    false
}

fn default_live_fps() -> u8 {
    DEFAULT_LIVE_FPS
}

fn default_ptt_hotkey() -> String {
    DEFAULT_PTT_HOTKEY.to_string()
}

/// Resolve the canonical OS configuration file path for Aether v6.0:
/// - Explicit `AETHER_CONFIG_PATH` override if set and non-empty
/// - Windows: `%APPDATA%\Aether\config.json`
/// - Unix/macOS: `~/.config/aether/config.json`
pub fn default_config_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("AETHER_CONFIG_PATH") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let trimmed = appdata.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("Aether").join("config.json");
            }
        }
        if let Some(dir) = dirs::config_dir() {
            return dir.join("Aether").join("config.json");
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(dir) = dirs::config_dir() {
            return dir.join("aether").join("config.json");
        }
        if let Some(home) = dirs::home_dir() {
            return home.join(".config").join("aether").join("config.json");
        }
    }

    std::env::temp_dir().join("aether").join("config.json")
}

fn slugify_task_id(raw: &str) -> String {
    let mut slug = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        format!("task-{}", &Uuid::new_v4().simple().to_string()[..8])
    } else {
        trimmed.chars().take(40).collect()
    }
}

fn is_builtin_task_id(id: &str) -> bool {
    matches!(
        id.trim().to_ascii_lowercase().as_str(),
        "youtube" | "chrome" | "github"
    )
}

/// Serializable user configuration schema stored in `config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AetherConfig {
    /// Active cursor operating mode (single-cursor `Skydive`).
    #[serde(default)]
    pub mode: OperatingMode,
    /// Skydive cursor speed preset (`Smooth`="Slow", `Fast`="Skydive" default, `Insane`="Fast").
    #[serde(default)]
    pub pace: PaceMode,
    /// Active real-time streaming provider (`GeminiLive` Free Tier default, `OpenAiRealtime`, or `AntigravityMcp`).
    #[serde(default)]
    pub live_provider: LiveProvider,
    /// Optional explicit model override (defaults to `gemini-live-1` or `gpt-4o-realtime-preview`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_model: Option<String>,
    /// Target active video feed FPS (`1..=15`, default `2` adaptive with `ChangeGate`).
    #[serde(default = "default_live_fps")]
    pub live_fps: u8,
    /// Optional Gemini API key override (prefers `GEMINI_API_KEY` env var if set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_api_key: Option<String>,
    /// Optional OpenAI API key override (prefers `OPENAI_API_KEY` env var if set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openai_api_key: Option<String>,
    /// Pause for user confirmation before sensitive actions (Send Email, Delete File, Alt+F4, etc.).
    #[serde(default = "default_true")]
    pub require_sensitive_review: bool,
    /// Last dragged `(x, y)` physical screen position of the floating Live Voice Pill.
    #[serde(default, alias = "prompt_bar_pos")]
    pub voice_pill_pos: Option<(i32, i32)>,
    /// User-defined Quick Drawer tasks appended after built-in YouTube / Chrome / GitHub cards.
    #[serde(default)]
    pub custom_tasks: Vec<QuickTask>,
    /// Whether Live Voice microphone access is allowed when started from the Main Menu.
    #[serde(default = "default_true")]
    pub voice_enabled: bool,
    /// Global Push-to-Talk shortcut chord (default `"Ctrl+Space"`).
    #[serde(default = "default_ptt_hotkey")]
    pub ptt_hotkey: String,
    /// Legacy field kept for deserialization compatibility; Live Voice always starts OFF on boot.
    #[serde(default = "default_false")]
    pub prompt_bar_visible: bool,
    /// Whether `Aether.exe --mcp` may auto-launch the GUI daemon if closed (**default `false`** so killing Aether stays killed!).
    #[serde(default = "default_false")]
    pub auto_wake_daemon: bool,
}

impl Default for AetherConfig {
    fn default() -> Self {
        Self {
            mode: OperatingMode::Skydive,
            pace: PaceMode::Fast,
            live_provider: LiveProvider::GeminiLive,
            live_model: None,
            live_fps: DEFAULT_LIVE_FPS,
            gemini_api_key: None,
            openai_api_key: None,
            require_sensitive_review: true,
            voice_pill_pos: None,
            custom_tasks: Vec::new(),
            voice_enabled: true,
            ptt_hotkey: DEFAULT_PTT_HOTKEY.to_string(),
            prompt_bar_visible: false,
            auto_wake_daemon: false,
        }
    }
}

impl AetherConfig {
    /// Load configuration from [`default_config_path()`], falling back cleanly to [`Self::default()`].
    pub fn load_or_default() -> Self {
        Self::load_from_path_or_default(&default_config_path())
    }

    /// Load configuration from an explicit file path, returning [`Self::default()`] if missing or corrupt.
    pub fn load_from_path_or_default(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(mut cfg) => {
                cfg.sanitize();
                cfg
            }
            Err(err) => {
                tracing::warn!(
                    "Invalid Aether config at {} ({err}); falling back to defaults",
                    path.display()
                );
                Self::default()
            }
        }
    }

    /// Atomically persist this configuration to [`default_config_path()`].
    pub fn save(&self) -> Result<(), String> {
        self.save_to_path(&default_config_path())
    }

    /// Atomically persist this configuration to `path` via write-temp + sync + rename.
    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        let parent = path
            .parent()
            .ok_or_else(|| format!("Config path has no parent directory: {}", path.display()))?;
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed creating config directory {}: {e}",
                parent.display()
            )
        })?;

        let serialized = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("Failed serializing AetherConfig: {e}"))?;

        let tmp_name = format!(
            ".config.json.tmp.{}.{}",
            std::process::id(),
            Uuid::new_v4().simple()
        );
        let tmp_path = parent.join(tmp_name);

        {
            let mut file = fs::File::create(&tmp_path).map_err(|e| {
                format!(
                    "Failed creating temporary config file {}: {e}",
                    tmp_path.display()
                )
            })?;
            file.write_all(&serialized).map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                format!(
                    "Failed writing temporary config file {}: {e}",
                    tmp_path.display()
                )
            })?;
            let _ = file.sync_all();
        }

        if let Err(rename_err) = fs::rename(&tmp_path, path) {
            // On Windows, `fs::rename` can fail if destination exists and is locked/read-only; retry after remove.
            let _ = fs::remove_file(path);
            if let Err(retry_err) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!(
                    "Failed atomically replacing config {} ({rename_err}; retry: {retry_err})",
                    path.display()
                ));
            }
        }

        Ok(())
    }

    /// Return the 3 built-in Quick Drawer tasks (`YouTube`, `Chrome`, `GitHub`) followed by all custom tasks.
    pub fn all_quick_tasks(&self) -> Vec<QuickTask> {
        let mut out = builtin_quick_tasks();
        out.reserve(self.custom_tasks.len());
        for task in &self.custom_tasks {
            let mut custom = task.clone();
            custom.builtin = false;
            out.push(custom);
        }
        out
    }

    fn sanitize(&mut self) {
        if self.ptt_hotkey.trim().is_empty() {
            self.ptt_hotkey = DEFAULT_PTT_HOTKEY.to_string();
        }
        self.custom_tasks.retain(|t| !t.title.trim().is_empty());
        for task in &mut self.custom_tasks {
            task.builtin = false;
            if task.id.trim().is_empty() || is_builtin_task_id(&task.id) {
                task.id = format!("{}-custom", slugify_task_id(&task.title));
            }
            if task.icon.trim().is_empty() {
                task.icon = "custom".to_string();
            }
        }
        if self.custom_tasks.len() > MAX_CUSTOM_TASKS {
            self.custom_tasks.truncate(MAX_CUSTOM_TASKS);
        }
    }
}

/// Thread-safe persistent configuration store shared across Tokio IPC, Win32 Liquid Glass UI,
/// and Live Voice threads.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: Option<PathBuf>,
    inner: Arc<RwLock<AetherConfig>>,
}

impl Default for ConfigStore {
    fn default() -> Self {
        Self::load_or_default()
    }
}

impl ConfigStore {
    /// Load configuration from [`default_config_path()`] (or initialize clean v4.0 defaults).
    pub fn load_or_default() -> Self {
        Self::load_from_path(default_config_path())
    }

    /// Load configuration from an explicit disk path (ideal for daemon startup and isolated tests).
    pub fn load_from_path(path: impl Into<PathBuf>) -> Self {
        let p = path.into();
        let cfg = AetherConfig::load_from_path_or_default(&p);
        Self {
            path: Some(p),
            inner: Arc::new(RwLock::new(cfg)),
        }
    }

    /// Create an ephemeral in-memory `ConfigStore` that does not write to disk on updates.
    pub fn new_in_memory(mut config: AetherConfig) -> Self {
        config.sanitize();
        Self {
            path: None,
            inner: Arc::new(RwLock::new(config)),
        }
    }

    fn read_guard(&self) -> RwLockReadGuard<'_, AetherConfig> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write_guard(&self) -> RwLockWriteGuard<'_, AetherConfig> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Backing file path if disk-persisted.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Clone a full snapshot of the current [`AetherConfig`].
    pub fn snapshot(&self) -> AetherConfig {
        self.read_guard().clone()
    }

    /// Atomically flush the current in-memory configuration to disk (no-op for `new_in_memory`).
    pub fn save(&self) -> Result<(), String> {
        let Some(ref path) = self.path else {
            return Ok(());
        };
        let snap = self.snapshot();
        snap.save_to_path(path)
    }

    /// Active [`OperatingMode`] (`Skydive` by default).
    pub fn mode(&self) -> OperatingMode {
        self.read_guard().mode
    }

    /// Update and atomically persist the active [`OperatingMode`].
    pub fn set_mode(&self, mode: OperatingMode) -> Result<AetherConfig, String> {
        let snap = {
            let mut cfg = self.write_guard();
            cfg.mode = mode;
            cfg.clone()
        };
        if let Some(ref path) = self.path {
            snap.save_to_path(path)?;
        }
        Ok(snap)
    }

    /// Active Skydive cursor speed preset (`PaceMode::Fast` = `"Skydive"` default).
    pub fn pace(&self) -> PaceMode {
        self.read_guard().pace
    }

    /// Update and atomically persist the Skydive cursor speed preset.
    pub fn set_pace(&self, pace: PaceMode) -> Result<AetherConfig, String> {
        let snap = {
            let mut cfg = self.write_guard();
            cfg.pace = pace;
            cfg.clone()
        };
        if let Some(ref path) = self.path {
            snap.save_to_path(path)?;
        }
        Ok(snap)
    }

    /// Current persisted floating Live Voice Pill screen coordinates, if dragged by the user.
    pub fn voice_pill_pos(&self) -> Option<(i32, i32)> {
        self.read_guard().voice_pill_pos
    }

    /// Update and atomically persist the floating Live Voice Pill `(x, y)` coordinates.
    pub fn set_voice_pill_pos(&self, pos: Option<(i32, i32)>) -> Result<AetherConfig, String> {
        let snap = {
            let mut cfg = self.write_guard();
            cfg.voice_pill_pos = pos;
            cfg.clone()
        };
        if let Some(ref path) = self.path {
            snap.save_to_path(path)?;
        }
        Ok(snap)
    }

    /// Legacy alias forwarding to [`Self::voice_pill_pos`].
    pub fn prompt_bar_pos(&self) -> Option<(i32, i32)> {
        self.voice_pill_pos()
    }

    /// Legacy alias forwarding to [`Self::set_voice_pill_pos`].
    pub fn set_prompt_bar_pos(&self, pos: Option<(i32, i32)>) -> Result<AetherConfig, String> {
        self.set_voice_pill_pos(pos)
    }

    /// Whether `Aether.exe --mcp` is allowed to auto-launch the GUI daemon when closed (default `false`).
    pub fn auto_wake_daemon(&self) -> bool {
        self.read_guard().auto_wake_daemon
    }

    /// Update and atomically persist `auto_wake_daemon`.
    pub fn set_auto_wake_daemon(&self, enabled: bool) -> Result<AetherConfig, String> {
        let snap = {
            let mut cfg = self.write_guard();
            cfg.auto_wake_daemon = enabled;
            cfg.clone()
        };
        if let Some(ref path) = self.path {
            snap.save_to_path(path)?;
        }
        Ok(snap)
    }

    /// Whether the Live Voice pill visibility preference is set (always `false` on fresh boot).
    pub fn prompt_bar_visible(&self) -> bool {
        false
    }

    /// Legacy compatibility toggle (no-op returning `false` since Prompt Bar was replaced by Live Voice Call).
    pub fn toggle_prompt_bar_visible(&self) -> Result<bool, String> {
        Ok(false)
    }

    /// Whether Live Voice microphone access is allowed when started from the Main Menu.
    pub fn voice_enabled(&self) -> bool {
        self.read_guard().voice_enabled
    }

    /// Explicitly set and persist `voice_enabled`.
    pub fn set_voice_enabled(&self, enabled: bool) -> Result<AetherConfig, String> {
        let snap = {
            let mut cfg = self.write_guard();
            cfg.voice_enabled = enabled;
            cfg.clone()
        };
        if let Some(ref path) = self.path {
            snap.save_to_path(path)?;
        }
        Ok(snap)
    }

    /// Toggle and persist `voice_enabled`, returning the new boolean state.
    pub fn toggle_voice(&self) -> Result<bool, String> {
        let (enabled, snap) = {
            let mut cfg = self.write_guard();
            cfg.voice_enabled = !cfg.voice_enabled;
            (cfg.voice_enabled, cfg.clone())
        };
        if let Some(ref path) = self.path {
            snap.save_to_path(path)?;
        }
        Ok(enabled)
    }

    /// Current Push-to-Talk shortcut chord (default `"Ctrl+Space"`).
    pub fn ptt_hotkey(&self) -> String {
        self.read_guard().ptt_hotkey.clone()
    }

    /// Update and persist the Push-to-Talk shortcut chord.
    pub fn set_ptt_hotkey(&self, hotkey: impl Into<String>) -> Result<AetherConfig, String> {
        let cleaned = hotkey.into().trim().to_string();
        if cleaned.is_empty() {
            return Err("Push-to-talk hotkey cannot be empty".to_string());
        }
        let snap = {
            let mut cfg = self.write_guard();
            cfg.ptt_hotkey = cleaned;
            cfg.clone()
        };
        if let Some(ref path) = self.path {
            snap.save_to_path(path)?;
        }
        Ok(snap)
    }

    /// Return all Quick Drawer tasks: built-in (`YouTube`, `Chrome`, `GitHub`) + persisted custom tasks.
    pub fn all_quick_tasks(&self) -> Vec<QuickTask> {
        self.read_guard().all_quick_tasks()
    }

    /// Return only user-created custom Quick Drawer tasks.
    pub fn custom_tasks(&self) -> Vec<QuickTask> {
        self.read_guard().custom_tasks.clone()
    }

    /// Add or update a user-created custom [`QuickTask`], persist atomically, and return `all_quick_tasks()`.
    pub fn add_custom_task(&self, mut task: QuickTask) -> Result<Vec<QuickTask>, String> {
        let title = task.title.trim().to_string();
        if title.is_empty() {
            return Err("QuickTask title cannot be empty".to_string());
        }
        task.title = title;
        task.builtin = false;
        if task.icon.trim().is_empty() {
            task.icon = "custom".to_string();
        }
        let raw_id = task.id.trim().to_string();
        task.id = if raw_id.is_empty() {
            slugify_task_id(&task.title)
        } else {
            raw_id
        };
        if is_builtin_task_id(&task.id) {
            task.id = format!("{}-custom", task.id.to_ascii_lowercase());
        }

        let (all, snap) = {
            let mut cfg = self.write_guard();
            if let Some(existing) = cfg
                .custom_tasks
                .iter_mut()
                .find(|t| t.id.eq_ignore_ascii_case(&task.id))
            {
                *existing = task;
            } else {
                if cfg.custom_tasks.len() >= MAX_CUSTOM_TASKS {
                    return Err(format!(
                        "Maximum custom QuickTasks ({MAX_CUSTOM_TASKS}) reached"
                    ));
                }
                cfg.custom_tasks.push(task);
            }
            (cfg.all_quick_tasks(), cfg.clone())
        };

        if let Some(ref path) = self.path {
            snap.save_to_path(path)?;
        }
        Ok(all)
    }

    /// Remove a custom [`QuickTask`] by `id` (built-in tasks are protected and never removed).
    ///
    /// Returns `Ok(true)` if a custom task was removed and persisted, `Ok(false)` if not found or built-in.
    pub fn remove_custom_task(&self, id: &str) -> Result<bool, String> {
        let target = id.trim();
        if target.is_empty() || is_builtin_task_id(target) {
            return Ok(false);
        }

        let (removed, snap) = {
            let mut cfg = self.write_guard();
            let before = cfg.custom_tasks.len();
            cfg.custom_tasks
                .retain(|t| !t.id.eq_ignore_ascii_case(target));
            let did_remove = cfg.custom_tasks.len() < before;
            (did_remove, cfg.clone())
        };

        if removed {
            if let Some(ref path) = self.path {
                snap.save_to_path(path)?;
            }
        }
        Ok(removed)
    }

    /// Configured live streaming provider (`LiveProvider::GeminiLive` Free Tier default).
    pub fn live_provider(&self) -> LiveProvider {
        self.read_guard().live_provider
    }

    /// Persist a new live streaming provider.
    pub fn set_live_provider(&self, provider: LiveProvider) -> Result<AetherConfig, String> {
        let snap = {
            let mut cfg = self.write_guard();
            cfg.live_provider = provider;
            cfg.clone()
        };
        if let Some(ref path) = self.path {
            snap.save_to_path(path)?;
        }
        Ok(snap)
    }

    /// Resolved model name for the active (or specified) provider.
    pub fn resolved_live_model(&self, provider: LiveProvider) -> String {
        self.read_guard()
            .live_model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| provider.default_model().to_string())
    }

    /// Target video stream FPS (`1..=15`, default `2`).
    pub fn live_fps(&self) -> u8 {
        self.read_guard().live_fps.clamp(1, 15)
    }

    /// Persist a new target video stream FPS (`1..=15`).
    pub fn set_live_fps(&self, fps: u8) -> Result<AetherConfig, String> {
        let clamped = fps.clamp(1, 15);
        let snap = {
            let mut cfg = self.write_guard();
            cfg.live_fps = clamped;
            cfg.clone()
        };
        if let Some(ref path) = self.path {
            snap.save_to_path(path)?;
        }
        Ok(snap)
    }

    /// Whether sensitive actions pause for explicit user approval (default `true`).
    pub fn require_sensitive_review(&self) -> bool {
        self.read_guard().require_sensitive_review
    }

    /// Resolve the Gemini API key (`GEMINI_API_KEY` env var first, then `config.json`).
    pub fn resolved_gemini_api_key(&self) -> Option<String> {
        if let Ok(env_key) = std::env::var("GEMINI_API_KEY") {
            let t = env_key.trim().to_string();
            if !t.is_empty() {
                return Some(t);
            }
        }
        self.read_guard()
            .gemini_api_key
            .clone()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
    }

    /// Resolve the OpenAI API key (`OPENAI_API_KEY` env var first, then `config.json`).
    pub fn resolved_openai_api_key(&self) -> Option<String> {
        if let Ok(env_key) = std::env::var("OPENAI_API_KEY") {
            let t = env_key.trim().to_string();
            if !t.is_empty() {
                return Some(t);
            }
        }
        self.read_guard()
            .openai_api_key
            .clone()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_config_path(label: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("aether_v6_cfg_test_{label}_{}", Uuid::new_v4().simple()))
            .join("Aether")
            .join("config.json")
    }

    #[test]
    fn default_config_uses_skydive_gemini_live_and_no_autowake() {
        let store = ConfigStore::new_in_memory(AetherConfig::default());
        assert_eq!(store.mode(), OperatingMode::Skydive);
        assert_eq!(store.pace(), PaceMode::Fast);
        assert_eq!(store.live_provider(), LiveProvider::GeminiLive);
        assert_eq!(store.live_fps(), DEFAULT_LIVE_FPS);
        assert!(store.require_sensitive_review());
        assert_eq!(store.voice_pill_pos(), None);
        assert!(!store.prompt_bar_visible());
        assert!(!store.auto_wake_daemon());
        assert!(store.voice_enabled());
        assert_eq!(store.ptt_hotkey(), "Ctrl+Space");

        let tasks = store.all_quick_tasks();
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0].id, "youtube");
        assert_eq!(tasks[1].id, "chrome");
        assert_eq!(tasks[2].id, "github");
    }

    #[test]
    fn atomic_save_and_reload_persists_live_provider_pace_voice_pos_and_custom_tasks() {
        let path = unique_temp_config_path("roundtrip");
        let store = ConfigStore::load_from_path(&path);
        assert_eq!(store.mode(), OperatingMode::Skydive);

        store.set_mode(OperatingMode::Skydive).expect("set_mode");
        store.set_pace(PaceMode::Smooth).expect("set_pace");
        store
            .set_live_provider(LiveProvider::OpenAiRealtime)
            .expect("set_live_provider");
        store.set_live_fps(5).expect("set_live_fps");
        store
            .set_voice_pill_pos(Some((640, 48)))
            .expect("set_voice_pill_pos");
        let voice_after = store.toggle_voice().expect("toggle_voice");
        assert!(!voice_after);
        store
            .set_ptt_hotkey("Alt+Space")
            .expect("set_ptt_hotkey");

        let all = store
            .add_custom_task(QuickTask {
                id: String::new(),
                title: "Docs RS".to_string(),
                subtitle: "Search Rust crate docs".to_string(),
                icon: "custom".to_string(),
                url: Some("https://docs.rs/releases/search?query={query}".to_string()),
                prompt_template: None,
                app_name: Some("chrome".to_string()),
                builtin: true,
            })
            .expect("add_custom_task");
        assert_eq!(all.len(), 4);
        assert_eq!(all[3].id, "docs-rs");
        assert!(!all[3].builtin);

        // Reload fresh ConfigStore from disk and verify every persisted field
        let reloaded = ConfigStore::load_from_path(&path);
        assert_eq!(reloaded.mode(), OperatingMode::Skydive);
        assert_eq!(reloaded.pace(), PaceMode::Smooth);
        assert_eq!(reloaded.live_provider(), LiveProvider::OpenAiRealtime);
        assert_eq!(reloaded.live_fps(), 5);
        assert_eq!(reloaded.voice_pill_pos(), Some((640, 48)));
        assert!(!reloaded.auto_wake_daemon());
        assert!(!reloaded.voice_enabled());
        assert_eq!(reloaded.ptt_hotkey(), "Alt+Space");
        assert_eq!(reloaded.all_quick_tasks().len(), 4);

        // Built-in tasks cannot be deleted
        assert!(!reloaded.remove_custom_task("youtube").unwrap());
        assert_eq!(reloaded.all_quick_tasks().len(), 4);

        // Custom task deletes cleanly and persists
        assert!(reloaded.remove_custom_task("docs-rs").unwrap());
        assert_eq!(reloaded.all_quick_tasks().len(), 3);

        let reloaded_again = ConfigStore::load_from_path(&path);
        assert_eq!(reloaded_again.all_quick_tasks().len(), 3);

        if let Some(root) = path.parent().and_then(Path::parent) {
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn corrupt_and_legacy_config_files_load_safely() {
        let path = unique_temp_config_path("corrupt");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{ not valid json !!!").unwrap();

        let store = ConfigStore::load_from_path(&path);
        assert_eq!(store.mode(), OperatingMode::Skydive);
        assert_eq!(store.pace(), PaceMode::Fast);
        assert_eq!(store.all_quick_tasks().len(), 3);

        // Legacy v4/v5 config with mode="team" or "burst" migrates seamlessly to Skydive
        fs::write(
            &path,
            br#"{"mode":"team","prompt_bar_pos":[500,800],"prompt_bar_visible":true}"#,
        )
        .unwrap();
        let legacy = ConfigStore::load_from_path(&path);
        assert_eq!(legacy.mode(), OperatingMode::Skydive);
        assert_eq!(legacy.voice_pill_pos(), Some((500, 800)));
        assert!(!legacy.prompt_bar_visible());
        assert!(!legacy.auto_wake_daemon());

        if let Some(root) = path.parent().and_then(Path::parent) {
            let _ = fs::remove_dir_all(root);
        }
    }
}
