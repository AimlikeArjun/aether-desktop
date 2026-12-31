//! Shared wire protocol, data models, and coordinate math for Aether v5.0 (Skydive Edition).
//!
//! This module is the single source of truth shared across all Aether subsystems:
//! - `physics`    (120fps Skydive / Burst multi-cursor choreography engine)
//! - `config`     (atomic v5.0 user preferences, Voice Pill position, Cursor Speed & Quick Tasks)
//! - `instant`    (`<10ms`, 0-token local Instant Command Router)
//! - `memory`     (cross-turn `SessionMemory` & app/window deduplication)
//! - `win_input`  (Win32 `SendInput` arbiter, WGC/DXGI/GDI capture, cached UIA, `Esc×2` kill switch)
//! - `win_glass`  (120fps `tiny-skia` + `UpdateLayeredWindow` translucent Liquid Glass UI)
//! - `fl_studio`  (0-token music-theory MIDI/Piano Roll beat engine & `AetherBridge` RPC)
//! - `mcp` / `ipc` (Antigravity MCP JSON-RPC 2.0 server & local IPC bridge)

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Semantic version of the Aether v5.0 native Rust engine.
pub const AETHER_VERSION: &str = "5.0.0";

/// Number of visual cursor slots rendered in the right-side Liquid Glass dock (`0..6`).
pub const MAX_CURSORS: usize = 6;

/// Maximum parallel rapid-fire lanes supported in `OperatingMode::Burst` (`2..=6`, matching dock slots).
pub const MAX_BURST_LANES: usize = MAX_CURSORS;

/// Maximum normalized coordinate on Aether's `0..=999` screen grid.
pub const NORM_GRID_MAX: f32 = 999.0;

/// Default localhost TCP IPC address linking `Aether.exe --mcp` to the GUI daemon.
pub const DEFAULT_IPC_ADDR: &str = "127.0.0.1:47821";

/// Obsidian-harmonious cursor accent palette (slots `0..8`).
pub const CURSOR_PALETTE: [&str; 8] = [
    "#38BDF8", // Slot 0 — Ice Cyan (Navigator / Skydive Primary)
    "#A78BFA", // Slot 1 — Electric Violet
    "#34D399", // Slot 2 — Mint Emerald
    "#FBBF24", // Slot 3 — Warm Amber
    "#FB7185", // Slot 4 — Rose Coral
    "#818CF8", // Slot 5 — Soft Indigo
    "#2DD4BF", // Slot 6 — Luminous Teal
    "#F472B6", // Slot 7 — Orchid Pink
];

fn default_true() -> bool {
    true
}

fn default_repeat_one() -> u32 {
    1
}

fn default_ttl_ms() -> u32 {
    2400
}

fn default_coord_grid() -> String {
    "0..999 normalized".to_string()
}

fn default_screenshot_mime() -> String {
    "image/jpeg".to_string()
}

fn default_fl_genre() -> String {
    "trap".to_string()
}

fn default_fl_root() -> String {
    "C".to_string()
}

fn default_fl_scale() -> String {
    "minor".to_string()
}

fn default_fl_bars() -> u32 {
    4
}

fn default_fl_stem() -> String {
    "full".to_string()
}

fn default_fl_ppq() -> u32 {
    96
}

fn default_fl_pan() -> f32 {
    0.5
}

// ---------------------------------------------------------------------------
// Coordinate & Color Helpers
// ---------------------------------------------------------------------------

/// Convert normalized `0..=999` grid coordinates into physical screen pixels.
#[inline]
pub fn norm_to_px(norm_x: f32, norm_y: f32, screen_w: u32, screen_h: u32) -> (f32, f32) {
    let w = screen_w.max(1) as f32;
    let h = screen_h.max(1) as f32;
    let nx = norm_x.clamp(0.0, NORM_GRID_MAX) / NORM_GRID_MAX;
    let ny = norm_y.clamp(0.0, NORM_GRID_MAX) / NORM_GRID_MAX;
    (nx * (w - 1.0).max(0.0), ny * (h - 1.0).max(0.0))
}

/// Convert physical screen pixels into integer `0..=999` normalized grid coordinates.
#[inline]
pub fn px_to_norm(px_x: f32, px_y: f32, screen_w: u32, screen_h: u32) -> (u16, u16) {
    let max_x = (screen_w.max(2) - 1) as f32;
    let max_y = (screen_h.max(2) - 1) as f32;
    let nx = ((px_x / max_x).clamp(0.0, 1.0) * NORM_GRID_MAX).round() as u16;
    let ny = ((px_y / max_y).clamp(0.0, 1.0) * NORM_GRID_MAX).round() as u16;
    (nx.min(999), ny.min(999))
}

/// Return the canonical palette hex string for a cursor slot index.
#[inline]
pub fn slot_color_hex(slot: usize) -> &'static str {
    CURSOR_PALETTE[slot % CURSOR_PALETTE.len()]
}

/// Parse `#RRGGBB` or `#RRGGBBAA` into `[R, G, B, A]`, falling back to Ice Cyan.
pub fn parse_hex_rgba(hex: &str, default_alpha: u8) -> [u8; 4] {
    let trimmed = hex.trim().trim_start_matches('#');
    match trimmed.len() {
        6 => {
            let r = u8::from_str_radix(&trimmed[0..2], 16).unwrap_or(0x38);
            let g = u8::from_str_radix(&trimmed[2..4], 16).unwrap_or(0xBD);
            let b = u8::from_str_radix(&trimmed[4..6], 16).unwrap_or(0xF8);
            [r, g, b, default_alpha]
        }
        8 => {
            let r = u8::from_str_radix(&trimmed[0..2], 16).unwrap_or(0x38);
            let g = u8::from_str_radix(&trimmed[2..4], 16).unwrap_or(0xBD);
            let b = u8::from_str_radix(&trimmed[4..6], 16).unwrap_or(0xF8);
            let a = u8::from_str_radix(&trimmed[6..8], 16).unwrap_or(default_alpha);
            [r, g, b, a]
        }
        _ => [0x38, 0xBD, 0xF8, default_alpha],
    }
}

// ---------------------------------------------------------------------------
// Operating Modes, Core Cursor Enums & Pacing
// ---------------------------------------------------------------------------

/// Primary Aether v5.0 operating mode governing cursor concurrency, flight arc geometry,
/// and actuation cadence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OperatingMode {
    /// **Default**: strictly 1 smooth, fast, clearly visible cursor modeled after OpenAI Skydive
    /// (`190..350ms` distance-adaptive S-curve launch, `omega = 28.0`, `220ms` dock return).
    #[default]
    #[serde(alias = "single", alias = "freefall", alias = "solo")]
    Skydive,
    /// Rapid-fire parallel execution (`2..=8` simultaneous cursors launching in staggered waves).
    /// Also accepts legacy `"team"`/`"squad"`/`"crew"` config aliases cleanly.
    #[serde(alias = "parallel", alias = "swarm", alias = "multi", alias = "team", alias = "squad", alias = "crew", alias = "coordinated")]
    Burst,
}

