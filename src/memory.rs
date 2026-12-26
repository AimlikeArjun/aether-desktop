//! Cross-turn thread-safe `SessionMemory` (`Arc<RwLock<...>>`) for Aether v3.0.
//!
//! Embedded compactly inside every `ObserveResult` so Antigravity maintains unbroken
//! situational awareness across chat turns and **never** opens duplicate browser or
//! application windows when Chrome, Edge, FL Studio, VS Code, or Explorer is already open.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use chrono::Utc;

use crate::protocol::{
    ActionHistoryEntry, FlBeatResult, FlPatternRecord, FlSessionContext, FlStatus,
    FocusOrOpenRequest, FocusOrOpenResult, SessionMemorySnapshot, SwarmAction, SwarmRunRequest,
    SwarmRunResult, TrackedApp, TrackedUrl, WindowInfo,
};

const MAX_TRACKED_APPS: usize = 20;
const MAX_RECENT_URLS: usize = 12;
const MAX_RECENT_ACTIONS: usize = 18;
const MAX_FL_PATTERNS: usize = 16;
const MAX_CUSTOM_NOTES: usize = 32;

fn now_utc_compact() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Normalize an application query, executable path, or process name into a canonical key.
///
/// Examples:
/// - `"Google Chrome"` / `"C:\\Program Files\\...\\chrome.exe"` -> `"chrome"`
/// - `"FL Studio 2024"` / `"FL64.exe"` / `"fl"` -> `"fl64"`
/// - `"Visual Studio Code"` / `"vscode"` / `"Code.exe"` -> `"code"`
pub fn normalize_app_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Extract filename stem across both Windows `\` and POSIX `/` separators
    let after_slash = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
        .trim();
    let stem = Path::new(after_slash)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(after_slash);

    let cleaned: String = stem
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();

    match cleaned.as_str() {
        "googlechrome" | "google-chrome" | "chrome" => "chrome".to_string(),
        "microsoftedge" | "microsoft-edge" | "edge" | "msedge" => "msedge".to_string(),
        "bravebrowser" | "brave-browser" | "brave" => "brave".to_string(),
        "mozillafirefox" | "firefox" => "firefox".to_string(),
        "flstudio" | "fl-studio" | "flstudio2024" | "flstudio21" | "fl" | "fl32" | "fl64" => {
            "fl64".to_string()
        }
        "vscode" | "vs-code" | "visualstudiocode" | "code" => "code".to_string(),
        "fileexplorer" | "windowsexplorer" | "explorer" => "explorer".to_string(),
        "windowsterminal" | "windows-terminal" | "terminal" | "wt" => {
            "windowsterminal".to_string()
        }
        "pwsh" | "powershell" => "powershell".to_string(),
        other => other.to_string(),
    }
}

/// True if a canonical `app_key` represents a web browser capable of opening URLs in tabs.
pub fn is_browser_app_key(app_key: &str) -> bool {
    matches!(
        app_key,
        "chrome" | "msedge" | "brave" | "firefox" | "opera" | "vivaldi" | "arc"
    )
}

/// Background shell processes excluded from auto-populating `SessionMemory::opened_apps`.
fn is_noise_shell_window(process_key: &str, title: &str) -> bool {
    if title.trim().is_empty() {
        return true;
    }
    matches!(
        process_key,
        "searchhost"
            | "startmenuexperiencehost"
            | "shellexperiencehost"
            | "textinputhost"
            | "applicationframehost"
            | "systemsettings"
            | "lockapp"
            | "dwm"
            | "aether"
    ) && title.eq_ignore_ascii_case("Program Manager")
        || process_key == "aether"
}

#[derive(Debug, Default, Clone)]
struct SessionMemoryInner {
    opened_apps: Vec<TrackedApp>,
    recent_urls: VecDeque<TrackedUrl>,
    recent_actions: VecDeque<ActionHistoryEntry>,
    fl_context: Option<FlSessionContext>,
    notes: BTreeMap<String, String>,
}

impl SessionMemoryInner {
    fn upsert_app(
        &mut self,
        app_key: String,
        process_name: String,
        pid: u32,
        hwnd: u64,
        title: String,
        increment_focus: bool,
    ) {
        if app_key.is_empty() {
            return;
        }
        let now = now_utc_compact();
        if let Some(existing) = self.opened_apps.iter_mut().find(|a| {
            (hwnd != 0 && a.hwnd == hwnd)
                || (pid != 0 && a.pid == pid && a.app_key == app_key)
                || a.app_key == app_key
        }) {
            if !process_name.is_empty() {
                existing.process_name = process_name;
            }
            if pid != 0 {
                existing.pid = pid;
            }
            if hwnd != 0 {
                existing.hwnd = hwnd;
            }
            if !title.trim().is_empty() {
                existing.last_title = title;
            }
            existing.is_open = true;
            if increment_focus {
                existing.focus_count = existing.focus_count.saturating_add(1);
                existing.last_focused_utc = now;
            }
        } else {
            if self.opened_apps.len() >= MAX_TRACKED_APPS {
                // Evict closed entries first, otherwise oldest entry
                if let Some(closed_pos) = self.opened_apps.iter().position(|a| !a.is_open) {
                    self.opened_apps.remove(closed_pos);
                } else {
                    self.opened_apps.remove(0);
                }
            }
            self.opened_apps.push(TrackedApp {
                app_key,
                process_name,
                pid,
                hwnd,
                last_title: title,
                last_focused_utc: now,
                focus_count: u32::from(increment_focus).max(1),
                is_open: true,
            });
        }
    }

    fn push_url(&mut self, url: &str, browser: &str) {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return;
        }
        let browser_key = {
            let k = normalize_app_key(browser);
            if k.is_empty() {
                "browser".to_string()
            } else {
                k
            }
        };
        self.recent_urls.retain(|u| u.url != trimmed);
        if self.recent_urls.len() >= MAX_RECENT_URLS {
            self.recent_urls.pop_front();
        }
        self.recent_urls.push_back(TrackedUrl {
            url: trimmed.to_string(),
            browser: browser_key,
            visited_utc: now_utc_compact(),
        });
    }

    fn push_action(&mut self, summary: String, ok: bool) {
        let trimmed = summary.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.recent_actions.len() >= MAX_RECENT_ACTIONS {
            self.recent_actions.pop_front();
        }
        self.recent_actions.push_back(ActionHistoryEntry {
            timestamp_utc: now_utc_compact(),
            summary: trimmed.chars().take(160).collect(),
            ok,
        });
    }

    fn build_compact_summary(&self) -> String {
        let mut sections: Vec<String> = Vec::with_capacity(4);

        let open_list: Vec<String> = self
            .opened_apps
            .iter()
            .filter(|a| a.is_open)
            .take(6)
            .map(|a| {
                let short_title: String = a.last_title.chars().take(28).collect();
                if short_title.is_empty() {
                    format!("{}(pid={})", a.app_key, a.pid)
                } else {
                    format!("{}(pid={} '{}')", a.app_key, a.pid, short_title)
                }
            })
            .collect();
        if !open_list.is_empty() {
            sections.push(format!("OpenApps: {}", open_list.join(", ")));
        }

        if let Some(latest_url) = self.recent_urls.back() {
            sections.push(format!("LastURL({}): {}", latest_url.browser, latest_url.url));
        }

        if let Some(fl) = &self.fl_context {
            let pat_str = if fl.patterns.is_empty() {
                String::new()
            } else {
                let pats: Vec<String> = fl
                    .patterns
                    .iter()
                    .rev()
                    .take(3)
                    .map(|p| format!("P{}:{}", p.pattern, p.name))
                    .collect();
                format!(" [{}]", pats.join(", "))
            };
            let genre_prefix = fl
                .genre
                .as_deref()
                .map(|g| format!("{g} "))
                .unwrap_or_default();
            sections.push(format!(
                "FL: {}{} {} @ {:.0} BPM{}",
                genre_prefix, fl.key, fl.scale, fl.bpm, pat_str
            ));
        }

        if !self.notes.is_empty() {
            let kv: Vec<String> = self
                .notes
                .iter()
                .take(5)
                .map(|(k, v)| {
                    let sv: String = v.chars().take(32).collect();
                    format!("{k}={sv}")
                })
                .collect();
            sections.push(format!("Notes: {}", kv.join(", ")));
        }

        if sections.is_empty() {
            "Session clean (no tracked apps or notes yet)".to_string()
        } else {
            sections.join(" | ")
        }
    }
}

/// Thread-safe cross-turn session memory shared across MCP, Input, Glass, and FL Studio modules.
#[derive(Debug, Clone, Default)]
pub struct SessionMemory {
    inner: Arc<RwLock<SessionMemoryInner>>,
}

impl SessionMemory {
    /// Create a fresh empty `SessionMemory`.
    pub fn new() -> Self {
        Self::default()
    }

    fn read_guard(&self) -> RwLockReadGuard<'_, SessionMemoryInner> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write_guard(&self) -> RwLockWriteGuard<'_, SessionMemoryInner> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Reconcile `SessionMemory` against the live desktop `open_windows` list during `aether_observe`.
    ///
    /// Marks closed windows `is_open = false`, refreshes titles/HWNDs of running tracked apps,
    /// and registers pre-existing user apps (Chrome, FL Studio, VS Code, Explorer, foreground app)
    /// so Antigravity never launches duplicate instances.
    pub fn reconcile_open_windows(&self, live_windows: &[WindowInfo]) {
        let mut mem = self.write_guard();

        for tracked in &mut mem.opened_apps {
            if let Some(win) = live_windows
                .iter()
                .find(|w| w.hwnd == tracked.hwnd || (w.pid == tracked.pid && w.pid != 0))
            {
                tracked.is_open = true;
                tracked.hwnd = win.hwnd;
                tracked.pid = win.pid;
                if !win.title.trim().is_empty() {
                    tracked.last_title = win.title.clone();
                }
            } else {
                tracked.is_open = false;
            }
        }

        for win in live_windows {
            let key = normalize_app_key(&win.process_name);
            if key.is_empty() || is_noise_shell_window(&key, &win.title) {
                continue;
            }
            let is_notable = win.is_foreground
                || is_browser_app_key(&key)
                || matches!(
                    key.as_str(),
                    "fl64" | "code" | "explorer" | "windowsterminal" | "spotify" | "notepad"
                );
            if is_notable {
                mem.upsert_app(
                    key,
                    win.process_name.clone(),
                    win.pid,
                    win.hwnd,
                    win.title.clone(),
                    win.is_foreground,
                );
            }
        }
    }

    /// Find the best already-open `WindowInfo` matching `app_query` and optional `title_hint`.
    ///
    /// Used by `v3-win-input`'s `focus_or_open` to guarantee single-window reuse.
    pub fn find_matching_window(
        &self,
        app_query: &str,
        title_hint: Option<&str>,
        live_windows: &[WindowInfo],
    ) -> Option<WindowInfo> {
        let target_key = normalize_app_key(app_query);
        let raw_lower = app_query.trim().to_ascii_lowercase();
        let hint_lower = title_hint
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty());

        let mem = self.read_guard();
        let tracked_hwnd = mem
            .opened_apps
            .iter()
            .rev()
            .find(|a| a.is_open && !target_key.is_empty() && a.app_key == target_key)
            .map(|a| a.hwnd);

        let mut best: Option<(i32, &WindowInfo)> = None;
        for win in live_windows {
            let win_key = normalize_app_key(&win.process_name);
            let title_lower = win.title.to_ascii_lowercase();

            let mut score = 0_i32;
            if !target_key.is_empty() && win_key == target_key {
                score += 100;
            } else if !raw_lower.is_empty()
                && (win.process_name.to_ascii_lowercase().contains(&raw_lower)
                    || title_lower.contains(&raw_lower))
            {
                score += 55;
            }

            if let Some(ref hint) = hint_lower {
                if title_lower.contains(hint) {
                    score += 45;
                } else if score == 0 {
                    continue;
                }
            }

            if score == 0 {
                continue;
            }

            if Some(win.hwnd) == tracked_hwnd {
                score += 25;
            }
            if win.is_foreground {
                score += 15;
            }
            if !win.is_minimized {
                score += 8;
            }
            if !win.title.trim().is_empty() {
                score += 4;
            }

            match best {
                Some((best_score, _)) if score <= best_score => {}
                _ => best = Some((score, win)),
            }
        }

        best.map(|(_, w)| w.clone())
    }

    /// Record an explicit app focus/launch event.
    pub fn record_app_focus(
        &self,
        app: &str,
        process_name: &str,
        pid: u32,
        hwnd: u64,
        title: &str,
    ) {
        let key = {
            let k = normalize_app_key(app);
            if k.is_empty() {
                normalize_app_key(process_name)
            } else {
                k
            }
        };
        let proc_str = if process_name.is_empty() {
            app.to_string()
        } else {
            process_name.to_string()
        };
        let mut mem = self.write_guard();
        mem.upsert_app(key, proc_str, pid, hwnd, title.to_string(), true);
    }

    /// Record the result of `aether_focus_or_open` (including optional browser URL navigation).
    pub fn record_focus_or_open(&self, req: &FocusOrOpenRequest, res: &FocusOrOpenResult) {
        let mut mem = self.write_guard();
        let app_key = normalize_app_key(&req.app);
        if let Some(win) = &res.window {
            let key = if app_key.is_empty() {
                normalize_app_key(&win.process_name)
            } else {
                app_key.clone()
            };
            mem.upsert_app(
                key,
                win.process_name.clone(),
                win.pid,
                win.hwnd,
                win.title.clone(),
                true,
            );
        }
        if let Some(url) = res.navigated_url.as_deref().or(req.url.as_deref()) {
            if res.ok {
                mem.push_url(url, &req.app);
            }
        }
        let mode = if res.reused_existing {
            "reused"
        } else if res.spawned_new {
            "launched"
        } else {
            "focus_or_open"
        };
        mem.push_action(format!("{mode} app '{}'", req.app), res.ok);
    }

    /// Record a visited browser URL.
    pub fn record_url(&self, url: &str, browser: &str) {
        let mut mem = self.write_guard();
        mem.push_url(url, browser);
    }

    /// Append a concise timestamped action record.
    pub fn record_action(&self, summary: impl Into<String>, ok: bool) {
        let mut mem = self.write_guard();
        mem.push_action(summary.into(), ok);
    }

    /// Summarize and record a completed `SwarmRunRequest` / `SwarmRunResult` wave.
    pub fn record_swarm_run(&self, req: &SwarmRunRequest, res: &SwarmRunResult) {
        let mut mem = self.write_guard();
        for lane in req.resolved_lanes() {
            for act in &lane.actions {
                if let SwarmAction::FocusOrOpen { app, url, .. } = act {
                    if let Some(u) = url {
                        if res.ok {
                            mem.push_url(u, app);
                        }
                    }
                }
            }
        }
        for beat in &res.fl_beat_results {
            Self::apply_fl_beat_locked(&mut mem, beat);
        }
        let goal = req
            .goal_summary
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!(" ({s})"))
            .unwrap_or_default();
        let summary = if res.killed_by_user {
            format!(
                "swarm_run KILLED by Esc×2 after {} actions across {} lanes{}",
                res.total_actions_executed, res.lanes_used, goal
            )
        } else {
            format!(
                "swarm_run {:?}: {} actions across {} lanes in {}ms{}",
                res.pace, res.total_actions_executed, res.lanes_used, res.elapsed_ms, goal
            )
        };
        mem.push_action(summary, res.ok && !res.killed_by_user);
    }

    fn apply_fl_beat_locked(mem: &mut SessionMemoryInner, res: &FlBeatResult) {
        if !res.ok {
            return;
        }
        let now = now_utc_compact();
        let ctx = mem.fl_context.get_or_insert_with(|| FlSessionContext {
            bpm: res.bpm,
            key: res.root_key.clone(),
            scale: res.scale.clone(),
            genre: Some(res.genre.clone()),
            patterns: Vec::new(),
            last_score_path: None,
            last_midi_path: None,
            updated_utc: now.clone(),
        });
        ctx.bpm = res.bpm;
        ctx.key = res.root_key.clone();
        ctx.scale = res.scale.clone();
        ctx.genre = Some(res.genre.clone());
        if !res.pianoroll_json_path.is_empty() {
            ctx.last_score_path = Some(res.pianoroll_json_path.clone());
        }
        if !res.midi_path.is_empty() {
            ctx.last_midi_path = Some(res.midi_path.clone());
        }
        if let Some(pat_num) = res.pattern {
            let pat_name = res
                .pattern_name
                .clone()
                .unwrap_or_else(|| format!("{} {}", res.genre, res.stem));
            if let Some(existing) = ctx.patterns.iter_mut().find(|p| p.pattern == pat_num) {
                existing.name = pat_name;
                existing.stem = res.stem.clone();
            } else {
                if ctx.patterns.len() >= MAX_FL_PATTERNS {
                    ctx.patterns.remove(0);
                }
                ctx.patterns.push(FlPatternRecord {
                    pattern: pat_num,
                    name: pat_name,
                    stem: res.stem.clone(),
                });
            }
        }
        ctx.updated_utc = now;
    }

    /// Record a generated FL Studio beat/stem and update active musical context.
    pub fn record_fl_beat(&self, res: &FlBeatResult) {
        let mut mem = self.write_guard();
        Self::apply_fl_beat_locked(&mut mem, res);
        mem.push_action(
            format!(
                "fl_beat {} {} {} ({}, {:.0} BPM, {} notes)",
                res.genre, res.root_key, res.scale, res.stem, res.bpm, res.note_count
            ),
            res.ok,
        );
    }

    /// Manually update active FL Studio musical context (`bpm`, `key`, `scale`, `patterns`).
    pub fn update_fl_context(
        &self,
        bpm: Option<f32>,
        key: Option<&str>,
        scale: Option<&str>,
        genre: Option<&str>,
        pattern: Option<(u32, &str, &str)>,
    ) {
        let mut mem = self.write_guard();
        let now = now_utc_compact();
        let ctx = mem.fl_context.get_or_insert_with(|| FlSessionContext {
            bpm: bpm.unwrap_or(140.0),
            key: key.unwrap_or("C").to_string(),
            scale: scale.unwrap_or("minor").to_string(),
            genre: genre.map(ToOwned::to_owned),
            patterns: Vec::new(),
            last_score_path: None,
            last_midi_path: None,
            updated_utc: now.clone(),
        });
        if let Some(b) = bpm {
            ctx.bpm = b;
        }
        if let Some(k) = key.filter(|s| !s.trim().is_empty()) {
            ctx.key = k.to_string();
        }
        if let Some(s) = scale.filter(|s| !s.trim().is_empty()) {
            ctx.scale = s.to_string();
        }
        if let Some(g) = genre.filter(|s| !s.trim().is_empty()) {
            ctx.genre = Some(g.to_string());
        }
        if let Some((pat_num, pat_name, stem)) = pattern {
            if let Some(existing) = ctx.patterns.iter_mut().find(|p| p.pattern == pat_num) {
                existing.name = pat_name.to_string();
                existing.stem = stem.to_string();
            } else {
                if ctx.patterns.len() >= MAX_FL_PATTERNS {
                    ctx.patterns.remove(0);
                }
                ctx.patterns.push(FlPatternRecord {
                    pattern: pat_num,
                    name: pat_name.to_string(),
                    stem: stem.to_string(),
                });
            }
        }
        ctx.updated_utc = now;
    }

    /// Sync live tempo & active pattern reported by `device_AetherBridge.py` heartbeat.
    pub fn sync_fl_status(&self, status: &FlStatus) {
        if !status.bridge_active && !status.in_fl_studio {
            return;
        }
        let mut mem = self.write_guard();
        if mem.fl_context.is_none() && status.bpm.is_none() && status.pattern_number.is_none() {
            return;
        }
        let now = now_utc_compact();
        let ctx = mem.fl_context.get_or_insert_with(|| FlSessionContext {
            bpm: status.bpm.unwrap_or(140.0),
            key: "C".to_string(),
            scale: "minor".to_string(),
            genre: None,
            patterns: Vec::new(),
            last_score_path: None,
            last_midi_path: None,
            updated_utc: now.clone(),
        });
        if let Some(bpm) = status.bpm {
            ctx.bpm = bpm;
        }
        if let Some(pat_num) = status.pattern_number {
            let pat_name = status
                .pattern_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Pattern {pat_num}"));
            if !ctx.patterns.iter().any(|p| p.pattern == pat_num)
                && ctx.patterns.len() < MAX_FL_PATTERNS
            {
                ctx.patterns.push(FlPatternRecord {
                    pattern: pat_num,
                    name: pat_name,
                    stem: "live".to_string(),
                });
            }
        }
        ctx.updated_utc = now;
    }

    /// Pin or update a persistent key-value note (`aether_remember`) and return latest snapshot.
    pub fn remember(&self, key: impl Into<String>, value: impl Into<String>) -> SessionMemorySnapshot {
        let k = key.into().trim().to_string();
        let v = value.into().trim().to_string();
        {
            let mut mem = self.write_guard();
            if !k.is_empty() {
                if !mem.notes.contains_key(&k) && mem.notes.len() >= MAX_CUSTOM_NOTES {
                    if let Some(first_key) = mem.notes.keys().next().cloned() {
                        mem.notes.remove(&first_key);
                    }
                }
                mem.notes.insert(k, v);
            }
        }
        self.snapshot()
    }

    /// Remove a custom note by key and return the updated snapshot.
    pub fn forget(&self, key: &str) -> SessionMemorySnapshot {
        {
            let mut mem = self.write_guard();
            mem.notes.remove(key.trim());
        }
        self.snapshot()
    }

    /// Look up a pinned custom note.
    pub fn get_note(&self, key: &str) -> Option<String> {
        self.read_guard().notes.get(key.trim()).cloned()
    }

    /// Reset all tracked state in `SessionMemory`.
    pub fn clear(&self) {
        *self.write_guard() = SessionMemoryInner::default();
    }

    /// Export a compact, serializable `SessionMemorySnapshot` for `ObserveResult`.
    pub fn snapshot(&self) -> SessionMemorySnapshot {
        let mem = self.read_guard();
        SessionMemorySnapshot {
            opened_apps: mem.opened_apps.clone(),
            recent_urls: mem.recent_urls.iter().cloned().collect(),
            recent_actions: mem.recent_actions.iter().cloned().collect(),
            fl_context: mem.fl_context.clone(),
            notes: mem.notes.clone(),
            compact_summary: mem.build_compact_summary(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ScreenRect;

    fn sample_window(
        hwnd: u64,
        pid: u32,
        process_name: &str,
        title: &str,
        is_foreground: bool,
    ) -> WindowInfo {
        WindowInfo {
            hwnd,
            pid,
            process_name: process_name.to_string(),
            title: title.to_string(),
            class_name: String::new(),
            is_foreground,
            is_minimized: false,
            is_maximized: true,
            rect: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            norm_center: [500, 500],
        }
    }

    #[test]
    fn app_key_normalization_handles_paths_and_aliases() {
        assert_eq!(
            normalize_app_key(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            "chrome"
        );
        assert_eq!(normalize_app_key("Google Chrome"), "chrome");
        assert_eq!(normalize_app_key("FL Studio 2024"), "fl64");
        assert_eq!(normalize_app_key("FL64.exe"), "fl64");
        assert_eq!(normalize_app_key("VS Code"), "code");
        assert_eq!(normalize_app_key("Microsoft Edge"), "msedge");
    }

    #[test]
    fn prevents_duplicate_chrome_and_fl_studio_windows() {
        let mem = SessionMemory::new();
        let live = vec![
            sample_window(
                1001,
                4200,
                "chrome.exe",
                "Antigravity Docs - Google Chrome",
                false,
            ),
            sample_window(1002, 8840, "FL64.exe", "dark_trap.flp - FL Studio 2024", true),
        ];

        mem.reconcile_open_windows(&live);

        // Querying "Google Chrome" or "chrome" matches existing hwnd=1001 instead of spawning new!
        let found_chrome = mem
            .find_matching_window("Google Chrome", None, &live)
            .expect("should match running Chrome window");
        assert_eq!(found_chrome.hwnd, 1001);
        assert_eq!(found_chrome.pid, 4200);

        // Querying "fl studio" matches existing hwnd=1002
        let found_fl = mem
            .find_matching_window("fl studio", None, &live)
            .expect("should match running FL Studio window");
        assert_eq!(found_fl.hwnd, 1002);

        // Querying an unopened app returns None so focus_or_open knows to launch it
        assert!(mem.find_matching_window("spotify", None, &live).is_none());
    }

    #[test]
    fn tracks_urls_actions_fl_context_notes_and_serializes_compactly() {
        let mem = SessionMemory::new();
        mem.record_app_focus(
            "chrome",
            "chrome.exe",
            4200,
            1001,
            "YouTube - Google Chrome",
        );
        mem.record_url("https://youtube.com", "chrome");
        mem.record_url("https://splice.com", "chrome");
        mem.record_url("https://youtube.com", "chrome"); // deduplicates & moves to most recent

        mem.record_fl_beat(&FlBeatResult {
            ok: true,
            genre: "drill".to_string(),
            root_key: "F#".to_string(),
            scale: "minor".to_string(),
            bpm: 142.0,
            bars: 4,
            stem: "drums".to_string(),
            note_count: 64,
            pattern: Some(1),
            pattern_name: Some("Drill Drums".to_string()),
            midi_path: r"C:\Temp\drill_drums.mid".to_string(),
            pianoroll_json_path: r"C:\Temp\aether_pianoroll_score.json".to_string(),
            rpc_applied: true,
            error: None,
        });

        let snap = mem.remember("mix_target", "-6dB headroom");
        assert_eq!(snap.recent_urls.len(), 2);
        assert_eq!(snap.recent_urls.last().unwrap().url, "https://youtube.com");

        let fl = snap.fl_context.as_ref().expect("fl_context populated");
        assert_eq!(fl.bpm, 142.0);
        assert_eq!(fl.key, "F#");
        assert_eq!(fl.scale, "minor");
        assert_eq!(fl.patterns.len(), 1);
        assert_eq!(fl.patterns[0].name, "Drill Drums");
        assert_eq!(
            mem.get_note("mix_target").as_deref(),
            Some("-6dB headroom")
        );

        assert!(snap.compact_summary.contains("chrome(pid=4200"));
        assert!(snap.compact_summary.contains("F# minor @ 142 BPM"));
        assert!(snap.compact_summary.contains("mix_target=-6dB headroom"));

        let json = serde_json::to_string(&snap).unwrap();
        let decoded: SessionMemorySnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, snap);
    }

    #[test]
    fn thread_safe_concurrent_reads_and_writes() {
        let mem = SessionMemory::new();
        let mut handles = Vec::new();
        for t in 0..4 {
            let cloned = mem.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..25 {
                    cloned.record_action(format!("worker-{t}-step-{i}"), true);
                    cloned.remember(format!("k{t}"), format!("v{i}"));
                    let _ = cloned.snapshot();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let snap = mem.snapshot();
        assert_eq!(snap.recent_actions.len(), MAX_RECENT_ACTIONS);
        assert_eq!(snap.notes.len(), 4);
    }

    #[test]
    fn reconcile_marks_closed_windows_inactive_and_forget_removes_note() {
        let mem = SessionMemory::new();
        let w1 = sample_window(2001, 5100, "Code.exe", "main.rs - Visual Studio Code", true);
        mem.reconcile_open_windows(&[w1]);
        assert_eq!(mem.snapshot().opened_apps.len(), 1);
        assert!(mem.snapshot().opened_apps[0].is_open);

        // When window closes, reconcile marks it is_open = false
        mem.reconcile_open_windows(&[]);
        assert!(!mem.snapshot().opened_apps[0].is_open);
        assert!(!mem.snapshot().compact_summary.contains("code(pid=5100"));

        mem.remember("temp_key", "123");
        assert_eq!(mem.get_note("temp_key").as_deref(), Some("123"));
        mem.forget("temp_key");
        assert!(mem.get_note("temp_key").is_none());
    }
}