impl OperatingMode {
    /// Human-readable UI label for mode pills and dock headers.
    #[inline]
    pub const fn display_name(self) -> &'static str {
        match self {
            OperatingMode::Skydive => "Skydive",
            OperatingMode::Burst => "Burst",
        }
    }

    /// Cycle cleanly through `Skydive <-> Burst`.
    #[inline]
    pub const fn next(self) -> Self {
        match self {
            OperatingMode::Skydive => OperatingMode::Burst,
            OperatingMode::Burst => OperatingMode::Skydive,
        }
    }

    /// Minimum nominal cursor count for this mode (`1` for `Skydive`, `2` for `Burst`).
    #[inline]
    pub const fn min_cursors(self) -> usize {
        match self {
            OperatingMode::Skydive => 1,
            OperatingMode::Burst => 2,
        }
    }

    /// Maximum concurrent cursor lanes permitted in this mode (`1` or `8`).
    #[inline]
    pub const fn max_cursors(self) -> usize {
        match self {
            OperatingMode::Skydive => 1,
            OperatingMode::Burst => MAX_BURST_LANES,
        }
    }

    /// Nominal base launch flight duration (seconds) out of the right-side dock.
    #[inline]
    pub const fn launch_duration_s(self) -> f32 {
        match self {
            OperatingMode::Skydive => 0.240,
            OperatingMode::Burst => 0.200,
        }
    }

    /// Critically damped spring natural angular frequency (`omega`, `rad/s`).
    #[inline]
    pub const fn spring_omega(self) -> f32 {
        match self {
            OperatingMode::Skydive => 28.0,
            OperatingMode::Burst => 32.0,
        }
    }

    /// Return-to-dock arc duration (seconds).
    #[inline]
    pub const fn return_duration_s(self) -> f32 {
        match self {
            OperatingMode::Skydive => 0.220,
            OperatingMode::Burst => 0.210,
        }
    }

    /// Per-slot launch stagger delay (seconds) used in `Burst` waves (`18ms` ripple per slot).
    #[inline]
    pub const fn slot_stagger_s(self) -> f32 {
        match self {
            OperatingMode::Burst => 0.018,
            OperatingMode::Skydive => 0.0,
        }
    }

    /// True when OS/UIA input dispatch should overlap only the final landing arrival (not skip flight!).
    #[inline]
    pub const fn overlaps_actuation(self) -> bool {
        false
    }
}

/// Functional specialization of a visual Aether cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CursorRole {
    #[default]
    Navigator,
    Worker,
    Specialist,
    Auditor,
}

impl CursorRole {
    /// Human-readable default cursor name for a dock slot.
    pub fn default_name(self, slot: usize) -> String {
        match (self, slot) {
            (CursorRole::Navigator, 0) => "Skydive".to_string(),
            (CursorRole::Navigator, s) => format!("Navigator {}", s + 1),
            (CursorRole::Worker, s) => format!("Worker {}", s + 1),
            (CursorRole::Specialist, s) => format!("Specialist {}", s + 1),
            (CursorRole::Auditor, _) => "Auditor".to_string(),
        }
    }
}

/// Lifecycle state of an Aether cursor across the dock and fullscreen overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CursorState {
    #[default]
    Docked,
    Launching,
    Moving,
    Acting,
    /// Live voice listening state (renders concentric mic-RMS liquid rings).
    Listening,
    /// Pre-action planning cue (renders `1.1s` diagonal glass thinking shimmer).
    Thinking,
    Waiting,
    Auditing,
    Returning,
    Paused,
    Error,
}

impl CursorState {
    /// True whenever the cursor must be painted on the fullscreen click-through overlay.
    #[inline]
    pub fn is_on_overlay(self) -> bool {
        !matches!(self, CursorState::Docked)
    }
}

/// OpenAI Skydive cursor speed presets (all 120fps and clearly watchable by humans!).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PaceMode {
    /// Deliberate slow demo speed (`0.38s` base glide, `omega = 18.0`, easy to follow step-by-step).
    #[serde(alias = "deliberate", alias = "coach", alias = "slow")]
    Smooth,
    /// **Default Skydive speed** — crisp, responsive, smooth, and clearly visible (`0.24s` base glide, `omega = 28.0`).
    #[default]
    #[serde(alias = "balanced", alias = "default", alias = "normal", alias = "skydive")]
    Fast,
    /// Snappy high-speed glide that remains clearly trackable at 120fps (`0.15s` base glide, `omega = 42.0`).
    #[serde(alias = "turbo", alias = "hyper", alias = "instant")]
    Insane,
}

impl PaceMode {
    /// Short user-facing label for the More Menu speed selector.
    #[inline]
    pub const fn display_name(self) -> &'static str {
        match self {
            PaceMode::Smooth => "Slow",
            PaceMode::Fast => "Skydive",
            PaceMode::Insane => "Fast",
        }
    }

    /// Base duration in seconds of the curved S-curve launch out of the right-side dock.
    #[inline]
    pub const fn launch_duration_s(self) -> f32 {
        match self {
            PaceMode::Smooth => 0.38,
            PaceMode::Fast => 0.24,
            PaceMode::Insane => 0.15,
        }
    }

    /// Compute distance-adaptive Skydive flight duration (seconds) so short hops feel crisp
    /// and cross-screen sweeps stay effortlessly watchable.
    #[inline]
    pub fn adaptive_flight_duration_s(self, dist_px: f32) -> f32 {
        let d = dist_px.max(0.0);
        match self {
            PaceMode::Smooth => (0.32 + d / 2400.0).clamp(0.32, 0.54),
            PaceMode::Fast => (0.19 + d / 3400.0).clamp(0.19, 0.35),
            PaceMode::Insane => (0.12 + d / 4800.0).clamp(0.12, 0.22),
        }
    }

    /// Natural angular frequency (`omega`, `rad/s`) of the critically damped in-flight spring.
    #[inline]
    pub const fn spring_omega(self) -> f32 {
        match self {
            PaceMode::Smooth => 18.0,
            PaceMode::Fast => 28.0,
            PaceMode::Insane => 42.0,
        }
    }

    /// Duration in seconds of the smooth curved return-to-dock arc.
    #[inline]
    pub const fn return_duration_s(self) -> f32 {
        match self {
            PaceMode::Smooth => 0.28,
            PaceMode::Fast => 0.22,
            PaceMode::Insane => 0.16,
        }
    }

    /// Physical settle pause (ms) before firing `SendInput` after target lock.
    #[inline]
    pub const fn move_settle_ms(self) -> u64 {
        match self {
            PaceMode::Smooth => 240,
            PaceMode::Fast => 165,
            PaceMode::Insane => 95,
        }
    }

    /// Mouse button down-to-up hold duration (ms).
    #[inline]
    pub const fn click_hold_ms(self) -> u64 {
        match self {
            PaceMode::Smooth => 32,
            PaceMode::Fast => 22,
            PaceMode::Insane => 12,
        }
    }

    /// Pause between consecutive actions within a single `CursorLane` (ms).
    #[inline]
    pub const fn inter_action_delay_ms(self) -> u64 {
        match self {
            PaceMode::Smooth => 85,
            PaceMode::Fast => 42,
            PaceMode::Insane => 18,
        }
    }
}

// ---------------------------------------------------------------------------
// 120fps Visual Overlay Primitives
// ---------------------------------------------------------------------------

/// One render-ready sample in a cursor's 14-point tapered glowing motion trail.
///
/// Ordered from oldest tail (`index 0`) to newest head (`trail.len() - 1`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrailPoint {
    pub x: f32,
    pub y: f32,
    pub age_s: f32,
    /// Normalized opacity in `0.0..=1.0` decaying smoothly toward the tail.
    pub alpha: f32,
    /// Stroke width in physical pixels tapering smoothly toward the tail.
    pub width: f32,
}

/// Complete 120fps render snapshot for one Aether Liquid Glass cursor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CursorVisual {
    pub slot: usize,
    pub id: String,
    pub name: String,
    pub role: CursorRole,
    pub color_hex: String,
    pub rgba: [u8; 4],
    pub state: CursorState,
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub target_x: f32,
    pub target_y: f32,
    pub dock_x: f32,
    pub dock_y: f32,
    pub opacity: f32,
    pub scale: f32,
    /// Subtle velocity-driven tilt angle in degrees.
    pub tilt_deg: f32,
    /// `Some(0.0..=1.0)` during the `240ms` glass landing shimmer after docking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shimmer_progress: Option<f32>,
    /// `Some(0.0..=1.0)` during tactile click compression/rebound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click_pulse_progress: Option<f32>,
    /// Gentle dock idle breathing multiplier in `0.74..=1.0`.
    pub breath_intensity: f32,
    /// Normalized live microphone RMS level in `0.0..=1.0` for pulsing voice rings.
    #[serde(default)]
    pub listening_rms: f32,
    /// True while Antigravity is planning, enabling the `1.1s` diagonal glass thinking shimmer.
    #[serde(default)]
    pub thinking_shimmer: bool,
    /// Normalized `0.0..=1.0` phase of the `1.1s` diagonal thinking shimmer sweep.
    #[serde(default)]
    pub thinking_shimmer_phase: f32,
    /// True once a `Skydive`/`Burst` flight reaches overlapping actuation window (`>= 58%` launch).
    #[serde(default)]
    pub actuation_ready: bool,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub is_clicking: bool,
    pub visible_on_overlay: bool,
    #[serde(default)]
    pub trail: Vec<TrailPoint>,
}

/// Crisp `180ms` dual-ring liquid click shockwave emitted at a click coordinate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RippleVisual {
    pub x: f32,
    pub y: f32,
    pub color_hex: String,
    pub rgba: [u8; 4],
    /// Normalized lifetime progress in `0.0..=1.0` over `180ms`.
    pub progress: f32,
    pub outer_radius: f32,
    pub outer_alpha: f32,
    pub inner_radius: f32,
    pub inner_alpha: f32,
    pub stroke_width: f32,
}

/// Visual style of an overlay `AnnotationMark`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationKind {
    Box,
    Ring,
    #[default]
    Callout,
    Arrow,
}

/// Click-through visual highlight or callout rendered on the Liquid Glass overlay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotationMark {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub kind: AnnotationKind,
    pub x: f32,
    pub y: f32,
    #[serde(default)]
    pub w: f32,
    #[serde(default)]
    pub h: f32,
    #[serde(default)]
    pub text: String,
    #[serde(default = "default_annotation_color")]
    pub color_hex: String,
    #[serde(default = "default_ttl_ms")]
    pub ttl_ms: u32,
    /// If `false` (default), `x, y, w, h` are on the `0..=999` normalized grid.
    #[serde(default)]
    pub raw_px: bool,
}

fn default_annotation_color() -> String {
    CURSOR_PALETTE[0].to_string()
}

// ---------------------------------------------------------------------------
// Multi-Cursor Swarm Actions & Requests
// ---------------------------------------------------------------------------

/// Atomic action executed within a `CursorLane`.
///
/// Coordinates default to Aether's `0..=999` normalized screen grid unless `raw_px` is `true`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SwarmAction {
    Move {
        x: f32,
        y: f32,
        #[serde(default)]
        raw_px: bool,
        #[serde(default)]
        label: Option<String>,
    },
    Click {
        x: f32,
        y: f32,
        #[serde(default)]
        raw_px: bool,
        #[serde(default)]
        label: Option<String>,
    },
    DoubleClick {
        x: f32,
        y: f32,
        #[serde(default)]
        raw_px: bool,
        #[serde(default)]
        label: Option<String>,
    },
    RightClick {
        x: f32,
        y: f32,
        #[serde(default)]
        raw_px: bool,
        #[serde(default)]
        label: Option<String>,
    },
    Drag {
        #[serde(alias = "x", alias = "start_x")]
        from_x: f32,
        #[serde(alias = "y", alias = "start_y")]
        from_y: f32,
        #[serde(alias = "end_x", alias = "target_x")]
        to_x: f32,
        #[serde(alias = "end_y", alias = "target_y")]
        to_y: f32,
        #[serde(default)]
        duration_ms: Option<u64>,
        #[serde(default)]
        raw_px: bool,
        #[serde(default)]
        label: Option<String>,
    },
    TypeText {
        text: String,
        #[serde(default)]
        x: Option<f32>,
        #[serde(default)]
        y: Option<f32>,
        #[serde(default)]
        press_enter: bool,
        #[serde(default)]
        clear_first: bool,
        #[serde(default)]
        raw_px: bool,
        #[serde(default)]
        label: Option<String>,
    },
    Hotkey {
        keys: Vec<String>,
        #[serde(default)]
        label: Option<String>,
    },
    KeyPress {
        key: String,
        #[serde(default = "default_repeat_one")]
        repeat: u32,
        #[serde(default)]
        label: Option<String>,
    },
    Scroll {
        #[serde(default)]
        x: Option<f32>,
        #[serde(default)]
        y: Option<f32>,
        #[serde(alias = "delta", alias = "amount", alias = "clicks")]
        delta_y: i32,
        #[serde(default)]
        delta_x: i32,
        #[serde(default)]
        raw_px: bool,
        #[serde(default)]
        label: Option<String>,
    },
    Wait {
        #[serde(alias = "ms")]
        duration_ms: u64,
        #[serde(default)]
        label: Option<String>,
    },
    FocusOrOpen {
        app: String,
        #[serde(default)]
        title_hint: Option<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default = "default_true")]
        launch_if_missing: bool,
    },
    FlMidi {
        command: String,
        #[serde(default)]
        params: serde_json::Value,
        #[serde(default)]
        cc: Option<u8>,
        #[serde(default)]
        value: Option<u8>,
        #[serde(default)]
        channel: Option<u8>,
    },
    FlBeat {
        #[serde(default = "default_fl_genre")]
        genre: String,
        #[serde(default = "default_fl_root", alias = "key", alias = "root")]
        root_key: String,
        #[serde(default = "default_fl_scale")]
        scale: String,
        #[serde(default)]
        bpm: Option<f32>,
        #[serde(default = "default_fl_bars")]
        bars: u32,
        #[serde(default = "default_fl_stem")]
        stem: String,
        #[serde(default)]
        pattern: Option<u32>,
        #[serde(default)]
        pattern_name: Option<String>,
        #[serde(default)]
        seed: Option<u64>,
        #[serde(default = "default_true")]
        apply_rpc: bool,
    },
}

impl SwarmAction {
    /// Short badge caption suitable for displaying beside a moving Liquid Glass cursor.
    pub fn short_label(&self) -> String {
        match self {
            SwarmAction::Move { label, .. } => {
                label.clone().unwrap_or_else(|| "Move".to_string())
            }
            SwarmAction::Click { label, .. } => {
                label.clone().unwrap_or_else(|| "Click".to_string())
            }
            SwarmAction::DoubleClick { label, .. } => {
                label.clone().unwrap_or_else(|| "Double Click".to_string())
            }
            SwarmAction::RightClick { label, .. } => {
                label.clone().unwrap_or_else(|| "Right Click".to_string())
            }
            SwarmAction::Drag { label, .. } => {
                label.clone().unwrap_or_else(|| "Drag".to_string())
            }
            SwarmAction::TypeText { label, text, .. } => label.clone().unwrap_or_else(|| {
                let preview: String = text.chars().take(16).collect();
                if text.chars().count() > 16 {
                    format!("Type \"{preview}…\"")
                } else {
                    format!("Type \"{preview}\"")
                }
            }),
            SwarmAction::Hotkey { label, keys } => {
                label.clone().unwrap_or_else(|| keys.join("+"))
            }
            SwarmAction::KeyPress { label, key, .. } => {
                label.clone().unwrap_or_else(|| format!("Key {key}"))
            }
            SwarmAction::Scroll { label, delta_y, .. } => label.clone().unwrap_or_else(|| {
                if *delta_y >= 0 {
                    "Scroll Up".to_string()
                } else {
                    "Scroll Down".to_string()
                }
            }),
            SwarmAction::Wait {
                label, duration_ms, ..
            } => label
                .clone()
                .unwrap_or_else(|| format!("Wait {duration_ms}ms")),
            SwarmAction::FocusOrOpen { app, .. } => format!("Focus {app}"),
            SwarmAction::FlMidi { command, .. } => format!("FL {command}"),
            SwarmAction::FlBeat {
                genre,
                root_key,
                scale,
                ..
            } => format!("FL {genre} {root_key} {scale}"),
        }
    }
}

/// One independent cursor execution lane (`1..=6` lanes run concurrently in a swarm wave).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CursorLane {
    /// Optional dock slot (`0..6`); auto-assigned by lane index if omitted.
    #[serde(default)]
    pub slot: Option<usize>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub role: CursorRole,
    #[serde(default)]
    pub color_hex: Option<String>,
    pub actions: Vec<SwarmAction>,
}

/// Request payload for `aether_swarm_run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SwarmRunRequest {
    /// Optional operating mode override (`Skydive` 1-cursor, `Burst` 2..=6); falls back to user's config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<OperatingMode>,
    /// Concurrent cursor lanes (`1..=6`).
    #[serde(default)]
    pub lanes: Vec<CursorLane>,
    /// Shorthand single-lane actions list (used automatically if `lanes` is empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<SwarmAction>,
    /// Optional speed preset override (`Smooth`/`Slow`, `Fast`/`Skydive`, `Insane`/`Fast`); falls back to user's config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace: Option<PaceMode>,
    #[serde(default = "default_true")]
    pub return_to_dock: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<AnnotationMark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_summary: Option<String>,
}

impl SwarmRunRequest {
    /// Return normalized lanes (clamped to `MAX_CURSORS`), wrapping top-level `actions`
    /// into a single `Skydive` lane when `lanes` was omitted.
    pub fn resolved_lanes(&self) -> Vec<CursorLane> {
        if !self.lanes.is_empty() {
            self.lanes.iter().take(MAX_CURSORS).cloned().collect()
        } else if !self.actions.is_empty() {
            vec![CursorLane {
                slot: Some(0),
                name: Some("Skydive".to_string()),
                role: CursorRole::Navigator,
                color_hex: None,
                actions: self.actions.clone(),
            }]
        } else {
            Vec::new()
        }
    }

    /// Return normalized lanes enforcing `self.mode` concurrency invariants (or `default_mode` when omitted):
    /// - `Skydive`: strictly 1 smooth `Skydive` cursor on slot `0` (coalescing multi-lane actions).
    /// - `Burst`: up to `MAX_BURST_LANES` (`6`, matching dock slots) simultaneous rapid-fire lanes.
    pub fn resolved_lanes_for_mode_with_default(&self, default_mode: OperatingMode) -> Vec<CursorLane> {
        match self.mode.unwrap_or(default_mode) {
            OperatingMode::Skydive => {
                let mut merged_actions = Vec::new();
                let mut custom_name: Option<String> = None;
                let mut custom_color: Option<String> = None;
                if !self.lanes.is_empty() {
                    for (idx, lane) in self.lanes.iter().enumerate() {
                        if idx == 0 {
                            custom_name = lane.name.clone();
                            custom_color = lane.color_hex.clone();
                        }
                        merged_actions.extend(lane.actions.iter().cloned());
                    }
                } else {
                    merged_actions.extend(self.actions.iter().cloned());
                }
                if merged_actions.is_empty() {
                    Vec::new()
                } else {
                    vec![CursorLane {
                        slot: Some(0),
                        name: custom_name.or_else(|| Some("Skydive".to_string())),
                        role: CursorRole::Navigator,
                        color_hex: custom_color,
                        actions: merged_actions,
                    }]
                }
            }
            OperatingMode::Burst => {
                if !self.lanes.is_empty() {
                    self.lanes.iter().take(MAX_BURST_LANES).cloned().collect()
                } else {
                    self.resolved_lanes()
                }
            }
        }
    }

    /// Return normalized lanes enforcing `self.mode` (defaulting to `Skydive` if omitted).
    pub fn resolved_lanes_for_mode(&self) -> Vec<CursorLane> {
        self.resolved_lanes_for_mode_with_default(OperatingMode::default())
    }
}

/// Per-lane execution outcome inside `SwarmRunResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaneRunResult {
    pub slot: usize,
    pub name: String,
    pub role: CursorRole,
    pub actions_completed: usize,
    pub actions_total: usize,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Outcome returned by `aether_swarm_run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwarmRunResult {
    pub ok: bool,
    pub pace: PaceMode,
    pub lanes_used: usize,
    pub total_actions_executed: usize,
    pub elapsed_ms: u64,
    /// `true` if halted in `<1ms` by the user's `Esc × 2` hardware kill switch.
    pub killed_by_user: bool,
    pub lane_results: Vec<LaneRunResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fl_beat_results: Vec<FlBeatResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Standalone Focus-or-Open & FL Studio Contracts
// ---------------------------------------------------------------------------

/// Request payload for `aether_focus_or_open` (smart single-window reuse).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FocusOrOpenRequest {
    pub app: String,
    #[serde(default)]
    pub title_hint: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_true")]
    pub launch_if_missing: bool,
}

/// Result returned by `aether_focus_or_open`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FocusOrOpenResult {
    pub ok: bool,
    /// `true` when an already-open window was focused/restored without spawning a duplicate.
    pub reused_existing: bool,
    pub spawned_new: bool,
    pub navigated_url: Option<String>,
    pub window: Option<WindowInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request payload for `aether_fl_beat`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlBeatRequest {
    #[serde(default = "default_fl_genre")]
    pub genre: String,
    #[serde(default = "default_fl_root", alias = "key", alias = "root")]
    pub root_key: String,
    #[serde(default = "default_fl_scale")]
    pub scale: String,
    #[serde(default)]
    pub bpm: Option<f32>,
    #[serde(default = "default_fl_bars")]
    pub bars: u32,
    /// `"drums"`, `"chords"`, `"melody"`, `"bass"`, or `"full"`.
    #[serde(default = "default_fl_stem")]
    pub stem: String,
    #[serde(default)]
    pub pattern: Option<u32>,
    #[serde(default)]
    pub pattern_name: Option<String>,
    #[serde(default)]
    pub seed: Option<u64>,
    #[serde(default = "default_true")]
    pub clear_existing: bool,
    #[serde(default = "default_true")]
    pub apply_rpc: bool,
}

/// Single Piano Roll note matching `fl_scripts/aether_apply.pyscript`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlNote {
    pub number: u8,
    pub time: u32,
    pub length: u32,
    pub velocity: f32,
    #[serde(default = "default_fl_pan")]
    pub pan: f32,
    #[serde(default)]
    pub color: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub slide: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub porta: bool,
}

/// JSON file schema written to `%TEMP%\aether_pianoroll_score.json` for `aether_apply.pyscript`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlPianoRollPayload {
    pub track_name: String,
    pub genre: String,
    pub bpm: f32,
    pub root: String,
    pub scale: String,
    #[serde(default = "default_fl_ppq")]
    pub ppq: u32,
    #[serde(default = "default_true")]
    pub clear_existing: bool,
    pub seed: u64,
    pub notes: Vec<FlNote>,
}

/// Result returned by `aether_fl_beat`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlBeatResult {
    pub ok: bool,
    pub genre: String,
    pub root_key: String,
    pub scale: String,
    pub bpm: f32,
    pub bars: u32,
    pub stem: String,
    pub note_count: usize,
    pub pattern: Option<u32>,
    pub pattern_name: Option<String>,
    pub midi_path: String,
    pub pianoroll_json_path: String,
    pub rpc_applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Live FL Studio telemetry reported by `device_AetherBridge.py` heartbeat / RPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FlStatus {
    pub bridge_active: bool,
    #[serde(default)]
    pub in_fl_studio: bool,
    #[serde(default)]
    pub is_playing: bool,
    #[serde(default)]
    pub is_recording: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern_number: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_channel: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixer_track: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fl_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_port: Option<String>,
}

// ---------------------------------------------------------------------------
// Perception: Windows, UI Automation & Observe
// ---------------------------------------------------------------------------

/// Axis-aligned physical screen bounding rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    #[inline]
    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    #[inline]
    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }

    #[inline]
    pub fn center_px(self) -> (f32, f32) {
        (
            (self.left as f32 + self.right as f32) * 0.5,
            (self.top as f32 + self.bottom as f32) * 0.5,
        )
    }
}

/// Top-level visible window snapshot returned in `ObserveResult::open_windows`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    /// Win32 `HWND` encoded as `u64`.
    pub hwnd: u64,
    pub pid: u32,
    pub process_name: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub class_name: String,
    pub is_foreground: bool,
    pub is_minimized: bool,
    #[serde(default)]
    pub is_maximized: bool,
    pub rect: ScreenRect,
    /// Normalized `[norm_x, norm_y]` center on the `0..=999` grid.
    pub norm_center: [u16; 2],
}

/// Zero-token Windows UI Automation interactive element node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiElement {
    pub id: usize,
    pub name: String,
    pub control_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub automation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub norm_x: u16,
    pub norm_y: u16,
    pub rect: ScreenRect,
    pub is_enabled: bool,
    #[serde(default)]
    pub is_focused: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub window_title: String,
}

/// Render a token-efficient compact table of `UiElement`s for LLM grounding.
pub fn format_uia_compact_table(elements: &[UiElement]) -> String {
    if elements.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(elements.len() * 56);
    out.push_str("id | type | (norm_x,norm_y) | name\n");
    for el in elements {
        let focus_tag = if el.is_focused { "*" } else { "" };
        let val_suffix = match el.value.as_deref() {
            Some(v) if !v.is_empty() => {
                let short: String = v.chars().take(24).collect();
                format!(" = \"{short}\"")
            }
            _ => String::new(),
        };
        out.push_str(&format!(
            "{}{} | {} | ({},{}) | {}{}\n",
            el.id, focus_tag, el.control_type, el.norm_x, el.norm_y, el.name, val_suffix
        ));
    }
    out
}

/// Request options for `aether_observe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserveRequest {
    #[serde(default = "default_true")]
    pub include_screenshot: bool,
    #[serde(default = "default_true")]
    pub include_uia: bool,
    #[serde(default = "default_true")]
    pub include_windows: bool,
    #[serde(default)]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub jpeg_quality: Option<u8>,
    #[serde(default)]
    pub max_uia_elements: Option<usize>,
    #[serde(default)]
    pub foreground_only_uia: bool,
}

impl Default for ObserveRequest {
    fn default() -> Self {
        Self {
            include_screenshot: true,
            include_uia: true,
            include_windows: true,
            max_width: Some(1280),
            jpeg_quality: Some(74),
            max_uia_elements: Some(120),
            foreground_only_uia: false,
        }
    }
}

/// Full desktop perception payload returned by `aether_observe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObserveResult {
    pub timestamp_utc: String,
    pub screen_width: u32,
    pub screen_height: u32,
    pub dpi_scale: f32,
    #[serde(default = "default_coord_grid")]
    pub coord_grid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_jpeg_base64: Option<String>,
    #[serde(default = "default_screenshot_mime")]
    pub screenshot_mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_window: Option<WindowInfo>,
    #[serde(default)]
    pub open_windows: Vec<WindowInfo>,
    #[serde(default)]
    pub uia_elements: Vec<UiElement>,
    #[serde(default)]
    pub uia_compact_table: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fl_status: Option<FlStatus>,
    pub session_memory: SessionMemorySnapshot,
}

// ---------------------------------------------------------------------------
// Session Memory Snapshot Models
// ---------------------------------------------------------------------------

/// Tracked application entry inside `SessionMemorySnapshot` preventing duplicate launches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedApp {
    /// Canonical normalized app key (e.g. `"chrome"`, `"fl64"`, `"code"`).
    pub app_key: String,
    pub process_name: String,
    pub pid: u32,
    pub hwnd: u64,
    pub last_title: String,
    pub last_focused_utc: String,
    pub focus_count: u32,
    pub is_open: bool,
}

/// Recently visited browser URL tracked in `SessionMemorySnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedUrl {
    pub url: String,
    pub browser: String,
    pub visited_utc: String,
}

/// Compact timestamped action record in `SessionMemorySnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionHistoryEntry {
    pub timestamp_utc: String,
    pub summary: String,
    pub ok: bool,
}

/// Tracked FL Studio pattern metadata in `FlSessionContext`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlPatternRecord {
    pub pattern: u32,
    pub name: String,
    pub stem: String,
}

/// Active FL Studio musical context tracked across turns in `SessionMemory`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlSessionContext {
    pub bpm: f32,
    #[serde(alias = "root_key")]
    pub key: String,
    pub scale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<FlPatternRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_score_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_midi_path: Option<String>,
    pub updated_utc: String,
}

/// Compact serializable snapshot of `SessionMemory` embedded in every `ObserveResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SessionMemorySnapshot {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opened_apps: Vec<TrackedApp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_urls: Vec<TrackedUrl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_actions: Vec<ActionHistoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fl_context: Option<FlSessionContext>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub notes: BTreeMap<String, String>,
    pub compact_summary: String,
}

// ---------------------------------------------------------------------------
// v4.0 Quick Drawer Tasks, Prompt Bar & Live Voice Contracts
// ---------------------------------------------------------------------------

/// Encode a free-form query string for substitution into `{query}` URL templates.
///
/// Uses clean form-style `+` for ASCII spaces and `%XX` uppercase hex for non-unreserved bytes.
pub fn encode_url_query_component(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(trimmed.len() + 8);
    for &b in trimmed.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            other => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[(other >> 4) as usize] as char);
                out.push(HEX[(other & 0x0F) as usize] as char);
            }
        }
    }
    out
}

fn default_custom_icon() -> String {
    "custom".to_string()
}

/// Quick Drawer task card (built-in YouTube / Chrome / GitHub shortcuts or user-created custom tasks).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickTask {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    /// Icon key: `"youtube"`, `"chrome"`, `"github"`, or `"custom"`.
    #[serde(default = "default_custom_icon")]
    pub icon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default)]
    pub builtin: bool,
}

impl QuickTask {
    /// Return the 3 built-in Quick Drawer tasks matching Aether v4.0's reference UI (`image_4.png`).
    pub fn builtin_tasks() -> Vec<Self> {
        builtin_quick_tasks()
    }

    /// Resolve `self.url`, substituting `{query}` with URL-encoded `query` (or stripping the search
    /// path back to the origin root when `query` is empty).
    pub fn resolve_url(&self, query: &str) -> Option<String> {
        let template = self.url.as_deref()?.trim();
        if template.is_empty() {
            return None;
        }
        let q = query.trim();
        if template.contains("{query}") {
            if q.is_empty() {
                // Cleanly fall back to site origin (e.g. "https://www.youtube.com") when opened with no query
                if let Some(scheme_sep) = template.find("://") {
                    let after_scheme = &template[scheme_sep + 3..];
                    let host_end = after_scheme
                        .find(['/', '?'])
                        .unwrap_or(after_scheme.len());
                    return Some(template[..scheme_sep + 3 + host_end].to_string());
                }
                Some(template.replace("{query}", ""))
            } else {
                Some(template.replace("{query}", &encode_url_query_component(q)))
            }
        } else {
            Some(template.to_string())
        }
    }

    /// Resolve `self.prompt_template`, substituting `{query}` when present.
    pub fn resolve_prompt(&self, query: &str) -> Option<String> {
        let tpl = self.prompt_template.as_deref()?.trim();
        if tpl.is_empty() {
            return None;
        }
        let q = query.trim();
        if tpl.contains("{query}") {
            Some(tpl.replace("{query}", q).trim().to_string())
        } else if q.is_empty() {
            Some(tpl.to_string())
        } else {
            Some(format!("{tpl} {q}"))
        }
    }
}

/// Built-in Quick Drawer tasks matching the v4.0 reference screenshot (`YouTube`, `Chrome`, `GitHub`).
pub fn builtin_quick_tasks() -> Vec<QuickTask> {
    vec![
        QuickTask {
            id: "youtube".to_string(),
            title: "YouTube".to_string(),
            subtitle: "Search on YouTube".to_string(),
            icon: "youtube".to_string(),
            url: Some("https://www.youtube.com/results?search_query={query}".to_string()),
            prompt_template: None,
            app_name: Some("chrome".to_string()),
            builtin: true,
        },
        QuickTask {
            id: "chrome".to_string(),
            title: "Chrome".to_string(),
            subtitle: "Search on Chrome".to_string(),
            icon: "chrome".to_string(),
            url: Some("https://www.google.com/search?q={query}".to_string()),
            prompt_template: None,
            app_name: Some("chrome".to_string()),
            builtin: true,
        },
        QuickTask {
            id: "github".to_string(),
            title: "GitHub".to_string(),
            subtitle: "Search on GitHub".to_string(),
            icon: "github".to_string(),
            url: Some("https://github.com/search?q={query}".to_string()),
            prompt_template: None,
            app_name: Some("chrome".to_string()),
            builtin: true,
        },
    ]
}

/// Live continuous hands-free Voice Call state for the floating Liquid Glass Voice Pill & cursor rings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VoiceState {
    #[default]
    Idle,
    Listening {
        rms: f32,
        #[serde(default)]
        partial_text: String,
    },
    Muted,
    Transcribing,
    SpeakingFeedback {
        text: String,
    },
    Error(String),
}

impl VoiceState {
    /// True when the Live Voice Call pill should remain open on screen.
    #[inline]
    pub fn is_call_open(&self) -> bool {
        !matches!(self, VoiceState::Idle)
    }

    #[inline]
    pub fn is_listening(&self) -> bool {
        matches!(self, VoiceState::Listening { .. })
    }

    #[inline]
    pub fn is_muted(&self) -> bool {
        matches!(self, VoiceState::Muted)
    }

    #[inline]
    pub fn rms(&self) -> f32 {
        match self {
            VoiceState::Listening { rms, .. } => rms.clamp(0.0, 1.0),
            _ => 0.0,
        }
    }

    #[inline]
    pub fn partial_text(&self) -> Option<&str> {
        match self {
            VoiceState::Listening { partial_text, .. } if !partial_text.is_empty() => {
                Some(partial_text.as_str())
            }
            VoiceState::SpeakingFeedback { text } if !text.is_empty() => Some(text.as_str()),
            _ => None,
        }
    }

    /// Short caption rendered on the translucent Live Voice Pill when idle between utterances.
    pub fn status_caption(&self) -> &'static str {
        match self {
            VoiceState::Idle => "Live Voice Off",
            VoiceState::Listening { .. } => "Listening — speak any command…",
            VoiceState::Muted => "Microphone muted",
            VoiceState::Transcribing => "Understanding…",
            VoiceState::SpeakingFeedback { .. } => "Working…",
            VoiceState::Error(_) => "Voice error",
        }
    }
}

/// Execution path taken for a Live Voice or Quick Task utterance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PromptRouteKind {
    /// Executed locally with `0` LLM tokens via `crate::instant`.
    #[default]
    InstantLocal,
    /// On-screen Skydive annotation/pointer highlight drawn without touching the OS mouse.
    Annotate,
    /// Multilingual emergency stop word intercepted locally in `<1ms`.
    EmergencyStop,
    /// Staged for Antigravity MCP brain execution (`thinking_shimmer = true`).
    QueuedForBrain,
}

/// Payload submitted from Live Voice or Quick Tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSubmitRequest {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<OperatingMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick_task_id: Option<String>,
    #[serde(default)]
    pub from_voice: bool,
}

/// Outcome returned immediately after submitting a voice or quick-task command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptSubmitResult {
    pub ok: bool,
    pub route: PromptRouteKind,
    pub mode: OperatingMode,
    pub handled_instantly: bool,
    pub elapsed_ms: u64,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Daemon Status & Local IPC Envelope (`--mcp` <-> GUI Daemon)
// ---------------------------------------------------------------------------

/// Live daemon health and telemetry returned by `aether_status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub version: String,
    pub pid: u32,
    pub uptime_secs: u64,
    pub overlay_visible: bool,
    pub dock_visible: bool,
    pub active_cursors: usize,
    pub has_active_motion: bool,
    #[serde(default)]
    pub mode: OperatingMode,
    pub pace: PaceMode,
    pub kill_switch_count: u64,
    pub kill_switch_tripped: bool,
    pub cursors: Vec<CursorVisual>,
    pub fl_bridge_connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fl_midi_port: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fl_status: Option<FlStatus>,
    pub ipc_endpoint: String,
}

/// IPC command sent from `Aether.exe --mcp` (or Dock / More / Quick Tasks / Voice / Tray) to the GUI daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcCommand {
    Ping,
    Status,
    Observe(ObserveRequest),
    SwarmRun(SwarmRunRequest),
    FocusOrOpen(FocusOrOpenRequest),
    FlBeat(FlBeatRequest),
    FlMidi {
        command: String,
        #[serde(default)]
        params: serde_json::Value,
        #[serde(default)]
        cc: Option<u8>,
        #[serde(default)]
        value: Option<u8>,
        #[serde(default)]
        channel: Option<u8>,
    },
    Remember {
        key: String,
        value: String,
    },
    Forget {
        key: String,
    },
    Annotate {
        marks: Vec<AnnotationMark>,
    },
    ClearAnnotations,
    SetPace {
        pace: PaceMode,
    },
    SetMode {
        mode: OperatingMode,
    },
    SubmitPrompt(PromptSubmitRequest),
    #[serde(alias = "toggle_prompt_bar")]
    ToggleVoiceCall,
    SetVoiceCall {
        active: bool,
    },
    ToggleVoiceMute,
    ToggleDrawer,
    AddCustomTask(QuickTask),
    RemoveCustomTask {
        id: String,
    },
    ListQuickTasks,
    ToggleVoice,
    EmergencyStop,
    Shutdown,
}

/// IPC response returned by the GUI daemon over newline-delimited JSON / HTTP `/rpc` IPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IpcResponse {
    Pong {
        version: String,
        pid: u32,
    },
    Status(Box<DaemonStatus>),
    Observe(Box<ObserveResult>),
    SwarmRun(SwarmRunResult),
    FocusOrOpen(FocusOrOpenResult),
    FlBeat(FlBeatResult),
    FlMidi {
        ok: bool,
        result: serde_json::Value,
    },
    Memory(SessionMemorySnapshot),
    ModeChanged {
        mode: OperatingMode,
    },
    PaceChanged {
        pace: PaceMode,
    },
    PromptSubmitted(PromptSubmitResult),
    QuickTasks {
        tasks: Vec<QuickTask>,
    },
    Voice {
        state: VoiceState,
        voice_enabled: bool,
    },
    Ack {
        message: String,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Framed IPC request line (`{"request_id": "...", "command": {...}}\n`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcRequestEnvelope {
    pub request_id: String,
    pub command: IpcCommand,
}

/// Framed IPC response line (`{"request_id": "...", "ok": true, "response": {...}}\n`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcResponseEnvelope {
    pub request_id: String,
    pub ok: bool,
    pub response: IpcResponse,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_and_px_round_trip_extremes_and_center() {
        let (px0, py0) = norm_to_px(0.0, 0.0, 1920, 1080);
        assert_eq!((px0, py0), (0.0, 0.0));
        assert_eq!(px_to_norm(px0, py0, 1920, 1080), (0, 0));

        let (px_end, py_end) = norm_to_px(999.0, 999.0, 2560, 1440);
        assert!((px_end - 2559.0).abs() < 1e-3);
        assert!((py_end - 1439.0).abs() < 1e-3);
        assert_eq!(px_to_norm(px_end, py_end, 2560, 1440), (999, 999));

        let (cx, cy) = norm_to_px(500.0, 500.0, 1920, 1080);
        let (nx, ny) = px_to_norm(cx, cy, 1920, 1080);
        assert_eq!((nx, ny), (500, 500));
    }

    #[test]
    fn pace_mode_constants_and_aliases_match_spec() {
        assert_eq!(PaceMode::Insane.launch_duration_s(), 0.15);
        assert_eq!(PaceMode::Fast.launch_duration_s(), 0.24);
        assert_eq!(PaceMode::Smooth.launch_duration_s(), 0.38);

        assert_eq!(PaceMode::Insane.spring_omega(), 42.0);
        assert_eq!(PaceMode::Fast.spring_omega(), 28.0);
        assert_eq!(PaceMode::Smooth.spring_omega(), 18.0);
        assert_eq!(PaceMode::Fast.return_duration_s(), 0.22);

        assert_eq!(PaceMode::Smooth.display_name(), "Slow");
        assert_eq!(PaceMode::Fast.display_name(), "Skydive");
        assert_eq!(PaceMode::Insane.display_name(), "Fast");

        // Distance-adaptive Skydive flight duration stays clearly watchable (0.19..0.35s)
        assert!((PaceMode::Fast.adaptive_flight_duration_s(0.0) - 0.19).abs() < 1e-4);
        assert!((PaceMode::Fast.adaptive_flight_duration_s(2000.0) - 0.35).abs() < 1e-4);
        let mid = PaceMode::Fast.adaptive_flight_duration_s(340.0);
        assert!(mid > 0.25 && mid < 0.35, "mid flight should be ~0.29s, got {mid}");

        let turbo: PaceMode = serde_json::from_str("\"turbo\"").unwrap();
        assert_eq!(turbo, PaceMode::Insane);
        let skydive: PaceMode = serde_json::from_str("\"skydive\"").unwrap();
        assert_eq!(skydive, PaceMode::Fast);
        let default_pace: PaceMode = PaceMode::default();
        assert_eq!(default_pace, PaceMode::Fast);
    }

    #[test]
    fn operating_mode_defaults_to_skydive_and_maps_legacy_team_to_burst() {
        assert_eq!(OperatingMode::default(), OperatingMode::Skydive);
        assert_eq!(OperatingMode::Skydive.launch_duration_s(), 0.240);
        assert_eq!(OperatingMode::Skydive.spring_omega(), 28.0);
        assert_eq!(OperatingMode::Skydive.return_duration_s(), 0.220);
        assert_eq!(OperatingMode::Skydive.max_cursors(), 1);
        assert!(!OperatingMode::Skydive.overlaps_actuation());

        assert_eq!(OperatingMode::Burst.launch_duration_s(), 0.200);
        assert_eq!(OperatingMode::Burst.max_cursors(), 6);
        assert_eq!(OperatingMode::Burst.min_cursors(), 2);

        // Clean 2-mode cycle (no Team mode)
        assert_eq!(OperatingMode::Skydive.next(), OperatingMode::Burst);
        assert_eq!(OperatingMode::Burst.next(), OperatingMode::Skydive);

        // Legacy config files containing "team" deserialize safely to Burst
        let legacy: OperatingMode = serde_json::from_str("\"team\"").unwrap();
        assert_eq!(legacy, OperatingMode::Burst);

        // Skydive coalesces multi-lane requests onto 1 primary cursor
        let multi_req = SwarmRunRequest {
            mode: Some(OperatingMode::Skydive),
            lanes: vec![
                CursorLane {
                    slot: Some(0),
                    name: None,
                    role: CursorRole::Navigator,
                    color_hex: None,
                    actions: vec![SwarmAction::KeyPress {
                        key: "Enter".to_string(),
                        repeat: 1,
                        label: None,
                    }],
                },
                CursorLane {
                    slot: Some(1),
                    name: None,
                    role: CursorRole::Worker,
                    color_hex: None,
                    actions: vec![SwarmAction::Wait {
                        duration_ms: 10,
                        label: None,
                    }],
                },
            ],
            ..Default::default()
        };
        let skydive_lanes = multi_req.resolved_lanes_for_mode();
        assert_eq!(skydive_lanes.len(), 1);
        assert_eq!(skydive_lanes[0].actions.len(), 2);
    }

    #[test]
    fn builtin_quick_tasks_and_v5_ipc_contracts_round_trip() {
        let builtins = builtin_quick_tasks();
        assert_eq!(builtins.len(), 3);
        assert_eq!(builtins[0].title, "YouTube");
        assert_eq!(builtins[0].subtitle, "Search on YouTube");
        assert_eq!(
            builtins[0].resolve_url("lofi beats").as_deref(),
            Some("https://www.youtube.com/results?search_query=lofi+beats")
        );
        assert_eq!(
            builtins[0].resolve_url("").as_deref(),
            Some("https://www.youtube.com")
        );

        assert_eq!(builtins[1].title, "Chrome");
        assert_eq!(builtins[1].subtitle, "Search on Chrome");
        assert_eq!(
            builtins[1].resolve_url("rust win32").as_deref(),
            Some("https://www.google.com/search?q=rust+win32")
        );

        assert_eq!(builtins[2].title, "GitHub");
        assert_eq!(builtins[2].subtitle, "Search on GitHub");
        assert_eq!(
            builtins[2].resolve_url("rust mcp").as_deref(),
            Some("https://github.com/search?q=rust+mcp")
        );

        // Verify v5.0 IpcCommand variants serialize & deserialize cleanly
        let commands = vec![
            IpcCommand::SetMode {
                mode: OperatingMode::Burst,
            },
            IpcCommand::SetPace {
                pace: PaceMode::Smooth,
            },
            IpcCommand::SubmitPrompt(PromptSubmitRequest {
                text: "search youtube for synthwave".to_string(),
                mode: Some(OperatingMode::Skydive),
                quick_task_id: Some("youtube".to_string()),
                from_voice: true,
            }),
            IpcCommand::ToggleVoiceCall,
            IpcCommand::SetVoiceCall { active: true },
            IpcCommand::ToggleVoiceMute,
            IpcCommand::ToggleDrawer,
            IpcCommand::AddCustomTask(QuickTask {
                id: "hn".to_string(),
                title: "Hacker News".to_string(),
                subtitle: "Open HN front page".to_string(),
                icon: "custom".to_string(),
                url: Some("https://news.ycombinator.com".to_string()),
                prompt_template: None,
                app_name: Some("chrome".to_string()),
                builtin: false,
            }),
            IpcCommand::RemoveCustomTask {
                id: "hn".to_string(),
            },
            IpcCommand::ListQuickTasks,
            IpcCommand::ToggleVoice,
        ];
        for cmd in commands {
            let encoded = serde_json::to_string(&cmd).expect("serialize v5 IpcCommand");
            let decoded: IpcCommand =
                serde_json::from_str(&encoded).expect("deserialize v5 IpcCommand");
            assert_eq!(decoded, cmd);
        }

        // Legacy toggle_prompt_bar maps to ToggleVoiceCall
        let legacy_cmd: IpcCommand =
            serde_json::from_str(r#"{"cmd":"toggle_prompt_bar"}"#).unwrap();
        assert_eq!(legacy_cmd, IpcCommand::ToggleVoiceCall);

        // Verify all VoiceState variants round-trip
        let states = vec![
            VoiceState::Idle,
            VoiceState::Listening {
                rms: 0.64,
                partial_text: "scroll down".to_string(),
            },
            VoiceState::Muted,
            VoiceState::Transcribing,
            VoiceState::SpeakingFeedback {
                text: "Clicked Settings".to_string(),
            },
            VoiceState::Error("No microphone detected".to_string()),
        ];
        for st in states {
            let js = serde_json::to_string(&st).unwrap();
            let parsed: VoiceState = serde_json::from_str(&js).unwrap();
            assert_eq!(parsed, st);
        }
        assert!(!VoiceState::Idle.is_call_open());
        assert!(VoiceState::Muted.is_call_open());
        assert!(VoiceState::Muted.is_muted());
    }

    #[test]
    fn all_swarm_action_variants_deserialize_from_mcp_json() {
        let json = r#"{
            "pace": "insane",
            "lanes": [
                {
                    "role": "navigator",
                    "actions": [
                        {"action": "focus_or_open", "app": "chrome", "url": "https://google.com"},
                        {"action": "move", "x": 120, "y": 340},
                        {"action": "click", "x": 500, "y": 250, "label": "Search"},
                        {"action": "double_click", "x": 400, "y": 400},
                        {"action": "right_click", "x": 600, "y": 300},
                        {"action": "drag", "from_x": 100, "from_y": 100, "to_x": 300, "to_y": 300},
                        {"action": "type_text", "text": "Aether v3", "press_enter": true},
                        {"action": "hotkey", "keys": ["ctrl", "l"]},
                        {"action": "key_press", "key": "F7"},
                        {"action": "scroll", "x": 500, "y": 500, "delta_y": -3},
                        {"action": "wait", "duration_ms": 50},
                        {"action": "fl_midi", "command": "set_tempo", "params": {"bpm": 142}},
                        {"action": "fl_beat", "genre": "drill", "key": "F#", "scale": "minor", "bpm": 142}
                    ]
                }
            ]
        }"#;
        let req: SwarmRunRequest = serde_json::from_str(json).expect("valid SwarmRunRequest");
        assert_eq!(req.mode.unwrap_or_default(), OperatingMode::Skydive);
        assert_eq!(req.pace, Some(PaceMode::Insane));
        let lanes = req.resolved_lanes();
        assert_eq!(lanes.len(), 1);
        assert_eq!(lanes[0].actions.len(), 13);

        let round_trip = serde_json::to_string(&req).unwrap();
        let decoded: SwarmRunRequest = serde_json::from_str(&round_trip).unwrap();
        assert_eq!(decoded, req);
    }

    #[test]
    fn ipc_command_and_response_round_trip() {
        let env = IpcRequestEnvelope {
            request_id: "req-1".to_string(),
            command: IpcCommand::Remember {
                key: "project".to_string(),
                value: "dark_synthwave".to_string(),
            },
        };
        let line = serde_json::to_string(&env).unwrap();
        let parsed: IpcRequestEnvelope = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed, env);

        let resp = IpcResponseEnvelope {
            request_id: "req-1".to_string(),
            ok: true,
            response: IpcResponse::Pong {
                version: AETHER_VERSION.to_string(),
                pid: 4242,
            },
        };
        let rline = serde_json::to_string(&resp).unwrap();
        let rparsed: IpcResponseEnvelope = serde_json::from_str(&rline).unwrap();
        assert_eq!(rparsed, resp);
    }

    #[test]
    fn uia_compact_table_and_pianoroll_schema_match_fl_script() {
        let elements = vec![UiElement {
            id: 0,
            name: "Play".to_string(),
            control_type: "Button".to_string(),
            automation_id: "btnPlay".to_string(),
            value: None,
            norm_x: 245,
            norm_y: 42,
            rect: ScreenRect {
                left: 460,
                top: 38,
                right: 480,
                bottom: 54,
            },
            is_enabled: true,
            is_focused: true,
            window_title: "FL Studio 2024".to_string(),
        }];
        let table = format_uia_compact_table(&elements);
        assert!(table.contains("0* | Button | (245,42) | Play"));

        let score = FlPianoRollPayload {
            track_name: "Drill 808".to_string(),
            genre: "drill".to_string(),
            bpm: 142.0,
            root: "F#".to_string(),
            scale: "minor".to_string(),
            ppq: 96,
            clear_existing: true,
            seed: 42,
            notes: vec![FlNote {
                number: 42,
                time: 0,
                length: 48,
                velocity: 0.92,
                pan: 0.5,
                color: 0,
                slide: true,
                porta: false,
            }],
        };
        let v = serde_json::to_value(&score).unwrap();
        assert_eq!(v["ppq"], 96);
        assert_eq!(v["notes"][0]["number"], 42);
        assert_eq!(v["notes"][0]["slide"], true);
        assert!(v["notes"][0].get("porta").is_none());
    }
}
