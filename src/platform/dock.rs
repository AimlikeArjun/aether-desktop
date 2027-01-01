//! Aether v5.0 Translucent Adaptive Liquid Glass Dock, Main Menu, More Drawer,
//! Live Voice Call Pill integration, and Native Windows 11 System Tray (`Shell_NotifyIconW`).
//!
//! ## Visual & Win32 Architecture (`WS_EX_LAYERED` + `UpdateLayeredWindow` Only)
//! - Zero `DwmExtendFrameIntoClientArea` / `DWMWCP_ROUND` rectangular bleed: every HWND uses
//!   `WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW` with a `GLASS_PAD = 8px` transparent
//!   outer perimeter (`alpha == 0` at every corner pixel) rendered strictly in premultiplied
//!   RGBA via `tiny-skia` and presented via `LayeredSurface::present_to_hwnd` (`ULW_ALPHA`).
//! - **Right-Side Vertical Capsule (`62 × 188` surface, `46 × 172` full-pill `r = 23px`)**:
//!   Primary Skydive cursor orb + compact Burst slots + live readiness dot.
//! - **Main Menu (`356 × 324` surface, `340 × 308` card `r = 28px`)**:
//!   Header (`Aether`, live `Antigravity Ready` / `Not Connected` pill, `×`), Row 1 `Start/End Live Voice`,
//!   Row 2 `Connect / Re-sync Antigravity`, Row 3 `More` (`‹`/`›`), Footer 2-mode segmented pill
//!   (`Skydive` | `Burst` — **no Team mode**) + `Quit` button.
//! - **More Drawer (`248 × 324` surface, `232 × 308` card `r = 28px`)**:
//!   Cursor Speed (`Slow` | `Skydive` | `Fast`), Quick Open (`YouTube`, `Chrome`, `GitHub` + custom tasks
//!   with inline `+ Add`), and Setup Tools (`Desktop Shortcut`, `FL Studio Bridge`).
//! - **Zero UI-Thread Blocking & Zero Quit Deadlock**:
//!   Installer/shortcut actions emit `UiCommand` onto background Tokio tasks; `GlassEngineHandle::shutdown`
//!   never joins the current thread; `request_quit` removes the tray icon, hides windows, triggers
//!   `on_quit`, and calls `PostQuitMessage(0)` cleanly.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};

use crate::config::ConfigStore;
use crate::physics::OverlayFrame;
use crate::platform::overlay::{
    build_pointer_path, draw_translucent_liquid_glass, fill_circle, rounded_rect_path,
    stroke_circle, GLASS_PAD,
};
use crate::platform::text::{draw_text, draw_text_centered, measure_text, truncate_with_ellipsis};
use crate::protocol::{
    builtin_quick_tasks, slot_color_hex, CursorState, CursorVisual, OperatingMode, PaceMode,
    PromptSubmitRequest, QuickTask, MAX_CURSORS,
};

/// Layered surface width of the right-side capsule (includes `GLASS_PAD = 8px` on both sides).
pub const DOCK_WIDTH: u32 = 62;

/// Layered surface height of the right-side capsule (inner full pill `46×172`, `r = 23px`).
pub const DOCK_HEIGHT: u32 = 188;

/// Flush margin from the right edge of the primary monitor work area (pixels).
pub const DOCK_EDGE_MARGIN: i32 = 12;

/// Local Y coordinate of slot 0 inside the dock capsule surface.
pub const DOCK_FIRST_SLOT_Y: f32 = 34.0;

/// Vertical center-to-center spacing between Burst cursor slots inside the compact capsule.
pub const DOCK_SLOT_SPACING: f32 = 22.0;

/// Layered surface width of the v5.0 Main Menu card (inner `340×308`, `r = 28px`).
pub const POPOVER_WIDTH: u32 = 356;

/// Layered surface height of the v5.0 Main Menu card (inner `340×308`, `r = 28px`).
pub const POPOVER_HEIGHT: u32 = 324;

/// Horizontal gap between the Main Menu inner card and the right-side dock capsule (pixels).
pub const POPOVER_GAP_PX: i32 = 10;

/// Layered surface width of the `More` Drawer card (inner `232×308`, `r = 28px`).
pub const DRAWER_WIDTH: u32 = 248;

/// Layered surface height of the `More` Drawer card (inner `232×308`, `r = 28px`).
pub const DRAWER_HEIGHT: u32 = 324;

/// Horizontal gap between the `More` Drawer and the Main Menu card (pixels).
pub const DRAWER_GAP_PX: i32 = 8;

/// Card corner radius shared across Main Menu and More Drawer (super-curved liquid glass).
pub const CARD_CORNER_RADIUS: f32 = 28.0;

/// Default translucent smoked-glass tint `[r, g, b, a]` (`a ∈ 98..=142`).
pub const DEFAULT_GLASS_TINT: [u8; 4] = [18, 22, 34, 118];

/// Unified UI command emitted by Dock, Main Menu, More Drawer, and Live Voice Pill.
#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    SetMode(OperatingMode),
    SetPace(PaceMode),
    SubmitPrompt(PromptSubmitRequest),
    ToggleVoiceCall,
    SetVoiceCall(bool),
    ToggleVoiceMute,
    ToggleDrawer,
    AddCustomTask(QuickTask),
    RemoveCustomTask { id: String },
    SetVoicePillPos(i32, i32),
    ToggleVoice,
    EmergencyStop,
    ConnectAntigravity,
    InstallFlBridge,
    CreateDesktopShortcut,
    Quit,
}

/// Screen placement and exact slot anchor geometry of the right-side dock capsule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DockGeometry {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

impl DockGeometry {
    /// Exact global screen `(x, y)` center of each of the `MAX_CURSORS` resting cursor slots.
    pub fn slot_anchors(&self) -> Vec<(f32, f32)> {
        let cx = self.left as f32 + (self.width as f32) * 0.5;
        (0..MAX_CURSORS)
            .map(|slot| {
                let cy = self.top as f32 + DOCK_FIRST_SLOT_Y + (slot as f32) * DOCK_SLOT_SPACING;
                (cx, cy)
            })
            .collect()
    }

    /// Screen rectangle `(left, top, width, height)` for the Main Menu card opening cleanly
    /// to the left of the right-side dock capsule, vertically aligned with the dock center.
    pub fn popover_rect(&self, work_top: i32, work_bottom: i32) -> (i32, i32, u32, u32) {
        let pad = GLASS_PAD as i32;
        let left = (self.left + pad - POPOVER_GAP_PX - POPOVER_WIDTH as i32 + pad).max(4);
        let dock_mid_y = self.top + (self.height as i32) / 2;
        let ideal_top = dock_mid_y - (POPOVER_HEIGHT as i32) / 2;
        let max_top = (work_bottom - POPOVER_HEIGHT as i32 - 4).max(work_top + 4);
        let top = ideal_top.clamp(work_top + 4, max_top);
        (left, top, POPOVER_WIDTH, POPOVER_HEIGHT)
    }

    /// Screen rectangle `(left, top, width, height)` for the `More` Drawer anchored directly
    /// to the left of the Main Menu card.
    pub fn drawer_rect(&self, work_top: i32, work_bottom: i32) -> (i32, i32, u32, u32) {
        let pad = GLASS_PAD as i32;
        let (pop_left, pop_top, _, _) = self.popover_rect(work_top, work_bottom);
        let left = (pop_left + pad - DRAWER_GAP_PX - DRAWER_WIDTH as i32 + pad).max(4);
        (left, pop_top, DRAWER_WIDTH, DRAWER_HEIGHT)
    }
}

/// Compute flush right-edge vertically centered capsule coordinates from a monitor work area.
pub fn compute_dock_geometry(
    work_left: i32,
    work_top: i32,
    work_w: i32,
    work_h: i32,
) -> DockGeometry {
    let w = work_w.max(320);
    let h = work_h.max(260);
    let left = work_left + w - (DOCK_WIDTH as i32) - DOCK_EDGE_MARGIN + GLASS_PAD as i32;
    let top = work_top + (h - (DOCK_HEIGHT as i32)) / 2;
    DockGeometry {
        left: left.max(work_left + 4),
        top: top.max(work_top + 4),
        width: DOCK_WIDTH,
        height: DOCK_HEIGHT,
    }
}

/// Push exact global slot centers from `geom` into `SharedPhysics`.
pub fn sync_dock_anchors_to_physics(physics: &crate::physics::SharedPhysics, geom: &DockGeometry) {
    let anchors = geom.slot_anchors();
    if let Ok(mut guard) = physics.lock() {
        for (slot, (ax, ay)) in anchors.into_iter().enumerate() {
            guard.set_dock_slot_position(slot, ax, ay);
        }
    }
}

// ---------------------------------------------------------------------------
// Main Menu (Popover) Hit-Testing & State
// ---------------------------------------------------------------------------

/// Actionable controls inside the v5.0 Main Liquid Glass Menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopoverAction {
    ClosePopover,
    ToggleVoiceCall,
    ConnectAntigravity,
    ToggleMore,
    SelectMode(OperatingMode),
    Quit,
}

/// Hit-test rectangle for a single Main Menu button or mode segment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PopoverButtonRect {
    pub action: PopoverAction,
    pub label: &'static str,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl PopoverButtonRect {
    #[inline]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= (self.x + self.w) && py >= self.y && py <= (self.y + self.h)
    }
}

/// Layout geometry shared verbatim between `render_popover_frame` and `hit_test_popover_button`.
pub fn popover_button_rects() -> [PopoverButtonRect; 7] {
    let inner_x = GLASS_PAD;
    let inner_w = (POPOVER_WIDTH as f32) - GLASS_PAD * 2.0; // 340
    let x = inner_x + 16.0; // 24.0
    let w = inner_w - 32.0; // 308.0
    let row_h = 42.0_f32;
    let row_gap = 10.0_f32;
    let row0_y = GLASS_PAD + 58.0; // 66.0

    let tray_y = row0_y + 3.0 * (row_h + row_gap) + 6.0; // 228.0
    let tray_h = 68.0_f32;
    let quit_w = 76.0_f32;
    let footer_gap = 10.0_f32;
    let mode_tray_w = w - quit_w - footer_gap; // 222.0
    let seg_w = mode_tray_w * 0.5; // 111.0

    [
        PopoverButtonRect {
            action: PopoverAction::ClosePopover,
            label: "Close",
            x: inner_x + inner_w - 34.0,
            y: GLASS_PAD + 14.0,
            w: 24.0,
            h: 24.0,
        },
        PopoverButtonRect {
            action: PopoverAction::ToggleVoiceCall,
            label: "Start Live Voice",
            x,
            y: row0_y,
            w,
            h: row_h,
        },
        PopoverButtonRect {
            action: PopoverAction::ConnectAntigravity,
            label: "Connect Antigravity",
            x,
            y: row0_y + row_h + row_gap,
            w,
            h: row_h,
        },
        PopoverButtonRect {
            action: PopoverAction::ToggleMore,
            label: "More",
            x,
            y: row0_y + 2.0 * (row_h + row_gap),
            w,
            h: row_h,
        },
        PopoverButtonRect {
            action: PopoverAction::SelectMode(OperatingMode::Skydive),
            label: "Skydive",
            x,
            y: tray_y,
            w: seg_w,
            h: tray_h,
        },
        PopoverButtonRect {
            action: PopoverAction::SelectMode(OperatingMode::Burst),
            label: "Burst",
            x: x + seg_w,
            y: tray_y,
            w: seg_w,
            h: tray_h,
        },
        PopoverButtonRect {
            action: PopoverAction::Quit,
            label: "Quit",
            x: x + mode_tray_w + footer_gap,
            y: tray_y + 16.0,
            w: quit_w,
            h: 36.0,
        },
    ]
}

/// Hit-test local Main Menu coordinates `(x, y)` (in `POPOVER_WIDTH × POPOVER_HEIGHT` surface space).
pub fn hit_test_popover_button(x: f32, y: f32) -> Option<PopoverAction> {
    popover_button_rects()
        .into_iter()
        .find(|btn| btn.contains(x, y))
        .map(|btn| btn.action)
}

/// Visual state rendered inside the v5.0 Main Liquid Glass Menu.
#[derive(Debug, Clone)]
pub struct PopoverState {
    pub antigravity_connected: bool,
    pub status_pill_text: String,
    pub toast_override: Option<(String, Instant)>,
    pub voice_call_open: bool,
    pub active_mode: OperatingMode,
    pub drawer_open: bool,
    pub hovered_button: Option<PopoverAction>,
    pub hover_pos: Option<(f32, f32)>,
    pub adaptive_tint: [u8; 4],
}

impl Default for PopoverState {
    fn default() -> Self {
        Self {
            antigravity_connected: false,
            status_pill_text: "Not Connected".to_string(),
            toast_override: None,
            voice_call_open: false,
            active_mode: OperatingMode::Skydive,
            drawer_open: false,
            hovered_button: None,
            hover_pos: None,
            adaptive_tint: DEFAULT_GLASS_TINT,
        }
    }
}

impl PopoverState {
    pub fn set_antigravity_connected(&mut self, connected: bool) {
        self.antigravity_connected = connected;
        self.status_pill_text = if connected {
            "Antigravity Ready".to_string()
        } else {
            "Not Connected".to_string()
        };
    }

    pub fn refresh_connection_status(&mut self) {
        let connected = crate::installer::is_antigravity_connected();
        self.set_antigravity_connected(connected);
    }

    pub fn set_toast(&mut self, text: String, ttl_ms: u64) {
        self.toast_override = Some((text, Instant::now() + Duration::from_millis(ttl_ms.max(500))));
    }

    pub fn active_toast(&self) -> Option<&str> {
        if let Some((text, deadline)) = &self.toast_override {
            if Instant::now() < *deadline {
                return Some(text.as_str());
            }
        }
        None
    }

    pub fn effective_status_text(&self) -> &str {
        self.active_toast().unwrap_or(self.status_pill_text.as_str())
    }

    pub fn expire_toast_if_needed(&mut self) -> bool {
        if let Some((_, deadline)) = &self.toast_override {
            if Instant::now() >= *deadline {
                self.toast_override = None;
                return true;
            }
        }
        false
    }
}

// ---------------------------------------------------------------------------
// More Drawer (Speed, Quick Open, Setup Tools) Hit-Testing & State
// ---------------------------------------------------------------------------

/// Which inline quick-add field is currently focused inside the More Drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawerAddField {
    Title,
    Target,
}

/// Actionable hit target inside the v5.0 More Drawer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrawerAction {
    Close,
    SelectPace(PaceMode),
    RunTask(String),
    RemoveTask(String),
    ScrollTasksUp,
    ScrollTasksDown,
    OpenAddForm,
    FocusAddTitle,
    FocusAddTarget,
    SaveNewTask,
    CancelAddForm,
    CreateDesktopShortcut,
    InstallFlBridge,
}

/// Visual state backing the v5.0 More Drawer.
#[derive(Debug, Clone)]
pub struct DrawerState {
    pub pace: PaceMode,
    pub tasks: Vec<QuickTask>,
    pub task_scroll: usize,
    pub hovered_task_id: Option<String>,
    pub hovered_pace: Option<PaceMode>,
    pub hovered_setup: Option<u8>,
    pub adding_custom: bool,
    pub new_title: String,
    pub new_target: String,
    pub active_field: DrawerAddField,
    pub hover_pos: Option<(f32, f32)>,
    pub adaptive_tint: [u8; 4],
}

impl Default for DrawerState {
    fn default() -> Self {
        Self {
            pace: PaceMode::Fast,
            tasks: builtin_quick_tasks(),
            task_scroll: 0,
            hovered_task_id: None,
            hovered_pace: None,
            hovered_setup: None,
            adding_custom: false,
            new_title: String::new(),
            new_target: String::new(),
            active_field: DrawerAddField::Title,
            hover_pos: None,
            adaptive_tint: DEFAULT_GLASS_TINT,
        }
    }
}

impl DrawerState {
    pub fn sync_from_config(&mut self, config: &ConfigStore) {
        self.tasks = config.all_quick_tasks();
        self.pace = config.pace();
        self.clamp_scroll();
    }

    pub fn max_scroll(&self) -> usize {
        self.tasks.len().saturating_sub(4)
    }

    pub fn scroll_offset(&self) -> usize {
        self.task_scroll.min(self.max_scroll())
    }

    pub fn clamp_scroll(&mut self) {
        self.task_scroll = self.task_scroll.min(self.max_scroll());
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let next = (self.scroll_offset() as isize + delta).clamp(0, self.max_scroll() as isize);
        self.task_scroll = next as usize;
    }

    /// Commit the inline `+ Add` form into a `QuickTask` if title is non-empty.
    pub fn build_new_custom_task(&mut self) -> Option<QuickTask> {
        let title = self.new_title.trim().to_string();
        if title.is_empty() {
            return None;
        }
        let target = self.new_target.trim().to_string();
        let (url, prompt_template, subtitle) =
            if target.starts_with("http://") || target.starts_with("https://") {
                (Some(target.clone()), None, "Open URL".to_string())
            } else if !target.is_empty() && !target.contains(' ') && target.contains('.') {
                (
                    Some(format!("https://{target}")),
                    None,
                    "Open site".to_string(),
                )
            } else if !target.is_empty() {
                (None, Some(target), "Quick command".to_string())
            } else {
                (None, Some(title.clone()), "Quick task".to_string())
            };

        self.adding_custom = false;
        self.new_title.clear();
        self.new_target.clear();
        let id = {
            let slug: String = title
                .to_ascii_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .split('-')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("-");
            if slug.is_empty() {
                format!("task-{}", uuid::Uuid::new_v4().simple())
            } else {
                format!("{slug}-{}", &uuid::Uuid::new_v4().simple().to_string()[..6])
            }
        };
        Some(QuickTask {
            id,
            title,
            subtitle,
            icon: "custom".to_string(),
            url,
            prompt_template,
            app_name: Some("chrome".to_string()),
            builtin: false,
        })
    }
}

/// Shared layout metrics for the More Drawer (all coordinates in `DRAWER_WIDTH × DRAWER_HEIGHT` space).
struct DrawerLayout {
    content_x: f32,
    content_w: f32,
    close_x: f32,
    close_y: f32,
    close_r: f32,
    pace_y: f32,
    pace_h: f32,
    scroll_up_x: f32,
    scroll_dn_x: f32,
    scroll_w: f32,
    add_btn_x: f32,
    add_btn_y: f32,
    add_btn_w: f32,
    add_btn_h: f32,
    tasks_y: f32,
    task_row_h: f32,
    setup_shortcut_y: f32,
    setup_fl_y: f32,
    setup_h: f32,
}

fn drawer_layout() -> DrawerLayout {
    let inner_x = GLASS_PAD;
    let inner_w = (DRAWER_WIDTH as f32) - GLASS_PAD * 2.0; // 232
    let content_x = inner_x + 12.0; // 20
    let content_w = inner_w - 24.0; // 208
    let add_btn_x = content_x + content_w - 48.0; // 180
    let add_btn_y = GLASS_PAD + 91.0; // 99
    let add_btn_h = 17.0;
    let scroll_w = 19.0;
    DrawerLayout {
        content_x,
        content_w,
        close_x: inner_x + inner_w - 22.0, // 218
        close_y: GLASS_PAD + 20.0,         // 28
        close_r: 11.0,
        pace_y: GLASS_PAD + 52.0, // 60
        pace_h: 30.0,
        scroll_up_x: add_btn_x - scroll_w * 2.0 - 8.0,
        scroll_dn_x: add_btn_x - scroll_w - 4.0,
        scroll_w,
        add_btn_x,
        add_btn_y,
        add_btn_w: 48.0,
        add_btn_h,
        tasks_y: GLASS_PAD + 112.0, // 120
        task_row_h: 27.0,
        setup_shortcut_y: GLASS_PAD + 245.0, // 253
        setup_fl_y: GLASS_PAD + 274.0,       // 282
        setup_h: 25.0,
    }
}

/// Hit-test local coordinates `(x, y)` inside the More Drawer surface (`248×324`).
pub fn hit_test_drawer(x: f32, y: f32, state: &DrawerState) -> Option<DrawerAction> {
    let l = drawer_layout();

    if (x - l.close_x).hypot(y - l.close_y) <= l.close_r + 4.0 {
        return Some(DrawerAction::Close);
    }

    if state.adding_custom {
        let form_x = l.content_x;
        let form_w = l.content_w;
        if x >= form_x && x <= form_x + form_w && y >= 72.0 && y <= 104.0 {
            return Some(DrawerAction::FocusAddTitle);
        }
        if x >= form_x && x <= form_x + form_w && y >= 126.0 && y <= 158.0 {
            return Some(DrawerAction::FocusAddTarget);
        }
        let half = (form_w - 8.0) * 0.5;
        if x >= form_x && x <= form_x + half && y >= 256.0 && y <= 290.0 {
            return Some(DrawerAction::SaveNewTask);
        }
        if x >= form_x + half + 8.0 && x <= form_x + form_w && y >= 256.0 && y <= 290.0 {
            return Some(DrawerAction::CancelAddForm);
        }
        return None;
    }

    // 1. Cursor Speed 3-way segmented control (`Slow` | `Skydive` | `Fast`)
    if x >= l.content_x && x <= l.content_x + l.content_w && y >= l.pace_y && y <= l.pace_y + l.pace_h
    {
        let seg_w = l.content_w / 3.0;
        let idx = ((x - l.content_x) / seg_w).floor().clamp(0.0, 2.0) as usize;
        let pace = match idx {
            0 => PaceMode::Smooth,
            1 => PaceMode::Fast,
            _ => PaceMode::Insane,
        };
        return Some(DrawerAction::SelectPace(pace));
    }

    // 2. Scroll chevrons (only when >4 Quick Open items) and "+ Add" quick button
    if state.tasks.len() > 4
        && y >= l.add_btn_y - 2.0
        && y <= l.add_btn_y + l.add_btn_h + 2.0
    {
        if x >= l.scroll_up_x && x <= l.scroll_up_x + l.scroll_w {
            return Some(DrawerAction::ScrollTasksUp);
        }
        if x >= l.scroll_dn_x && x <= l.scroll_dn_x + l.scroll_w {
            return Some(DrawerAction::ScrollTasksDown);
        }
    }
    if x >= l.add_btn_x - 2.0
        && x <= l.add_btn_x + l.add_btn_w + 2.0
        && y >= l.add_btn_y - 2.0
        && y <= l.add_btn_y + l.add_btn_h + 2.0
    {
        return Some(DrawerAction::OpenAddForm);
    }

    // 3. Quick Open task rows (4 visible viewport rows backed by `task_scroll` when >4 tasks)
    let scroll = state.scroll_offset();
    for (idx, task) in state.tasks.iter().skip(scroll).take(4).enumerate() {
        let ry = l.tasks_y + (idx as f32) * (l.task_row_h + 3.0);
        if x >= l.content_x && x <= l.content_x + l.content_w && y >= ry && y <= ry + l.task_row_h {
            if !task.builtin && x >= l.content_x + l.content_w - 22.0 {
                return Some(DrawerAction::RemoveTask(task.id.clone()));
            }
            return Some(DrawerAction::RunTask(task.id.clone()));
        }
    }

    // 4. Setup Tools
    if x >= l.content_x && x <= l.content_x + l.content_w {
        if y >= l.setup_shortcut_y && y <= l.setup_shortcut_y + l.setup_h {
            return Some(DrawerAction::CreateDesktopShortcut);
        }
        if y >= l.setup_fl_y && y <= l.setup_fl_y + l.setup_h {
            return Some(DrawerAction::InstallFlBridge);
        }
    }

    None
}

// ---------------------------------------------------------------------------
// Vector Icon Primitives
// ---------------------------------------------------------------------------

#[inline]
fn rgba_alpha(rgb: [u8; 4], alpha: f32) -> Color {
    Color::from_rgba8(rgb[0], rgb[1], rgb[2], (alpha.clamp(0.0, 1.0) * 255.0) as u8)
}

fn draw_outlined_cursor(pixmap: &mut Pixmap, x: f32, y: f32, scale: f32, rgb: [u8; 3], filled: bool) {
    let Some(ptr) = build_pointer_path(scale) else {
        return;
    };
    let xf = Transform::from_translate(x, y);
    if filled {
        let mut fill = Paint::default();
        fill.set_color(Color::from_rgba8(rgb[0], rgb[1], rgb[2], 78));
        fill.anti_alias = true;
        pixmap.fill_path(&ptr, &fill, FillRule::Winding, xf, None);
    }
    let mut stroke_p = Paint::default();
    stroke_p.set_color(Color::from_rgba8(rgb[0], rgb[1], rgb[2], 248));
    stroke_p.anti_alias = true;
    pixmap.stroke_path(
        &ptr,
        &stroke_p,
        &Stroke {
            width: 1.45,
            line_join: LineJoin::Round,
            line_cap: LineCap::Round,
            ..Stroke::default()
        },
        xf,
        None,
    );
}

fn draw_mic_row_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, active: bool, col: Color) {
    let mut p = Paint::default();
    p.set_color(col);
    p.anti_alias = true;
    if let Some(head) = rounded_rect_path(cx - 2.6, cy - 6.8, 5.2, 8.2, 2.6) {
        pixmap.fill_path(&head, &p, FillRule::Winding, Transform::identity(), None);
    }
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 4.8, cy - 1.0);
    pb.quad_to(cx - 4.8, cy + 4.0, cx, cy + 4.0);
    pb.quad_to(cx + 4.8, cy + 4.0, cx + 4.8, cy - 1.0);
    pb.move_to(cx, cy + 4.0);
    pb.line_to(cx, cy + 6.8);
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(
            &path,
            &p,
            &Stroke {
                width: 1.45,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }
    if active {
        stroke_circle(pixmap, cx, cy, 9.5, 1.2, Color::from_rgba8(52, 211, 153, 185));
    }
}

fn draw_link_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, col: Color) {
    let mut p = Paint::default();
    p.set_color(col);
    p.anti_alias = true;
    let st = Stroke {
        width: 1.55,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    let xf = Transform::from_rotate_at(-42.0, cx, cy);
    if let Some(a) = rounded_rect_path(cx - 8.2, cy - 3.4, 9.2, 6.8, 3.4) {
        pixmap.stroke_path(&a, &p, &st, xf, None);
    }
    if let Some(b) = rounded_rect_path(cx - 1.0, cy - 3.4, 9.2, 6.8, 3.4) {
        pixmap.stroke_path(&b, &p, &st, xf, None);
    }
}

fn draw_chevron_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, left: bool, col: Color) {
    let mut pb = PathBuilder::new();
    if left {
        pb.move_to(cx + 2.8, cy - 4.8);
        pb.line_to(cx - 2.4, cy);
        pb.line_to(cx + 2.8, cy + 4.8);
    } else {
        pb.move_to(cx - 2.4, cy - 4.8);
        pb.line_to(cx + 2.8, cy);
        pb.line_to(cx - 2.4, cy + 4.8);
    }
    if let Some(path) = pb.finish() {
        let mut p = Paint::default();
        p.set_color(col);
        p.anti_alias = true;
        pixmap.stroke_path(
            &path,
            &p,
            &Stroke {
                width: 1.7,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }
}

fn draw_close_glyph(pixmap: &mut Pixmap, cx: f32, cy: f32, half: f32, col: Color) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - half, cy - half);
    pb.line_to(cx + half, cy + half);
    pb.move_to(cx + half, cy - half);
    pb.line_to(cx - half, cy + half);
    if let Some(path) = pb.finish() {
        let mut p = Paint::default();
        p.set_color(col);
        p.anti_alias = true;
        pixmap.stroke_path(
            &path,
            &p,
            &Stroke {
                width: 1.55,
                line_cap: LineCap::Round,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }
}

fn draw_quick_task_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, icon: &str) {
    match icon {
        "youtube" => {
            if let Some(pill) = rounded_rect_path(cx - 8.5, cy - 6.0, 17.0, 12.0, 3.8) {
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(244, 63, 94, 240));
                p.anti_alias = true;
                pixmap.stroke_path(&pill, &p, &Stroke { width: 1.4, ..Stroke::default() }, Transform::identity(), None);
            }
            let mut tri = PathBuilder::new();
            tri.move_to(cx - 2.0, cy - 2.8);
            tri.line_to(cx + 3.0, cy);
            tri.line_to(cx - 2.0, cy + 2.8);
            tri.close();
            if let Some(path) = tri.finish() {
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(255, 224, 232, 246));
                p.anti_alias = true;
                pixmap.fill_path(&path, &p, FillRule::Winding, Transform::identity(), None);
            }
        }
        "chrome" => {
            stroke_circle(pixmap, cx, cy, 7.6, 1.9, Color::from_rgba8(56, 189, 248, 225));
            stroke_circle(pixmap, cx, cy, 3.3, 1.4, Color::from_rgba8(96, 165, 250, 248));
            fill_circle(pixmap, cx, cy - 6.8, 1.8, Color::from_rgba8(244, 63, 94, 240));
            fill_circle(pixmap, cx + 6.0, cy + 3.5, 1.8, Color::from_rgba8(251, 191, 36, 240));
            fill_circle(pixmap, cx - 6.0, cy + 3.5, 1.8, Color::from_rgba8(52, 211, 153, 240));
        }
        "github" => {
            stroke_circle(pixmap, cx, cy, 7.5, 1.4, Color::from_rgba8(244, 247, 255, 238));
            fill_circle(pixmap, cx - 2.2, cy - 0.8, 1.1, Color::from_rgba8(244, 247, 255, 240));
            fill_circle(pixmap, cx + 2.2, cy - 0.8, 1.1, Color::from_rgba8(244, 247, 255, 240));
        }
        _ => {
            if let Some(sq) = rounded_rect_path(cx - 7.0, cy - 7.0, 14.0, 14.0, 4.5) {
                let mut f = Paint::default();
                f.set_color(Color::from_rgba8(168, 85, 247, 64));
                f.anti_alias = true;
                pixmap.fill_path(&sq, &f, FillRule::Winding, Transform::identity(), None);
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(192, 132, 252, 224));
                p.anti_alias = true;
                pixmap.stroke_path(&sq, &p, &Stroke { width: 1.2, ..Stroke::default() }, Transform::identity(), None);
            }
            fill_circle(pixmap, cx, cy, 2.2, Color::from_rgba8(56, 189, 248, 240));
        }
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust tiny-skia Renderers (Dock Capsule, Main Menu, More Drawer)
// ---------------------------------------------------------------------------

/// Render Aether's compact right-side translucent Liquid Glass capsule (`62 × 188`, `r = 23px`).
pub fn render_dock_frame(
    pixmap: &mut Pixmap,
    frame: &OverlayFrame,
    mcp_connected: Option<bool>,
) {
    render_dock_frame_tinted(pixmap, frame, mcp_connected, DEFAULT_GLASS_TINT, false);
}

/// Render the right-side dock capsule with live adaptive tint and Voice Call active indicator.
pub fn render_dock_frame_tinted(
    pixmap: &mut Pixmap,
    frame: &OverlayFrame,
    mcp_connected: Option<bool>,
    tint: [u8; 4],
    voice_call_open: bool,
) {
    pixmap.fill(Color::TRANSPARENT);
    let inner_w = (pixmap.width() as f32) - GLASS_PAD * 2.0; // 46
    let radius = inner_w * 0.5; // Full pill curve: 23px
    draw_translucent_liquid_glass(pixmap, GLASS_PAD, radius, tint, None);

    let cx = (pixmap.width() as f32) * 0.5;
    for slot in 0..MAX_CURSORS {
        let cy = DOCK_FIRST_SLOT_Y + (slot as f32) * DOCK_SLOT_SPACING;
        let cursor_opt = frame.cursors.iter().find(|c| c.slot == slot);
        render_dock_slot(pixmap, cx, cy, slot, cursor_opt);
    }

    // Bottom live readiness dot (emerald = ready, cyan = active/call, amber = disconnected)
    let dot_y = (pixmap.height() as f32) - GLASS_PAD - 14.0;
    let connected = mcp_connected.unwrap_or(true);
    let dot_rgb = if frame.has_active_motion {
        [0x38, 0xBD, 0xF8, 0xFF]
    } else if voice_call_open {
        [0x34, 0xD3, 0x99, 0xFF]
    } else if connected {
        [0x34, 0xD3, 0x99, 0xFF]
    } else {
        [0xFB, 0xBF, 0x24, 0xFF]
    };
    fill_circle(pixmap, cx, dot_y, 5.2, rgba_alpha(dot_rgb, 0.24));
    fill_circle(pixmap, cx, dot_y, 2.7, rgba_alpha(dot_rgb, 0.96));
}

fn render_dock_slot(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    slot: usize,
    cursor_opt: Option<&CursorVisual>,
) {
    let default_rgba = crate::protocol::parse_hex_rgba(slot_color_hex(slot), 255);
    let (rgba, is_docked, breath, shimmer) = match cursor_opt {
        Some(c) => (
            c.rgba,
            matches!(c.state, CursorState::Docked) && !c.visible_on_overlay,
            c.breath_intensity.clamp(0.72, 1.0),
            c.shimmer_progress,
        ),
        None => (default_rgba, true, 0.88, None),
    };

    if slot == 0 {
        // Signature primary Skydive cursor orb
        fill_circle(pixmap, cx, cy, 12.2, rgba_alpha(rgba, 0.18 * breath));
        stroke_circle(pixmap, cx, cy, 12.5, 1.25, rgba_alpha(rgba, 0.78));
        if is_docked {
            if let Some(pointer) = build_pointer_path(0.56) {
                let xform = Transform::from_translate(cx - 3.4, cy - 5.2);
                let mut fill = Paint::default();
                fill.set_color(rgba_alpha(rgba, 0.92 * breath));
                fill.anti_alias = true;
                pixmap.fill_path(&pointer, &fill, FillRule::Winding, xform, None);

                let mut rim = Paint::default();
                rim.set_color(Color::from_rgba8(255, 255, 255, (228.0 * breath) as u8));
                rim.anti_alias = true;
                pixmap.stroke_path(
                    &pointer,
                    &rim,
                    &Stroke {
                        width: 1.0,
                        line_join: LineJoin::Round,
                        line_cap: LineCap::Round,
                        ..Stroke::default()
                    },
                    xform,
                    None,
                );
            }
        } else {
            stroke_circle(pixmap, cx, cy, 6.2, 1.35, rgba_alpha(rgba, 0.72));
            fill_circle(pixmap, cx, cy, 2.0, rgba_alpha(rgba, 0.65));
        }
    } else if is_docked {
        // Subtle compact Burst standby node
        fill_circle(pixmap, cx, cy, 5.2, rgba_alpha(rgba, 0.12 * breath));
        fill_circle(pixmap, cx, cy, 2.4, rgba_alpha(rgba, 0.56 * breath));
    } else {
        // Active Burst slot ring
        stroke_circle(pixmap, cx, cy, 5.8, 1.2, rgba_alpha(rgba, 0.72));
        fill_circle(pixmap, cx, cy, 1.8, rgba_alpha(rgba, 0.55));
    }

    if let Some(p) = shimmer {
        let t = p.clamp(0.0, 1.0);
        let fade = (1.0 - t).powf(1.4);
        let ring_r = 6.0 + 9.0 * t;
        stroke_circle(
            pixmap,
            cx,
            cy,
            ring_r,
            1.6 * (1.0 - 0.5 * t),
            Color::from_rgba8(255, 255, 255, (224.0 * fade) as u8),
        );
    }
}

/// Render the v5.0 Main Liquid Glass Menu (`356 × 324` surface, `r = 28px`, 2 modes + Quit).
pub fn render_popover_frame(pixmap: &mut Pixmap, state: &PopoverState) {
    pixmap.fill(Color::TRANSPARENT);
    draw_translucent_liquid_glass(
        pixmap,
        GLASS_PAD,
        CARD_CORNER_RADIUS,
        state.adaptive_tint,
        state.hover_pos,
    );

    let btns = popover_button_rects();

    // Header: cyan logo + "Aether" + live status pill + circular × close button
    fill_circle(pixmap, 36.0, GLASS_PAD + 28.0, 12.0, Color::from_rgba8(56, 189, 248, 38));
    draw_outlined_cursor(pixmap, 29.0, GLASS_PAD + 17.0, 1.08, [0x38, 0xBD, 0xF8], true);
    draw_text(
        pixmap,
        54.0,
        GLASS_PAD + 20.0,
        "Aether",
        1.32,
        Color::from_rgba8(248, 250, 252, 250),
    );

    // Status pill (positioned cleanly to the left of × button)
    let close_btn = &btns[0];
    let status_text = truncate_with_ellipsis(state.effective_status_text(), 132.0, 0.80);
    let (tw, th) = measure_text(&status_text, 0.80);
    let pill_w = tw + 22.0;
    let pill_h = 22.0_f32;
    let pill_x = close_btn.x - 8.0 - pill_w;
    let pill_y = GLASS_PAD + 15.0;
    let status_rgb = if let Some(toast) = state.active_toast() {
        let lower = toast.to_ascii_lowercase();
        if lower.contains("failed") || lower.contains("error") || lower.contains("not found") {
            [0xFB, 0x71, 0x85, 0xFF]
        } else if lower.contains("ready") || lower.contains("created") {
            [0x34, 0xD3, 0x99, 0xFF]
        } else {
            [0x38, 0xBD, 0xF8, 0xFF]
        }
    } else if state.antigravity_connected {
        [0x34, 0xD3, 0x99, 0xFF]
    } else {
        [0xFB, 0xBF, 0x24, 0xFF]
    };
    if let Some(pill) = rounded_rect_path(pill_x, pill_y, pill_w, pill_h, pill_h * 0.5) {
        let mut pf = Paint::default();
        pf.set_color(rgba_alpha(status_rgb, 0.16));
        pf.anti_alias = true;
        pixmap.fill_path(&pill, &pf, FillRule::Winding, Transform::identity(), None);
        let mut pr = Paint::default();
        pr.set_color(rgba_alpha(status_rgb, 0.44));
        pr.anti_alias = true;
        pixmap.stroke_path(&pill, &pr, &Stroke { width: 1.0, ..Stroke::default() }, Transform::identity(), None);
    }
    fill_circle(pixmap, pill_x + 9.0, pill_y + pill_h * 0.5, 2.8, rgba_alpha(status_rgb, 0.96));
    draw_text(
        pixmap,
        pill_x + 16.0,
        pill_y + (pill_h - th) * 0.5 + 0.5,
        &status_text,
        0.80,
        Color::from_rgba8(240, 249, 255, 244),
    );

    // Circular × close button
    let close_hovered = state.hovered_button == Some(PopoverAction::ClosePopover);
    let close_cx = close_btn.x + close_btn.w * 0.5;
    let close_cy = close_btn.y + close_btn.h * 0.5;
    fill_circle(
        pixmap,
        close_cx,
        close_cy,
        11.0,
        Color::from_rgba8(255, 255, 255, if close_hovered { 48 } else { 20 }),
    );
    draw_close_glyph(pixmap, close_cx, close_cy, 3.6, Color::from_rgba8(240, 246, 255, 236));

    // Action rows (Live Voice, Connect Antigravity, More)
    for btn in &btns[1..4] {
        let active_voice = btn.action == PopoverAction::ToggleVoiceCall && state.voice_call_open;
        let more_open = btn.action == PopoverAction::ToggleMore && state.drawer_open;
        let hovered = state.hovered_button == Some(btn.action) || more_open;
        let Some(rect_path) = rounded_rect_path(btn.x, btn.y, btn.w, btn.h, btn.h * 0.5) else {
            continue;
        };

        let (bg, rim) = if active_voice {
            (
                Color::from_rgba8(16, 185, 129, if hovered { 92 } else { 66 }),
                Color::from_rgba8(110, 231, 183, 152),
            )
        } else if hovered {
            (
                Color::from_rgba8(255, 255, 255, 42),
                Color::from_rgba8(224, 242, 254, 148),
            )
        } else {
            (
                Color::from_rgba8(255, 255, 255, 20),
                Color::from_rgba8(255, 255, 255, 62),
            )
        };
        let mut bf = Paint::default();
        bf.set_color(bg);
        bf.anti_alias = true;
        pixmap.fill_path(&rect_path, &bf, FillRule::Winding, Transform::identity(), None);
        let mut br = Paint::default();
        br.set_color(rim);
        br.anti_alias = true;
        pixmap.stroke_path(&rect_path, &br, &Stroke { width: 1.0, ..Stroke::default() }, Transform::identity(), None);

        let cy = btn.y + btn.h * 0.5;
        let icon_col = Color::from_rgba8(244, 247, 255, 242);
        match btn.action {
            PopoverAction::ToggleVoiceCall => {
                draw_mic_row_icon(pixmap, btn.x + 24.0, cy, state.voice_call_open, icon_col);
                let label = if state.voice_call_open {
                    "End Live Voice"
                } else {
                    "Start Live Voice"
                };
                draw_text(pixmap, btn.x + 48.0, cy - 5.5, label, 1.04, Color::from_rgba8(248, 250, 252, 248));
                let badge = if state.voice_call_open { "ON" } else { "OFF" };
                let badge_col = if state.voice_call_open {
                    Color::from_rgba8(110, 231, 183, 245)
                } else {
                    Color::from_rgba8(186, 204, 228, 195)
                };
                let (bw, bh) = measure_text(badge, 0.78);
                draw_text(pixmap, btn.x + btn.w - 18.0 - bw, cy - bh * 0.5 + 0.5, badge, 0.78, badge_col);
            }
            PopoverAction::ConnectAntigravity => {
                draw_link_icon(pixmap, btn.x + 24.0, cy, icon_col);
                let label = if state.antigravity_connected {
                    "Re-sync Antigravity"
                } else {
                    "Connect Antigravity"
                };
                draw_text(pixmap, btn.x + 48.0, cy - 5.5, label, 1.02, Color::from_rgba8(244, 247, 255, 246));
            }
            PopoverAction::ToggleMore => {
                if state.drawer_open {
                    draw_chevron_icon(pixmap, btn.x + 24.0, cy, true, icon_col);
                } else {
                    for dx in [-5.5, 0.0, 5.5] {
                        fill_circle(pixmap, btn.x + 24.0 + dx, cy, 1.8, icon_col);
                    }
                    draw_chevron_icon(pixmap, btn.x + btn.w - 20.0, cy, false, icon_col);
                }
                draw_text(pixmap, btn.x + 48.0, cy - 5.5, btn.label, 1.02, Color::from_rgba8(244, 247, 255, 246));
            }
            _ => {}
        }
    }

    // Footer left: 2-mode segmented pill (`Skydive` | `Burst` — NO Team mode!)
    let sky = &btns[4];
    let burst = &btns[5];
    let tray_x = sky.x;
    let tray_y = sky.y;
    let tray_w = sky.w + burst.w;
    let tray_h = sky.h;

    if let Some(tray) = rounded_rect_path(tray_x, tray_y, tray_w, tray_h, 22.0) {
        let mut tf = Paint::default();
        tf.set_color(Color::from_rgba8(14, 18, 34, 96));
        tf.anti_alias = true;
        pixmap.fill_path(&tray, &tf, FillRule::Winding, Transform::identity(), None);
        let mut tr = Paint::default();
        tr.set_color(Color::from_rgba8(255, 255, 255, 68));
        tr.anti_alias = true;
        pixmap.stroke_path(&tray, &tr, &Stroke { width: 1.0, ..Stroke::default() }, Transform::identity(), None);
    }

    let mid_x = tray_x + tray_w * 0.5;
    let mut sep = PathBuilder::new();
    sep.move_to(mid_x, tray_y + 12.0);
    sep.line_to(mid_x, tray_y + tray_h - 12.0);
    if let Some(line) = sep.finish() {
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(255, 255, 255, 36));
        pixmap.stroke_path(&line, &p, &Stroke { width: 1.0, ..Stroke::default() }, Transform::identity(), None);
    }

    for btn in [sky, burst] {
        let PopoverAction::SelectMode(mode) = btn.action else {
            continue;
        };
        let active = state.active_mode == mode;
        let hovered = state.hovered_button == Some(btn.action);
        let seg_cx = btn.x + btn.w * 0.5;
        let icon_cy = btn.y + 24.0;
        let active_rgb = match mode {
            OperatingMode::Skydive => [0x38, 0xBD, 0xF8],
            OperatingMode::Burst => [0xA7, 0x8B, 0xFA],
        };

        if active {
            if let Some(hl) = rounded_rect_path(btn.x + 3.0, btn.y + 3.0, btn.w - 6.0, tray_h - 6.0, 19.0) {
                let mut hf = Paint::default();
                hf.set_color(Color::from_rgba8(active_rgb[0], active_rgb[1], active_rgb[2], 42));
                hf.anti_alias = true;
                pixmap.fill_path(&hl, &hf, FillRule::Winding, Transform::identity(), None);
            }
            let mut gl = PathBuilder::new();
            gl.move_to(btn.x + 18.0, btn.y + tray_h - 2.0);
            gl.line_to(btn.x + btn.w - 18.0, btn.y + tray_h - 2.0);
            if let Some(line) = gl.finish() {
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(active_rgb[0], active_rgb[1], active_rgb[2], 236));
                p.anti_alias = true;
                pixmap.stroke_path(&line, &p, &Stroke { width: 2.2, line_cap: LineCap::Round, ..Stroke::default() }, Transform::identity(), None);
            }
        } else if hovered {
            if let Some(hl) = rounded_rect_path(btn.x + 3.0, btn.y + 3.0, btn.w - 6.0, tray_h - 6.0, 19.0) {
                let mut hf = Paint::default();
                hf.set_color(Color::from_rgba8(255, 255, 255, 22));
                hf.anti_alias = true;
                pixmap.fill_path(&hl, &hf, FillRule::Winding, Transform::identity(), None);
            }
        }

        match mode {
            OperatingMode::Skydive => {
                draw_outlined_cursor(pixmap, seg_cx - 5.0, icon_cy - 9.0, 0.96, [0x38, 0xBD, 0xF8], active);
            }
            OperatingMode::Burst => {
                let v = [0xA7, 0x8B, 0xFA];
                draw_outlined_cursor(pixmap, seg_cx - 14.0, icon_cy - 4.0, 0.50, v, false);
                draw_outlined_cursor(pixmap, seg_cx - 3.0, icon_cy - 9.0, 0.54, v, active);
                draw_outlined_cursor(pixmap, seg_cx + 9.0, icon_cy - 4.0, 0.50, v, false);
            }
        }
        draw_text_centered(
            pixmap,
            seg_cx,
            btn.y + 51.0,
            btn.label,
            0.94,
            if active {
                Color::from_rgba8(248, 250, 252, 252)
            } else {
                Color::from_rgba8(204, 214, 232, 220)
            },
        );
    }

    // Footer right: Quit pill
    let quit = &btns[6];
    let quit_hovered = state.hovered_button == Some(PopoverAction::Quit);
    if let Some(qp) = rounded_rect_path(quit.x, quit.y, quit.w, quit.h, quit.h * 0.5) {
        let mut qf = Paint::default();
        qf.set_color(if quit_hovered {
            Color::from_rgba8(239, 68, 68, 168)
        } else {
            Color::from_rgba8(239, 68, 68, 42)
        });
        qf.anti_alias = true;
        pixmap.fill_path(&qp, &qf, FillRule::Winding, Transform::identity(), None);
        let mut qr = Paint::default();
        qr.set_color(Color::from_rgba8(252, 165, 165, if quit_hovered { 200 } else { 96 }));
        qr.anti_alias = true;
        pixmap.stroke_path(&qp, &qr, &Stroke { width: 1.0, ..Stroke::default() }, Transform::identity(), None);
    }
    draw_text_centered(
        pixmap,
        quit.x + quit.w * 0.5,
        quit.y + quit.h * 0.5 + 0.5,
        "Quit",
        0.92,
        Color::from_rgba8(254, 242, 242, 246),
    );
}

/// Render the v5.0 More Drawer (`248 × 324` surface, `r = 28px`):
/// Cursor Speed (`Slow` | `Skydive` | `Fast`), Quick Open (+ inline add), and Setup Tools.
pub fn render_drawer_frame(pixmap: &mut Pixmap, state: &DrawerState) {
    pixmap.fill(Color::TRANSPARENT);
    draw_translucent_liquid_glass(
        pixmap,
        GLASS_PAD,
        CARD_CORNER_RADIUS,
        state.adaptive_tint,
        state.hover_pos,
    );

    let l = drawer_layout();

    // Header + × close button
    draw_text(
        pixmap,
        l.content_x,
        GLASS_PAD + 14.0,
        if state.adding_custom { "Add Quick Task" } else { "More" },
        1.08,
        Color::from_rgba8(248, 250, 252, 248),
    );
    fill_circle(pixmap, l.close_x, l.close_y, l.close_r, Color::from_rgba8(255, 255, 255, 22));
    draw_close_glyph(pixmap, l.close_x, l.close_y, 3.4, Color::from_rgba8(240, 246, 255, 236));

    if state.adding_custom {
        let fx = l.content_x;
        let fw = l.content_w;
        draw_text(pixmap, fx, 56.0, "TITLE", 0.72, Color::from_rgba8(190, 204, 228, 215));
        if let Some(r) = rounded_rect_path(fx, 72.0, fw, 32.0, 12.0) {
            let mut f = Paint::default();
            f.set_color(Color::from_rgba8(12, 16, 30, 132));
            f.anti_alias = true;
            pixmap.fill_path(&r, &f, FillRule::Winding, Transform::identity(), None);
            let mut p = Paint::default();
            p.set_color(if state.active_field == DrawerAddField::Title {
                Color::from_rgba8(56, 189, 248, 225)
            } else {
                Color::from_rgba8(255, 255, 255, 64)
            });
            p.anti_alias = true;
            pixmap.stroke_path(&r, &p, &Stroke { width: 1.1, ..Stroke::default() }, Transform::identity(), None);
        }
        let t_disp = if state.new_title.is_empty() { "e.g. Docs RS" } else { state.new_title.as_str() };
        draw_text(
            pixmap,
            fx + 10.0,
            82.0,
            &truncate_with_ellipsis(t_disp, fw - 20.0, 0.86),
            0.86,
            if state.new_title.is_empty() {
                Color::from_rgba8(168, 182, 208, 165)
            } else {
                Color::from_rgba8(248, 250, 252, 248)
            },
        );

        draw_text(pixmap, fx, 110.0, "URL OR COMMAND", 0.72, Color::from_rgba8(190, 204, 228, 215));
        if let Some(r) = rounded_rect_path(fx, 126.0, fw, 32.0, 12.0) {
            let mut f = Paint::default();
            f.set_color(Color::from_rgba8(12, 16, 30, 132));
            f.anti_alias = true;
            pixmap.fill_path(&r, &f, FillRule::Winding, Transform::identity(), None);
            let mut p = Paint::default();
            p.set_color(if state.active_field == DrawerAddField::Target {
                Color::from_rgba8(56, 189, 248, 225)
            } else {
                Color::from_rgba8(255, 255, 255, 64)
            });
            p.anti_alias = true;
            pixmap.stroke_path(&r, &p, &Stroke { width: 1.1, ..Stroke::default() }, Transform::identity(), None);
        }
        let u_disp = if state.new_target.is_empty() { "https://..." } else { state.new_target.as_str() };
        draw_text(
            pixmap,
            fx + 10.0,
            136.0,
            &truncate_with_ellipsis(u_disp, fw - 20.0, 0.82),
            0.82,
            if state.new_target.is_empty() {
                Color::from_rgba8(168, 182, 208, 165)
            } else {
                Color::from_rgba8(248, 250, 252, 248)
            },
        );

        let half = (fw - 8.0) * 0.5;
        if let Some(sr) = rounded_rect_path(fx, 256.0, half, 34.0, 17.0) {
            let mut f = Paint::default();
            f.set_color(Color::from_rgba8(56, 189, 248, 178));
            f.anti_alias = true;
            pixmap.fill_path(&sr, &f, FillRule::Winding, Transform::identity(), None);
            draw_text_centered(pixmap, fx + half * 0.5, 273.0, "Save", 0.92, Color::WHITE);
        }
        if let Some(cr) = rounded_rect_path(fx + half + 8.0, 256.0, half, 34.0, 17.0) {
            let mut f = Paint::default();
            f.set_color(Color::from_rgba8(255, 255, 255, 28));
            f.anti_alias = true;
            pixmap.fill_path(&cr, &f, FillRule::Winding, Transform::identity(), None);
            draw_text_centered(pixmap, fx + half + 8.0 + half * 0.5, 273.0, "Cancel", 0.92, Color::from_rgba8(236, 241, 252, 242));
        }
        return;
    }

    // 1. CURSOR SPEED section (`Slow` | `Skydive` | `Fast`)
    draw_text(pixmap, l.content_x, GLASS_PAD + 38.0, "CURSOR SPEED", 0.68, Color::from_rgba8(186, 204, 228, 205));
    if let Some(pill) = rounded_rect_path(l.content_x, l.pace_y, l.content_w, l.pace_h, l.pace_h * 0.5) {
        let mut tf = Paint::default();
        tf.set_color(Color::from_rgba8(12, 16, 32, 92));
        tf.anti_alias = true;
        pixmap.fill_path(&pill, &tf, FillRule::Winding, Transform::identity(), None);
        let mut tr = Paint::default();
        tr.set_color(Color::from_rgba8(255, 255, 255, 62));
        tr.anti_alias = true;
        pixmap.stroke_path(&pill, &tr, &Stroke { width: 1.0, ..Stroke::default() }, Transform::identity(), None);
    }
    let seg_w = l.content_w / 3.0;
    for (idx, (pace, label)) in [
        (PaceMode::Smooth, "Slow"),
        (PaceMode::Fast, "Skydive"),
        (PaceMode::Insane, "Fast"),
    ]
    .into_iter()
    .enumerate()
    {
        let sx = l.content_x + (idx as f32) * seg_w;
        let active = state.pace == pace;
        let hovered = state.hovered_pace == Some(pace);
        if active || hovered {
            if let Some(hl) = rounded_rect_path(sx + 2.0, l.pace_y + 2.0, seg_w - 4.0, l.pace_h - 4.0, (l.pace_h - 4.0) * 0.5) {
                let mut hf = Paint::default();
                hf.set_color(if active {
                    Color::from_rgba8(56, 189, 248, 120)
                } else {
                    Color::from_rgba8(255, 255, 255, 28)
                });
                hf.anti_alias = true;
                pixmap.fill_path(&hl, &hf, FillRule::Winding, Transform::identity(), None);
            }
        }
        draw_text_centered(
            pixmap,
            sx + seg_w * 0.5,
            l.pace_y + l.pace_h * 0.5 + 0.5,
            label,
            0.78,
            if active {
                Color::from_rgba8(255, 255, 255, 252)
            } else {
                Color::from_rgba8(206, 218, 236, 218)
            },
        );
    }

    // 2. QUICK OPEN section + optional scroll controls (>4 tasks) + compact "+ Add" pill
    draw_text(pixmap, l.content_x, GLASS_PAD + 95.0, "QUICK OPEN", 0.68, Color::from_rgba8(186, 204, 228, 205));
    let scroll = state.scroll_offset();
    if state.tasks.len() > 4 {
        let can_up = scroll > 0;
        let can_dn = scroll < state.max_scroll();
        for (btn_x, up, enabled) in [
            (l.scroll_up_x, true, can_up),
            (l.scroll_dn_x, false, can_dn),
        ] {
            if let Some(sp) = rounded_rect_path(btn_x, l.add_btn_y, l.scroll_w, l.add_btn_h, l.add_btn_h * 0.5) {
                let mut sf = Paint::default();
                sf.set_color(Color::from_rgba8(255, 255, 255, if enabled { 28 } else { 10 }));
                sf.anti_alias = true;
                pixmap.fill_path(&sp, &sf, FillRule::Winding, Transform::identity(), None);
                let cx = btn_x + l.scroll_w * 0.5;
                let cy = l.add_btn_y + l.add_btn_h * 0.5;
                let mut pb = PathBuilder::new();
                if up {
                    pb.move_to(cx - 3.2, cy + 1.8);
                    pb.line_to(cx, cy - 2.0);
                    pb.line_to(cx + 3.2, cy + 1.8);
                } else {
                    pb.move_to(cx - 3.2, cy - 1.8);
                    pb.line_to(cx, cy + 2.0);
                    pb.line_to(cx + 3.2, cy - 1.8);
                }
                if let Some(tri) = pb.finish() {
                    let mut p = Paint::default();
                    p.set_color(Color::from_rgba8(240, 249, 255, if enabled { 235 } else { 90 }));
                    p.anti_alias = true;
                    pixmap.stroke_path(
                        &tri,
                        &p,
                        &Stroke {
                            width: 1.4,
                            line_cap: LineCap::Round,
                            line_join: LineJoin::Round,
                            ..Stroke::default()
                        },
                        Transform::identity(),
                        None,
                    );
                }
            }
        }
    }
    if let Some(ap) = rounded_rect_path(l.add_btn_x, l.add_btn_y, l.add_btn_w, l.add_btn_h, l.add_btn_h * 0.5) {
        let mut af = Paint::default();
        af.set_color(Color::from_rgba8(255, 255, 255, 28));
        af.anti_alias = true;
        pixmap.fill_path(&ap, &af, FillRule::Winding, Transform::identity(), None);
        draw_text_centered(
            pixmap,
            l.add_btn_x + l.add_btn_w * 0.5,
            l.add_btn_y + l.add_btn_h * 0.5 + 0.5,
            "+ Add",
            0.68,
            Color::from_rgba8(240, 249, 255, 242),
        );
    }

    for (idx, task) in state.tasks.iter().skip(scroll).take(4).enumerate() {
        let ry = l.tasks_y + (idx as f32) * (l.task_row_h + 3.0);
        let hovered = state.hovered_task_id.as_deref() == Some(task.id.as_str());
        if let Some(row_r) = rounded_rect_path(l.content_x, ry, l.content_w, l.task_row_h, 11.0) {
            let mut rf = Paint::default();
            rf.set_color(Color::from_rgba8(255, 255, 255, if hovered { 38 } else { 14 }));
            rf.anti_alias = true;
            pixmap.fill_path(&row_r, &rf, FillRule::Winding, Transform::identity(), None);
        }
        draw_quick_task_icon(pixmap, l.content_x + 15.0, ry + l.task_row_h * 0.5, &task.icon);
        draw_text(
            pixmap,
            l.content_x + 32.0,
            ry + 8.0,
            &truncate_with_ellipsis(&task.title, l.content_w - 58.0, 0.88),
            0.88,
            Color::from_rgba8(246, 249, 255, 246),
        );
        if !task.builtin {
            draw_close_glyph(
                pixmap,
                l.content_x + l.content_w - 13.0,
                ry + l.task_row_h * 0.5,
                3.0,
                Color::from_rgba8(251, 113, 133, 224),
            );
        }
    }

    // 3. SETUP TOOLS section
    draw_text(pixmap, l.content_x, GLASS_PAD + 232.0, "SETUP TOOLS", 0.68, Color::from_rgba8(186, 204, 228, 205));
    for (idx, (ry, label)) in [
        (l.setup_shortcut_y, "Desktop Shortcut"),
        (l.setup_fl_y, "FL Studio Bridge"),
    ]
    .into_iter()
    .enumerate()
    {
        let hovered = state.hovered_setup == Some(idx as u8);
        if let Some(sr) = rounded_rect_path(l.content_x, ry, l.content_w, l.setup_h, l.setup_h * 0.5) {
            let mut sf = Paint::default();
            sf.set_color(Color::from_rgba8(255, 255, 255, if hovered { 38 } else { 18 }));
            sf.anti_alias = true;
            pixmap.fill_path(&sr, &sf, FillRule::Winding, Transform::identity(), None);
            let mut sp = Paint::default();
            sp.set_color(Color::from_rgba8(255, 255, 255, if hovered { 108 } else { 52 }));
            sp.anti_alias = true;
            pixmap.stroke_path(&sr, &sp, &Stroke { width: 0.9, ..Stroke::default() }, Transform::identity(), None);
        }
        draw_text_centered(
            pixmap,
            l.content_x + l.content_w * 0.5,
            ry + l.setup_h * 0.5 + 0.5,
            label,
            0.80,
            Color::from_rgba8(240, 246, 255, 242),
        );
    }
}

// ---------------------------------------------------------------------------
// Cross-Platform RightCursorDock Controller
// ---------------------------------------------------------------------------

/// High-level right-side Liquid Glass dock + v5.0 Main Menu + More Drawer holder.
pub struct RightCursorDock {
    geometry: DockGeometry,
    dock_pixmap: Pixmap,
    popover_pixmap: Pixmap,
    drawer_pixmap: Pixmap,
    popover_state: PopoverState,
    drawer_state: DrawerState,
    dock_tint: [u8; 4],
    popover_visible: bool,
    drawer_visible: bool,
    dock_visible: bool,
}

impl RightCursorDock {
    pub fn new(work_left: i32, work_top: i32, work_w: i32, work_h: i32) -> Self {
        let geometry = compute_dock_geometry(work_left, work_top, work_w, work_h);
        Self {
            geometry,
            dock_pixmap: Pixmap::new(DOCK_WIDTH, DOCK_HEIGHT).expect("valid dock pixmap"),
            popover_pixmap: Pixmap::new(POPOVER_WIDTH, POPOVER_HEIGHT).expect("valid popover pixmap"),
            drawer_pixmap: Pixmap::new(DRAWER_WIDTH, DRAWER_HEIGHT).expect("valid drawer pixmap"),
            popover_state: PopoverState::default(),
            drawer_state: DrawerState::default(),
            dock_tint: DEFAULT_GLASS_TINT,
            popover_visible: false,
            drawer_visible: false,
            dock_visible: true,
        }
    }

    #[inline]
    pub fn geometry(&self) -> DockGeometry {
        self.geometry
    }

    pub fn slot_anchors(&self) -> Vec<(f32, f32)> {
        self.geometry.slot_anchors()
    }

    pub fn sync_anchors(&self, physics: &crate::physics::SharedPhysics) {
        sync_dock_anchors_to_physics(physics, &self.geometry);
    }

    pub fn dock_tint(&self) -> [u8; 4] {
        self.dock_tint
    }

    pub fn set_dock_tint(&mut self, tint: [u8; 4]) {
        self.dock_tint = tint;
    }

    pub fn render_dock(&mut self, frame: &OverlayFrame) -> &[u8] {
        render_dock_frame_tinted(
            &mut self.dock_pixmap,
            frame,
            Some(self.popover_state.antigravity_connected),
            self.dock_tint,
            self.popover_state.voice_call_open,
        );
        self.dock_pixmap.data()
    }

    pub fn dock_pixmap(&self) -> &Pixmap {
        &self.dock_pixmap
    }

    pub fn render_popover(&mut self) -> &[u8] {
        render_popover_frame(&mut self.popover_pixmap, &self.popover_state);
        self.popover_pixmap.data()
    }

    pub fn popover_pixmap(&self) -> &Pixmap {
        &self.popover_pixmap
    }

    pub fn render_drawer(&mut self) -> &[u8] {
        render_drawer_frame(&mut self.drawer_pixmap, &self.drawer_state);
        self.drawer_pixmap.data()
    }

    pub fn drawer_pixmap(&self) -> &Pixmap {
        &self.drawer_pixmap
    }

    pub fn popover_state(&self) -> &PopoverState {
        &self.popover_state
    }

    pub fn popover_state_mut(&mut self) -> &mut PopoverState {
        &mut self.popover_state
    }

    pub fn drawer_state(&self) -> &DrawerState {
        &self.drawer_state
    }

    pub fn drawer_state_mut(&mut self) -> &mut DrawerState {
        &mut self.drawer_state
    }

    pub fn is_popover_visible(&self) -> bool {
        self.popover_visible
    }

    pub fn set_popover_visible(&mut self, visible: bool) {
        if !visible {
            self.drawer_visible = false;
            self.popover_state.drawer_open = false;
        }
        self.popover_visible = visible;
    }

    pub fn toggle_popover(&mut self) -> bool {
        let next = !self.popover_visible;
        self.set_popover_visible(next);
        next
    }

    pub fn is_drawer_visible(&self) -> bool {
        self.drawer_visible
    }

    pub fn set_drawer_visible(&mut self, visible: bool) {
        self.drawer_visible = visible;
        self.popover_state.drawer_open = visible;
    }

    pub fn toggle_drawer(&mut self) -> bool {
        let next = !self.drawer_visible;
        self.set_drawer_visible(next);
        next
    }

    pub fn is_dock_visible(&self) -> bool {
        self.dock_visible
    }

    pub fn set_dock_visible(&mut self, visible: bool) {
        self.dock_visible = visible;
    }
}

/// Callback type invoked whenever the user interacts with a v5.0 UI surface.
pub type UiCommandCallback = Arc<dyn Fn(UiCommand) + Send + Sync + 'static>;

// ---------------------------------------------------------------------------
// Native Windows 11 UpdateLayeredWindow Liquid Glass Engine + System Tray
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win32_glass {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use tiny_skia::{Color, FillRule, Paint, Pixmap, Transform};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateBitmap, DeleteObject, EndPaint, ValidateRect, PAINTSTRUCT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Controls::WM_MOUSELEAVE;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_BACK,
        VK_ESCAPE, VK_RETURN, VK_TAB,
    };
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
        GetSystemMetrics, GetWindowLongPtrW, KillTimer, LoadCursorW, LoadIconW, PostMessageW,
        PostQuitMessage, RegisterClassExW, SetForegroundWindow, SetTimer,
        SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        SystemParametersInfoW, TrackPopupMenu, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
        GWLP_USERDATA, HICON, HMENU, HWND_TOPMOST, ICONINFO, IDC_ARROW, IDC_HAND,
        IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_CAPTURECHANGED,
        WM_CHAR, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_ENDSESSION, WM_ERASEBKGND, WM_KEYDOWN,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL, WM_PAINT,
        WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP,
    };

    use super::{
        hit_test_drawer, hit_test_popover_button, DrawerAction, DrawerAddField, PopoverAction,
        RightCursorDock, UiCommand, UiCommandCallback, DOCK_HEIGHT, DOCK_WIDTH,
        DRAWER_HEIGHT, DRAWER_WIDTH, POPOVER_HEIGHT, POPOVER_WIDTH,
    };
    use crate::config::ConfigStore;
    use crate::physics::{OverlayFrame, SharedPhysics};
    use crate::platform::hooks::KillSwitch;
    use crate::platform::overlay::{
        build_pointer_path, copy_rgba_to_bgra, lerp_tint, rounded_rect_path,
        sample_screen_rect_glass, LayeredSurface, MultiCursorOverlay,
    };
    use crate::platform::voice_pill::{
        clamp_voice_pill_pos, default_voice_pill_pos, hit_test_voice_pill, render_voice_pill_frame,
        VoicePillAction, VoicePillState, VOICE_PILL_HEIGHT, VOICE_PILL_WIDTH,
    };
    use crate::protocol::{OperatingMode, PaceMode, VoiceState};

    const WM_APP_WAKE: u32 = WM_APP + 1;
    const WM_APP_TOGGLE_POPOVER: u32 = WM_APP + 2;
    const WM_APP_HIDE_OVERLAY: u32 = WM_APP + 3;
    const WM_APP_SET_DOCK_VISIBLE: u32 = WM_APP + 4;
    const WM_APP_SHOW_POPOVER_INITIAL: u32 = WM_APP + 5;
    const WM_APP_SHUTDOWN: u32 = WM_APP + 6;
    const WM_APP_TOGGLE_DRAWER: u32 = WM_APP + 7;
    const WM_APP_TOGGLE_VOICE_PILL: u32 = WM_APP + 8;
    const WM_APP_SYNC_UI: u32 = WM_APP + 9;
    const WM_APP_SET_VOICE_PILL_VISIBLE: u32 = WM_APP + 10;
    const WM_APP_TRAY: u32 = WM_APP + 20;

    const TIMER_FAST_120HZ: usize = 1;
    const TIMER_TINT_SAMPLE: usize = 3;
    const TRAY_UID: u32 = 0xAE75;

    const MENU_TOGGLE_MENU: u32 = 1001;
    const MENU_TOGGLE_VOICE: u32 = 1002;
    const MENU_CONNECT_ANTIGRAVITY: u32 = 1003;
    const MENU_DESKTOP_SHORTCUT: u32 = 1004;
    const MENU_QUIT_AETHER: u32 = 1005;

    fn wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn apply_layered_capture_exclusion(hwnd: HWND) {
        unsafe {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
    }

    fn create_aether_tray_icon() -> Option<HICON> {
        let size = 32u32;
        let mut pm = Pixmap::new(size, size)?;
        if let Some(bg) = rounded_rect_path(2.0, 2.0, 28.0, 28.0, 10.0) {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(14, 18, 32, 248));
            paint.anti_alias = true;
            pm.fill_path(&bg, &paint, FillRule::Winding, Transform::identity(), None);
        }
        if let Some(ptr) = build_pointer_path(0.95) {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(56, 189, 248, 255));
            paint.anti_alias = true;
            pm.fill_path(
                &ptr,
                &paint,
                FillRule::Winding,
                Transform::from_translate(10.0, 6.0),
                None,
            );
        }
        let mut bgra = vec![0u8; (size * size * 4) as usize];
        copy_rgba_to_bgra(pm.data(), &mut bgra);
        unsafe {
            let color_bmp = CreateBitmap(size as i32, size as i32, 1, 32, Some(bgra.as_ptr() as *const c_void));
            let mask_bytes = vec![0u8; ((size * size) / 8) as usize];
            let mask_bmp = CreateBitmap(size as i32, size as i32, 1, 1, Some(mask_bytes.as_ptr() as *const c_void));
            if color_bmp.is_invalid() || mask_bmp.is_invalid() {
                if !color_bmp.is_invalid() {
                    let _ = DeleteObject(color_bmp);
                }
                if !mask_bmp.is_invalid() {
                    let _ = DeleteObject(mask_bmp);
                }
                return None;
            }
            let info = ICONINFO {
                fIcon: BOOL(1),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask_bmp,
                hbmColor: color_bmp,
            };
            let icon = CreateIconIndirect(&info).ok();
            let _ = DeleteObject(color_bmp);
            let _ = DeleteObject(mask_bmp);
            icon
        }
    }

    struct SharedVisibility {
        overlay_visible: AtomicBool,
        dock_visible: AtomicBool,
        popover_visible: AtomicBool,
        drawer_visible: AtomicBool,
        voice_pill_visible: AtomicBool,
        antigravity_connected: AtomicBool,
        shutdown_requested: AtomicBool,
        quit_notified: AtomicBool,
        dock_hwnd_raw: Mutex<isize>,
        slot_anchors: Mutex<Vec<(f32, f32)>>,
        config: Mutex<Option<ConfigStore>>,
        ui_callback: Mutex<Option<UiCommandCallback>>,
        voice_state: Mutex<VoiceState>,
        mode_visual: Mutex<OperatingMode>,
        pace_visual: Mutex<PaceMode>,
        status_toast: Mutex<Option<(String, Instant)>>,
    }

    impl SharedVisibility {
        fn post_to_dock(&self, msg: u32, wparam: usize, lparam: isize) {
            let raw = *self.dock_hwnd_raw.lock().unwrap_or_else(|e| e.into_inner());
            if raw != 0 {
                unsafe {
                    let hwnd = HWND(raw as *mut c_void);
                    let _ = PostMessageW(hwnd, msg, WPARAM(wparam), LPARAM(lparam));
                }
            }
        }

        fn emit_command(&self, cmd: UiCommand) {
            let cb = self
                .ui_callback
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(f) = cb {
                f(cmd);
            }
        }
    }

    struct UiThreadState {
        physics: SharedPhysics,
        on_quit: Arc<dyn Fn() + Send + Sync + 'static>,
        shared: Arc<SharedVisibility>,
        dock: RightCursorDock,
        overlay: MultiCursorOverlay,
        voice_pill: VoicePillState,
        voice_pill_pos: (i32, i32),
        voice_pill_pixmap: Pixmap,
        dock_hwnd: HWND,
        popover_hwnd: HWND,
        drawer_hwnd: HWND,
        voice_pill_hwnd: HWND,
        dock_surface: LayeredSurface,
        popover_surface: LayeredSurface,
        drawer_surface: LayeredSurface,
        voice_pill_surface: LayeredSurface,
        work_rect: RECT,
        timer_running: bool,
        tint_timer_running: bool,
        last_tick: Instant,
        tray_icon: Option<HICON>,
        tray_added: bool,
        tracking_popover_mouse: bool,
        tracking_drawer_mouse: bool,
        tracking_pill_mouse: bool,
        dragging_pill: bool,
        pill_can_drag: bool,
        pill_down_pos: Option<(i32, i32)>,
        drag_offset: (i32, i32),
        popover_pos: (i32, i32),
        drawer_pos: (i32, i32),
        quit_posted: bool,
    }

    impl UiThreadState {
        fn ensure_120hz_timer(&mut self) {
            if !self.timer_running {
                self.last_tick = Instant::now();
                unsafe {
                    let _ = SetTimer(self.dock_hwnd, TIMER_FAST_120HZ, 8, None);
                }
                self.timer_running = true;
            }
        }

        fn stop_120hz_timer(&mut self) {
            if self.timer_running {
                unsafe {
                    let _ = KillTimer(self.dock_hwnd, TIMER_FAST_120HZ);
                }
                self.timer_running = false;
            }
        }

        fn sync_120hz_timer(&mut self) {
            let physics_idle = self
                .physics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_completely_idle();
            let pill_animating = self.voice_pill.visible
                && (self.voice_pill.voice_state.is_listening()
                    || matches!(self.voice_pill.voice_state, VoiceState::Transcribing)
                    || self.voice_pill.show_stop());
            if !physics_idle || pill_animating {
                self.ensure_120hz_timer();
            } else {
                self.stop_120hz_timer();
            }
        }

        fn ensure_tint_timer(&mut self) {
            if !self.tint_timer_running {
                unsafe {
                    let _ = SetTimer(self.dock_hwnd, TIMER_TINT_SAMPLE, 250, None);
                }
                self.tint_timer_running = true;
            }
        }

        fn stop_tint_timer(&mut self) {
            if self.tint_timer_running {
                unsafe {
                    let _ = KillTimer(self.dock_hwnd, TIMER_TINT_SAMPLE);
                }
                self.tint_timer_running = false;
            }
        }

        fn sync_shared_state(&mut self) {
            let mode = *self.shared.mode_visual.lock().unwrap_or_else(|e| e.into_inner());
            let pace = *self.shared.pace_visual.lock().unwrap_or_else(|e| e.into_inner());
            let voice = self.shared.voice_state.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let toast = self.shared.status_toast.lock().unwrap_or_else(|e| e.into_inner()).take();
            let connected = self.shared.antigravity_connected.load(Ordering::Acquire);

            let call_open = voice.is_call_open();
            let prev_call_open = self.voice_pill.voice_state.is_call_open();
            self.dock.popover_state_mut().active_mode = mode;
            self.dock.popover_state_mut().voice_call_open = call_open;
            self.dock.popover_state_mut().set_antigravity_connected(connected);
            if let Some((msg, deadline)) = toast {
                if Instant::now() < deadline {
                    self.dock.popover_state_mut().toast_override = Some((msg, deadline));
                }
            }
            self.dock.drawer_state_mut().pace = pace;
            self.voice_pill.mode_badge = mode.display_name().to_string();
            match &voice {
                VoiceState::Idle => self.voice_pill.clear_feedback(),
                VoiceState::Listening { partial_text, .. } if !partial_text.trim().is_empty() => {
                    self.voice_pill.clear_feedback();
                }
                VoiceState::Transcribing => self.voice_pill.clear_feedback(),
                VoiceState::SpeakingFeedback { text } => self.voice_pill.set_feedback(text.clone()),
                _ => {}
            }
            self.voice_pill.voice_state = voice;
            if let Some(cfg) = self.shared.config.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                self.dock.drawer_state_mut().sync_from_config(&cfg);
                if let Some(pos) = cfg.voice_pill_pos() {
                    self.voice_pill_pos = clamp_voice_pill_pos(
                        pos.0,
                        pos.1,
                        self.work_rect.left,
                        self.work_rect.top,
                        self.work_rect.right - self.work_rect.left,
                        self.work_rect.bottom - self.work_rect.top,
                    );
                }
            }
            if call_open && !self.voice_pill.visible {
                self.show_voice_pill(true);
            } else if !call_open && (prev_call_open || self.voice_pill.visible) {
                self.show_voice_pill(false);
            }
        }

        fn sample_and_apply_glass_tints(&mut self) {
            let mut changed_dock = false;
            let mut changed_pop = false;
            let mut changed_drawer = false;
            let mut changed_pill = false;

            if self.dock.is_dock_visible() && !self.timer_running {
                let g = self.dock.geometry();
                if let Some(target) = sample_screen_rect_glass(g.left, g.top, g.width as i32, g.height as i32) {
                    let next = lerp_tint(self.dock.dock_tint(), target, 0.28);
                    if next != self.dock.dock_tint() {
                        self.dock.set_dock_tint(next);
                        changed_dock = true;
                    }
                }
            }
            if self.dock.is_popover_visible() {
                if let Some(target) = sample_screen_rect_glass(
                    self.popover_pos.0,
                    self.popover_pos.1,
                    POPOVER_WIDTH as i32,
                    POPOVER_HEIGHT as i32,
                ) {
                    let cur = self.dock.popover_state().adaptive_tint;
                    let next = lerp_tint(cur, target, 0.30);
                    if next != cur {
                        self.dock.popover_state_mut().adaptive_tint = next;
                        changed_pop = true;
                    }
                }
                if self.dock.popover_state_mut().expire_toast_if_needed() {
                    changed_pop = true;
                }
            }
            if self.dock.is_drawer_visible() {
                if let Some(target) = sample_screen_rect_glass(
                    self.drawer_pos.0,
                    self.drawer_pos.1,
                    DRAWER_WIDTH as i32,
                    DRAWER_HEIGHT as i32,
                ) {
                    let cur = self.dock.drawer_state().adaptive_tint;
                    let next = lerp_tint(cur, target, 0.30);
                    if next != cur {
                        self.dock.drawer_state_mut().adaptive_tint = next;
                        changed_drawer = true;
                    }
                }
            }
            if self.voice_pill.visible {
                if let Some(target) = sample_screen_rect_glass(
                    self.voice_pill_pos.0,
                    self.voice_pill_pos.1,
                    VOICE_PILL_WIDTH as i32,
                    VOICE_PILL_HEIGHT as i32,
                ) {
                    let next = lerp_tint(self.voice_pill.adaptive_tint, target, 0.30);
                    if next != self.voice_pill.adaptive_tint {
                        self.voice_pill.adaptive_tint = next;
                        changed_pill = true;
                    }
                }
                if self.voice_pill.expire_feedback_if_needed() {
                    changed_pill = true;
                }
            }

            if changed_dock {
                let frame = self.physics.lock().unwrap_or_else(|e| e.into_inner()).snapshot_frame();
                self.present_dock_with(&frame);
            }
            if changed_pop {
                self.present_popover();
            }
            if changed_drawer {
                self.present_drawer();
            }
            if changed_pill {
                self.present_voice_pill();
            }
        }

        fn present_dock_with(&mut self, frame: &OverlayFrame) {
            let g = self.dock.geometry();
            let _ = self.dock.render_dock(frame);
            self.dock_surface
                .present_to_hwnd(self.dock_hwnd, self.dock.dock_pixmap(), g.left, g.top);
        }

        fn present_popover(&mut self) {
            let _ = self.dock.render_popover();
            self.popover_surface.present_to_hwnd(
                self.popover_hwnd,
                self.dock.popover_pixmap(),
                self.popover_pos.0,
                self.popover_pos.1,
            );
        }

        fn present_drawer(&mut self) {
            let _ = self.dock.render_drawer();
            self.drawer_surface.present_to_hwnd(
                self.drawer_hwnd,
                self.dock.drawer_pixmap(),
                self.drawer_pos.0,
                self.drawer_pos.1,
            );
        }

        fn present_voice_pill(&mut self) {
            render_voice_pill_frame(&mut self.voice_pill_pixmap, &self.voice_pill);
            self.voice_pill_surface.present_to_hwnd(
                self.voice_pill_hwnd,
                &self.voice_pill_pixmap,
                self.voice_pill_pos.0,
                self.voice_pill_pos.1,
            );
        }

        fn show_popover(&mut self, visible: bool) {
            self.dock.set_popover_visible(visible);
            self.shared.popover_visible.store(visible, Ordering::SeqCst);
            if visible {
                self.sync_shared_state();
                let (px, py, pw, ph) = self
                    .dock
                    .geometry()
                    .popover_rect(self.work_rect.top, self.work_rect.bottom);
                self.popover_pos = (px, py);
                if let Some(t) = sample_screen_rect_glass(px, py, pw as i32, ph as i32) {
                    self.dock.popover_state_mut().adaptive_tint = t;
                }
                self.present_popover();
                unsafe {
                    let _ = ShowWindow(self.popover_hwnd, SW_SHOWNOACTIVATE);
                    let _ = SetWindowPos(
                        self.popover_hwnd,
                        HWND_TOPMOST,
                        px,
                        py,
                        pw as i32,
                        ph as i32,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                }
                self.ensure_tint_timer();
            } else {
                self.show_drawer(false);
                self.dock.popover_state_mut().hovered_button = None;
                self.dock.popover_state_mut().hover_pos = None;
                unsafe {
                    let _ = ShowWindow(self.popover_hwnd, SW_HIDE);
                }
            }
        }

        fn show_drawer(&mut self, visible: bool) {
            self.dock.set_drawer_visible(visible);
            self.shared.drawer_visible.store(visible, Ordering::SeqCst);
            if visible {
                self.sync_shared_state();
                let (dx, dy, dw, dh) = self
                    .dock
                    .geometry()
                    .drawer_rect(self.work_rect.top, self.work_rect.bottom);
                self.drawer_pos = (dx, dy);
                if let Some(t) = sample_screen_rect_glass(dx, dy, dw as i32, dh as i32) {
                    self.dock.drawer_state_mut().adaptive_tint = t;
                }
                self.present_drawer();
                if self.dock.is_popover_visible() {
                    self.present_popover();
                }
                unsafe {
                    let _ = ShowWindow(self.drawer_hwnd, SW_SHOWNOACTIVATE);
                    let _ = SetWindowPos(
                        self.drawer_hwnd,
                        HWND_TOPMOST,
                        dx,
                        dy,
                        dw as i32,
                        dh as i32,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                }
                self.ensure_tint_timer();
            } else {
                self.dock.drawer_state_mut().adding_custom = false;
                self.dock.drawer_state_mut().hover_pos = None;
                self.dock.drawer_state_mut().hovered_task_id = None;
                self.dock.drawer_state_mut().hovered_pace = None;
                self.dock.drawer_state_mut().hovered_setup = None;
                if self.dock.is_popover_visible() {
                    self.present_popover();
                }
                unsafe {
                    let _ = ShowWindow(self.drawer_hwnd, SW_HIDE);
                }
            }
        }

        fn show_voice_pill(&mut self, visible: bool) {
            self.voice_pill.visible = visible;
            self.shared.voice_pill_visible.store(visible, Ordering::SeqCst);
            if visible {
                if let Some(t) = sample_screen_rect_glass(
                    self.voice_pill_pos.0,
                    self.voice_pill_pos.1,
                    VOICE_PILL_WIDTH as i32,
                    VOICE_PILL_HEIGHT as i32,
                ) {
                    self.voice_pill.adaptive_tint = t;
                }
                self.present_voice_pill();
                unsafe {
                    let _ = ShowWindow(self.voice_pill_hwnd, SW_SHOWNOACTIVATE);
                    let _ = SetWindowPos(
                        self.voice_pill_hwnd,
                        HWND_TOPMOST,
                        self.voice_pill_pos.0,
                        self.voice_pill_pos.1,
                        VOICE_PILL_WIDTH as i32,
                        VOICE_PILL_HEIGHT as i32,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                }
                self.sync_120hz_timer();
                self.ensure_tint_timer();
            } else {
                self.dragging_pill = false;
                self.pill_can_drag = false;
                self.pill_down_pos = None;
                self.voice_pill.hovered_action = None;
                self.voice_pill.hover_pos = None;
                self.voice_pill.clear_feedback();
                unsafe {
                    let _ = ShowWindow(self.voice_pill_hwnd, SW_HIDE);
                }
                self.sync_120hz_timer();
            }
        }

        fn step_frame(&mut self) {
            let now = Instant::now();
            let dt = now.duration_since(self.last_tick).as_secs_f32().clamp(0.001, 0.05);
            self.last_tick = now;

            let (frame, completely_idle) = {
                let mut eng = self.physics.lock().unwrap_or_else(|e| e.into_inner());
                let frame = eng.tick(dt);
                let idle = eng.is_completely_idle();
                (frame, idle)
            };

            self.overlay.present_frame(&frame);
            self.shared.overlay_visible.store(self.overlay.is_visible(), Ordering::SeqCst);
            self.present_dock_with(&frame);

            let pill_animating = self.voice_pill.visible
                && (self.voice_pill.voice_state.is_listening()
                    || matches!(self.voice_pill.voice_state, VoiceState::Transcribing)
                    || frame.thinking_shimmer
                    || frame.has_active_motion);

            let _ = self.voice_pill.expire_feedback_if_needed();
            self.voice_pill.has_active_motion = frame.has_active_motion;
            self.voice_pill.thinking_shimmer = frame.thinking_shimmer;
            self.voice_pill.shimmer_phase = frame.thinking_shimmer_phase;
            if self.voice_pill.visible {
                self.voice_pill.wave_phase = (self.voice_pill.wave_phase + dt * 8.5) % (std::f32::consts::TAU * 4.0);
                self.present_voice_pill();
            }

            if self.dock.is_popover_visible() && self.dock.popover_state_mut().expire_toast_if_needed() {
                self.present_popover();
            }

            if completely_idle && !pill_animating {
                self.stop_120hz_timer();
            }
        }

        fn show_context_menu(&mut self) {
            unsafe {
                let Ok(menu) = CreatePopupMenu() else { return; };
                let item_toggle = wide_null("Open Aether Menu");
                let item_voice = wide_null(if self.dock.popover_state().voice_call_open {
                    "End Live Voice"
                } else {
                    "Start Live Voice"
                });
                let item_connect = wide_null("Connect Antigravity");
                let item_shortcut = wide_null("Create Desktop Shortcut");
                let item_quit = wide_null("Quit Aether");

                let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_MENU as usize, PCWSTR(item_toggle.as_ptr()));
                let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_VOICE as usize, PCWSTR(item_voice.as_ptr()));
                let _ = AppendMenuW(menu, MF_STRING, MENU_CONNECT_ANTIGRAVITY as usize, PCWSTR(item_connect.as_ptr()));
                let _ = AppendMenuW(menu, MF_STRING, MENU_DESKTOP_SHORTCUT as usize, PCWSTR(item_shortcut.as_ptr()));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT_AETHER as usize, PCWSTR(item_quit.as_ptr()));

                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = SetForegroundWindow(self.dock_hwnd);

                let cmd = TrackPopupMenu(
                    menu,
                    TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                    pt.x,
                    pt.y,
                    0,
                    self.dock_hwnd,
                    None,
                )
                .0 as u32;
                let _ = DestroyMenu(menu);
                let _ = PostMessageW(self.dock_hwnd, WM_NULL, WPARAM(0), LPARAM(0));

                match cmd {
                    MENU_TOGGLE_MENU => {
                        let next = !self.dock.is_popover_visible();
                        self.show_popover(next);
                    }
                    MENU_TOGGLE_VOICE => {
                        let next = !self.dock.popover_state().voice_call_open;
                        self.dock.popover_state_mut().voice_call_open = next;
                        {
                            let mut vs = self.shared.voice_state.lock().unwrap_or_else(|e| e.into_inner());
                            *vs = if next {
                                VoiceState::Listening {
                                    rms: 0.0,
                                    partial_text: String::new(),
                                }
                            } else {
                                VoiceState::Idle
                            };
                        }
                        self.show_voice_pill(next);
                        if self.dock.is_popover_visible() {
                            self.present_popover();
                        }
                        self.shared.emit_command(UiCommand::SetVoiceCall(next));
                    }
                    MENU_CONNECT_ANTIGRAVITY => {
                        self.dock.popover_state_mut().set_toast("Connecting...".to_string(), 4000);
                        if self.dock.is_popover_visible() {
                            self.present_popover();
                        }
                        self.shared.emit_command(UiCommand::ConnectAntigravity);
                    }
                    MENU_DESKTOP_SHORTCUT => {
                        self.shared.emit_command(UiCommand::CreateDesktopShortcut);
                    }
                    MENU_QUIT_AETHER => {
                        self.request_quit(true);
                    }
                    _ => {}
                }
            }
        }

        fn request_quit(&mut self, invoke_on_quit: bool) {
            if self.quit_posted {
                return;
            }
            self.quit_posted = true;
            self.shared.shutdown_requested.store(true, Ordering::SeqCst);
            self.stop_120hz_timer();
            self.stop_tint_timer();
            self.overlay.hide_immediately();
            self.shared.overlay_visible.store(false, Ordering::SeqCst);
            unsafe {
                for hwnd in [
                    self.voice_pill_hwnd,
                    self.drawer_hwnd,
                    self.popover_hwnd,
                    self.dock_hwnd,
                ] {
                    if !hwnd.is_invalid() {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
            }
            self.remove_tray();
            if invoke_on_quit && !self.shared.quit_notified.swap(true, Ordering::SeqCst) {
                // Do NOT emit UiCommand::Quit here (which could call glass.shutdown() synchronously).
                // Signal on_quit directly and exit the Win32 message loop cleanly.
                (self.on_quit)();
            }
            unsafe {
                PostQuitMessage(0);
            }
        }

        fn install_tray(&mut self) {
            let icon = create_aether_tray_icon()
                .or_else(|| unsafe { LoadIconW(HINSTANCE::default(), IDI_APPLICATION).ok() });
            let Some(hicon) = icon else { return; };
            self.tray_icon = Some(hicon);
            let mut nid = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.dock_hwnd,
                uID: TRAY_UID,
                uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
                uCallbackMessage: WM_APP_TRAY,
                hIcon: hicon,
                ..Default::default()
            };
            let tip: Vec<u16> = "Aether v5.0 — Skydive Liquid Glass"
                .encode_utf16()
                .take(127)
                .collect();
            for (dst, src) in nid.szTip.iter_mut().zip(tip.into_iter()) {
                *dst = src;
            }
            unsafe {
                if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                    self.tray_added = true;
                }
            }
        }

        fn remove_tray(&mut self) {
            if self.tray_added {
                let nid = NOTIFYICONDATAW {
                    cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: self.dock_hwnd,
                    uID: TRAY_UID,
                    ..Default::default()
                };
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                }
                self.tray_added = false;
            }
            if let Some(hicon) = self.tray_icon.take() {
                unsafe {
                    let _ = DestroyIcon(hicon);
                }
            }
        }
    }

    unsafe fn state_from_hwnd<'a>(hwnd: HWND) -> Option<&'a mut UiThreadState> {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut UiThreadState;
        if ptr.is_null() {
            None
        } else {
            Some(&mut *ptr)
        }
    }

    unsafe fn noop_paint(hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let _ = BeginPaint(hwnd, &mut ps);
        let _ = ValidateRect(hwnd, None);
        let _ = EndPaint(hwnd, &ps);
    }

    unsafe extern "system" fn dock_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if let Some(st) = state_from_hwnd(hwnd) {
            match msg {
                WM_ERASEBKGND => return LRESULT(1),
                WM_PAINT => {
                    noop_paint(hwnd);
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    let next = !st.dock.is_popover_visible();
                    st.show_popover(next);
                    return LRESULT(0);
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    st.show_context_menu();
                    return LRESULT(0);
                }
                WM_TIMER if wparam.0 == TIMER_FAST_120HZ => {
                    st.step_frame();
                    return LRESULT(0);
                }
                WM_TIMER if wparam.0 == TIMER_TINT_SAMPLE => {
                    st.sample_and_apply_glass_tints();
                    return LRESULT(0);
                }
                WM_APP_WAKE => {
                    st.ensure_120hz_timer();
                    st.step_frame();
                    return LRESULT(0);
                }
                WM_APP_TOGGLE_POPOVER => {
                    let next = !st.dock.is_popover_visible();
                    st.show_popover(next);
                    return LRESULT(0);
                }
                WM_APP_SHOW_POPOVER_INITIAL => {
                    st.show_popover(true);
                    return LRESULT(0);
                }
                WM_APP_TOGGLE_DRAWER => {
                    if !st.dock.is_popover_visible() {
                        st.show_popover(true);
                    }
                    let next = !st.dock.is_drawer_visible();
                    st.show_drawer(next);
                    return LRESULT(0);
                }
                WM_APP_TOGGLE_VOICE_PILL => {
                    let next = !st.voice_pill.visible;
                    st.show_voice_pill(next);
                    return LRESULT(0);
                }
                WM_APP_SET_VOICE_PILL_VISIBLE => {
                    st.show_voice_pill(wparam.0 != 0);
                    return LRESULT(0);
                }
                WM_APP_SYNC_UI => {
                    st.sync_shared_state();
                    let frame = st.physics.lock().unwrap_or_else(|e| e.into_inner()).snapshot_frame();
                    st.present_dock_with(&frame);
                    if st.dock.is_popover_visible() {
                        st.present_popover();
                    }
                    if st.dock.is_drawer_visible() {
                        st.present_drawer();
                    }
                    if st.voice_pill.visible {
                        st.present_voice_pill();
                    }
                    st.sync_120hz_timer();
                    return LRESULT(0);
                }
                WM_APP_HIDE_OVERLAY => {
                    st.overlay.hide_immediately();
                    st.shared.overlay_visible.store(false, Ordering::SeqCst);
                    return LRESULT(0);
                }
                WM_APP_SET_DOCK_VISIBLE => {
                    let vis = wparam.0 != 0;
                    st.dock.set_dock_visible(vis);
                    st.shared.dock_visible.store(vis, Ordering::SeqCst);
                    let _ = ShowWindow(hwnd, if vis { SW_SHOWNOACTIVATE } else { SW_HIDE });
                    if !vis {
                        st.show_popover(false);
                    }
                    return LRESULT(0);
                }
                WM_APP_SHUTDOWN => {
                    st.request_quit(false);
                    return LRESULT(0);
                }
                WM_CLOSE | WM_ENDSESSION => {
                    st.request_quit(true);
                    return LRESULT(0);
                }
                WM_DESTROY => {
                    st.stop_120hz_timer();
                    st.stop_tint_timer();
                    st.remove_tray();
                    PostQuitMessage(0);
                    return LRESULT(0);
                }
                WM_APP_TRAY => {
                    let ev = (lparam.0 & 0xFFFF) as u32;
                    if ev == WM_LBUTTONUP {
                        let next = !st.dock.is_popover_visible();
                        st.show_popover(next);
                    } else if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                        st.show_context_menu();
                    }
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe extern "system" fn popover_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if let Some(st) = state_from_hwnd(hwnd) {
            match msg {
                WM_ERASEBKGND => return LRESULT(1),
                WM_PAINT => {
                    noop_paint(hwnd);
                    return LRESULT(0);
                }
                WM_MOUSEMOVE => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    if !st.tracking_popover_mouse {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut tme);
                        st.tracking_popover_mouse = true;
                    }
                    let hit = hit_test_popover_button(mx, my);
                    st.dock.popover_state_mut().hover_pos = Some((mx, my));
                    st.dock.popover_state_mut().hovered_button = hit;
                    st.present_popover();
                    return LRESULT(0);
                }
                WM_MOUSELEAVE => {
                    st.tracking_popover_mouse = false;
                    st.dock.popover_state_mut().hovered_button = None;
                    st.dock.popover_state_mut().hover_pos = None;
                    st.present_popover();
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    if let Some(action) = hit_test_popover_button(mx, my) {
                        match action {
                            PopoverAction::ClosePopover => st.show_popover(false),
                            PopoverAction::ToggleVoiceCall => {
                                let next = !st.dock.popover_state().voice_call_open;
                                st.dock.popover_state_mut().voice_call_open = next;
                                {
                                    let mut vs = st.shared.voice_state.lock().unwrap_or_else(|e| e.into_inner());
                                    *vs = if next {
                                        VoiceState::Listening {
                                            rms: 0.0,
                                            partial_text: String::new(),
                                        }
                                    } else {
                                        VoiceState::Idle
                                    };
                                }
                                st.show_voice_pill(next);
                                st.present_popover();
                                st.shared.emit_command(UiCommand::SetVoiceCall(next));
                            }
                            PopoverAction::ConnectAntigravity => {
                                st.dock
                                    .popover_state_mut()
                                    .set_toast("Connecting...".to_string(), 4000);
                                st.present_popover();
                                st.shared.emit_command(UiCommand::ConnectAntigravity);
                            }
                            PopoverAction::ToggleMore => {
                                let next = !st.dock.is_drawer_visible();
                                st.show_drawer(next);
                            }
                            PopoverAction::SelectMode(mode) => {
                                *st.shared.mode_visual.lock().unwrap_or_else(|e| e.into_inner()) = mode;
                                st.dock.popover_state_mut().active_mode = mode;
                                st.voice_pill.mode_badge = mode.display_name().to_string();
                                {
                                    let mut eng = st.physics.lock().unwrap_or_else(|e| e.into_inner());
                                    eng.set_mode(mode);
                                }
                                st.shared.emit_command(UiCommand::SetMode(mode));
                                st.present_popover();
                                if st.voice_pill.visible {
                                    st.present_voice_pill();
                                }
                            }
                            PopoverAction::Quit => st.request_quit(true),
                        }
                    }
                    return LRESULT(0);
                }
                WM_CLOSE => {
                    st.show_popover(false);
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe extern "system" fn drawer_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if let Some(st) = state_from_hwnd(hwnd) {
            match msg {
                WM_ERASEBKGND => return LRESULT(1),
                WM_PAINT => {
                    noop_paint(hwnd);
                    return LRESULT(0);
                }
                WM_MOUSEMOVE => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    if !st.tracking_drawer_mouse {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut tme);
                        st.tracking_drawer_mouse = true;
                    }
                    let action = hit_test_drawer(mx, my, st.dock.drawer_state());
                    let ds = st.dock.drawer_state_mut();
                    ds.hover_pos = Some((mx, my));
                    ds.hovered_task_id = match &action {
                        Some(DrawerAction::RunTask(id)) => Some(id.clone()),
                        _ => None,
                    };
                    ds.hovered_pace = match &action {
                        Some(DrawerAction::SelectPace(p)) => Some(*p),
                        _ => None,
                    };
                    ds.hovered_setup = match &action {
                        Some(DrawerAction::CreateDesktopShortcut) => Some(0),
                        Some(DrawerAction::InstallFlBridge) => Some(1),
                        _ => None,
                    };
                    st.present_drawer();
                    return LRESULT(0);
                }
                WM_MOUSELEAVE => {
                    st.tracking_drawer_mouse = false;
                    let ds = st.dock.drawer_state_mut();
                    ds.hover_pos = None;
                    ds.hovered_task_id = None;
                    ds.hovered_pace = None;
                    ds.hovered_setup = None;
                    st.present_drawer();
                    return LRESULT(0);
                }
                WM_MOUSEWHEEL => {
                    if !st.dock.drawer_state().adding_custom {
                        let delta = ((wparam.0 >> 16) as i16) as i32;
                        let step = if delta > 0 { -1 } else if delta < 0 { 1 } else { 0 };
                        if step != 0 {
                            st.dock.drawer_state_mut().scroll_by(step);
                            st.present_drawer();
                        }
                    }
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    if let Some(action) = hit_test_drawer(mx, my, st.dock.drawer_state()) {
                        match action {
                            DrawerAction::Close => st.show_drawer(false),
                            DrawerAction::SelectPace(pace) => {
                                *st.shared.pace_visual.lock().unwrap_or_else(|e| e.into_inner()) = pace;
                                st.dock.drawer_state_mut().pace = pace;
                                {
                                    let mut eng = st.physics.lock().unwrap_or_else(|e| e.into_inner());
                                    eng.set_pace(pace);
                                }
                                st.shared.emit_command(UiCommand::SetPace(pace));
                                st.dock
                                    .popover_state_mut()
                                    .set_toast(format!("Speed: {}", pace.display_name()), 2000);
                                st.present_drawer();
                                if st.dock.is_popover_visible() {
                                    st.present_popover();
                                }
                            }
                            DrawerAction::ScrollTasksUp => {
                                st.dock.drawer_state_mut().scroll_by(-1);
                                st.present_drawer();
                            }
                            DrawerAction::ScrollTasksDown => {
                                st.dock.drawer_state_mut().scroll_by(1);
                                st.present_drawer();
                            }
                            DrawerAction::OpenAddForm => {
                                let ds = st.dock.drawer_state_mut();
                                ds.adding_custom = true;
                                ds.active_field = DrawerAddField::Title;
                                let _ = SetForegroundWindow(hwnd);
                                let _ = SetFocus(hwnd);
                                st.present_drawer();
                            }
                            DrawerAction::CancelAddForm => {
                                st.dock.drawer_state_mut().adding_custom = false;
                                st.present_drawer();
                            }
                            DrawerAction::FocusAddTitle => {
                                st.dock.drawer_state_mut().active_field = DrawerAddField::Title;
                                let _ = SetForegroundWindow(hwnd);
                                let _ = SetFocus(hwnd);
                                st.present_drawer();
                            }
                            DrawerAction::FocusAddTarget => {
                                st.dock.drawer_state_mut().active_field = DrawerAddField::Target;
                                let _ = SetForegroundWindow(hwnd);
                                let _ = SetFocus(hwnd);
                                st.present_drawer();
                            }
                            DrawerAction::SaveNewTask => {
                                if let Some(task) = st.dock.drawer_state_mut().build_new_custom_task() {
                                    let ds = st.dock.drawer_state_mut();
                                    ds.tasks.push(task.clone());
                                    ds.task_scroll = ds.max_scroll();
                                    st.shared.emit_command(UiCommand::AddCustomTask(task));
                                }
                                st.present_drawer();
                            }
                            DrawerAction::RemoveTask(id) => {
                                {
                                    let ds = st.dock.drawer_state_mut();
                                    ds.tasks.retain(|t| t.id != id);
                                    ds.clamp_scroll();
                                }
                                st.shared.emit_command(UiCommand::RemoveCustomTask { id });
                                st.present_drawer();
                            }
                            DrawerAction::RunTask(id) => {
                                if let Some(task) = st.dock.drawer_state().tasks.iter().find(|t| t.id == id).cloned() {
                                    let mode = st.dock.popover_state().active_mode;
                                    let text = task.prompt_template.clone().unwrap_or_default();
                                    st.shared.emit_command(UiCommand::SubmitPrompt(
                                        crate::protocol::PromptSubmitRequest {
                                            text,
                                            mode: Some(mode),
                                            quick_task_id: Some(task.id),
                                            from_voice: false,
                                        },
                                    ));
                                    st.dock
                                        .popover_state_mut()
                                        .set_toast(format!("Opening {}", task.title), 2200);
                                    if st.dock.is_popover_visible() {
                                        st.present_popover();
                                    }
                                }
                            }
                            DrawerAction::CreateDesktopShortcut => {
                                st.dock
                                    .popover_state_mut()
                                    .set_toast("Creating shortcut...".to_string(), 3000);
                                if st.dock.is_popover_visible() {
                                    st.present_popover();
                                }
                                st.shared.emit_command(UiCommand::CreateDesktopShortcut);
                            }
                            DrawerAction::InstallFlBridge => {
                                st.dock
                                    .popover_state_mut()
                                    .set_toast("Installing FL Bridge...".to_string(), 4000);
                                if st.dock.is_popover_visible() {
                                    st.present_popover();
                                }
                                st.shared.emit_command(UiCommand::InstallFlBridge);
                            }
                        }
                    }
                    return LRESULT(0);
                }
                WM_CHAR if st.dock.drawer_state().adding_custom => {
                    if let Some(ch) = char::from_u32(wparam.0 as u32) {
                        if !ch.is_control() {
                            let ds = st.dock.drawer_state_mut();
                            match ds.active_field {
                                DrawerAddField::Title => ds.new_title.push(ch),
                                DrawerAddField::Target => ds.new_target.push(ch),
                            }
                            st.present_drawer();
                        }
                    }
                    return LRESULT(0);
                }
                WM_KEYDOWN if st.dock.drawer_state().adding_custom => {
                    let vk = wparam.0 as u16;
                    if vk == VK_BACK.0 {
                        let ds = st.dock.drawer_state_mut();
                        match ds.active_field {
                            DrawerAddField::Title => {
                                ds.new_title.pop();
                            }
                            DrawerAddField::Target => {
                                ds.new_target.pop();
                            }
                        }
                        st.present_drawer();
                    } else if vk == VK_TAB.0 {
                        let ds = st.dock.drawer_state_mut();
                        ds.active_field = match ds.active_field {
                            DrawerAddField::Title => DrawerAddField::Target,
                            DrawerAddField::Target => DrawerAddField::Title,
                        };
                        st.present_drawer();
                    } else if vk == VK_RETURN.0 {
                        let active = st.dock.drawer_state().active_field;
                        if active == DrawerAddField::Title && st.dock.drawer_state().new_target.is_empty() {
                            st.dock.drawer_state_mut().active_field = DrawerAddField::Target;
                        } else if let Some(task) = st.dock.drawer_state_mut().build_new_custom_task() {
                            let ds = st.dock.drawer_state_mut();
                            ds.tasks.push(task.clone());
                            ds.task_scroll = ds.max_scroll();
                            st.shared.emit_command(UiCommand::AddCustomTask(task));
                        }
                        st.present_drawer();
                    } else if vk == VK_ESCAPE.0 {
                        st.dock.drawer_state_mut().adding_custom = false;
                        st.present_drawer();
                    }
                    return LRESULT(0);
                }
                WM_CLOSE => {
                    st.show_drawer(false);
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe extern "system" fn voice_pill_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if let Some(st) = state_from_hwnd(hwnd) {
            match msg {
                WM_ERASEBKGND => return LRESULT(1),
                WM_PAINT => {
                    noop_paint(hwnd);
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    let hit = hit_test_voice_pill(mx, my, &st.voice_pill);
                    st.dragging_pill = false;
                    st.pill_can_drag = hit == Some(VoicePillAction::DragSurface);
                    if hit.is_some() {
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        st.pill_down_pos = Some((pt.x, pt.y));
                        st.drag_offset = (pt.x - st.voice_pill_pos.0, pt.y - st.voice_pill_pos.1);
                        SetCapture(hwnd);
                    } else {
                        st.pill_down_pos = None;
                    }
                    return LRESULT(0);
                }
                WM_MOUSEMOVE => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    if let Some((dx0, dy0)) = st.pill_down_pos {
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        if st.pill_can_drag && !st.dragging_pill && ((pt.x - dx0).abs() > 5 || (pt.y - dy0).abs() > 5) {
                            st.dragging_pill = true;
                        }
                        if st.dragging_pill {
                            let (nx, ny) = clamp_voice_pill_pos(
                                pt.x - st.drag_offset.0,
                                pt.y - st.drag_offset.1,
                                st.work_rect.left,
                                st.work_rect.top,
                                st.work_rect.right - st.work_rect.left,
                                st.work_rect.bottom - st.work_rect.top,
                            );
                            st.voice_pill_pos = (nx, ny);
                            st.present_voice_pill();
                            return LRESULT(0);
                        }
                    }
                    if !st.tracking_pill_mouse {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut tme);
                        st.tracking_pill_mouse = true;
                    }
                    st.voice_pill.hover_pos = Some((mx, my));
                    st.voice_pill.hovered_action = hit_test_voice_pill(mx, my, &st.voice_pill);
                    st.present_voice_pill();
                    return LRESULT(0);
                }
                WM_MOUSELEAVE => {
                    st.tracking_pill_mouse = false;
                    st.voice_pill.hover_pos = None;
                    st.voice_pill.hovered_action = None;
                    st.present_voice_pill();
                    return LRESULT(0);
                }
                WM_CAPTURECHANGED => {
                    st.dragging_pill = false;
                    st.pill_can_drag = false;
                    st.pill_down_pos = None;
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    let was_dragging = st.dragging_pill;
                    st.dragging_pill = false;
                    st.pill_can_drag = false;
                    st.pill_down_pos = None;
                    let _ = ReleaseCapture();
                    if was_dragging {
                        st.shared.emit_command(UiCommand::SetVoicePillPos(
                            st.voice_pill_pos.0,
                            st.voice_pill_pos.1,
                        ));
                        return LRESULT(0);
                    }
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    match hit_test_voice_pill(mx, my, &st.voice_pill) {
                        Some(VoicePillAction::ToggleMute) => {
                            st.shared.emit_command(UiCommand::ToggleVoiceMute);
                        }
                        Some(VoicePillAction::StopAction) => {
                            st.shared.emit_command(UiCommand::EmergencyStop);
                        }
                        Some(VoicePillAction::CloseCall) => {
                            st.dock.popover_state_mut().voice_call_open = false;
                            *st.shared.voice_state.lock().unwrap_or_else(|e| e.into_inner()) =
                                VoiceState::Idle;
                            st.show_voice_pill(false);
                            if st.dock.is_popover_visible() {
                                st.present_popover();
                            }
                            st.shared.emit_command(UiCommand::SetVoiceCall(false));
                        }
                        _ => {}
                    }
                    return LRESULT(0);
                }
                WM_CLOSE => {
                    st.dock.popover_state_mut().voice_call_open = false;
                    *st.shared.voice_state.lock().unwrap_or_else(|e| e.into_inner()) =
                        VoiceState::Idle;
                    st.show_voice_pill(false);
                    if st.dock.is_popover_visible() {
                        st.present_popover();
                    }
                    st.shared.emit_command(UiCommand::SetVoiceCall(false));
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    fn query_primary_work_area() -> (RECT, u32, u32) {
        unsafe {
            let sw = GetSystemMetrics(SM_CXSCREEN).max(320) as u32;
            let sh = GetSystemMetrics(SM_CYSCREEN).max(240) as u32;
            let mut work = RECT {
                left: 0,
                top: 0,
                right: sw as i32,
                bottom: sh as i32,
            };
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut work as *mut RECT) as *mut c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
            (work, sw, sh)
        }
    }

    /// Handle controlling the dedicated Win32 120fps Liquid Glass UI + System Tray thread.
    #[derive(Clone)]
    pub struct GlassEngineHandle {
        shared: Arc<SharedVisibility>,
        physics: SharedPhysics,
        on_quit: Arc<dyn Fn() + Send + Sync + 'static>,
        join_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    }

    impl GlassEngineHandle {
        pub fn spawn(
            physics: SharedPhysics,
            kill_switch: Arc<KillSwitch>,
            on_quit: Arc<dyn Fn() + Send + Sync + 'static>,
        ) -> Self {
            let (init_w, init_h) = {
                let g = physics.lock().unwrap_or_else(|e| e.into_inner());
                g.screen_size()
            };
            let init_geom = super::compute_dock_geometry(0, 0, init_w as i32, init_h as i32);
            let shared = Arc::new(SharedVisibility {
                overlay_visible: AtomicBool::new(false),
                dock_visible: AtomicBool::new(true),
                popover_visible: AtomicBool::new(false),
                drawer_visible: AtomicBool::new(false),
                voice_pill_visible: AtomicBool::new(false), // Starts OFF!
                antigravity_connected: AtomicBool::new(false),
                shutdown_requested: AtomicBool::new(false),
                quit_notified: AtomicBool::new(false),
                dock_hwnd_raw: Mutex::new(0),
                slot_anchors: Mutex::new(init_geom.slot_anchors()),
                config: Mutex::new(None),
                ui_callback: Mutex::new(None),
                voice_state: Mutex::new(VoiceState::Idle),
                mode_visual: Mutex::new(OperatingMode::Skydive),
                pace_visual: Mutex::new(PaceMode::Fast),
                status_toast: Mutex::new(None),
            });

            {
                let ks_shared = Arc::clone(&shared);
                kill_switch.register_on_trip(Box::new(move || {
                    ks_shared.post_to_dock(WM_APP_HIDE_OVERLAY, 0, 0);
                }));
            }

            let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
            let thread_physics = Arc::clone(&physics);
            let thread_shared = Arc::clone(&shared);
            let thread_on_quit = Arc::clone(&on_quit);
            let jh = thread::Builder::new()
                .name("aether-win32-glass".to_string())
                .spawn(move || {
                    run_win32_glass_loop(thread_physics, thread_on_quit, thread_shared, ready_tx);
                })
                .ok();
            let _ = ready_rx.recv_timeout(Duration::from_millis(1500));

            Self {
                shared,
                physics,
                on_quit,
                join_handle: Arc::new(Mutex::new(jh)),
            }
        }

        pub fn attach_config(&self, config: ConfigStore) {
            *self.shared.mode_visual.lock().unwrap_or_else(|e| e.into_inner()) = config.mode();
            *self.shared.pace_visual.lock().unwrap_or_else(|e| e.into_inner()) = config.pace();
            *self.shared.config.lock().unwrap_or_else(|e| e.into_inner()) = Some(config);
            self.shared.post_to_dock(WM_APP_SYNC_UI, 0, 0);
        }

        pub fn set_antigravity_connected(&self, connected: bool) {
            self.shared.antigravity_connected.store(connected, Ordering::Release);
            self.shared.post_to_dock(WM_APP_SYNC_UI, 0, 0);
        }

        pub fn set_voice_state(&self, state: VoiceState) {
            *self.shared.voice_state.lock().unwrap_or_else(|e| e.into_inner()) = state;
            self.shared.post_to_dock(WM_APP_SYNC_UI, 0, 0);
        }

        pub fn voice_state(&self) -> VoiceState {
            self.shared.voice_state.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }

        pub fn set_mode_visual(&self, mode: OperatingMode) {
            *self.shared.mode_visual.lock().unwrap_or_else(|e| e.into_inner()) = mode;
            self.shared.post_to_dock(WM_APP_SYNC_UI, 0, 0);
        }

        pub fn set_pace_visual(&self, pace: PaceMode) {
            *self.shared.pace_visual.lock().unwrap_or_else(|e| e.into_inner()) = pace;
            self.shared.post_to_dock(WM_APP_SYNC_UI, 0, 0);
        }

        pub fn set_status_toast(&self, text: impl Into<String>, ttl_ms: u64) {
            let deadline = Instant::now() + Duration::from_millis(ttl_ms.max(500));
            *self.shared.status_toast.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((text.into(), deadline));
            self.shared.post_to_dock(WM_APP_SYNC_UI, 0, 0);
        }

        pub fn register_on_ui_command(&self, cb: UiCommandCallback) {
            *self.shared.ui_callback.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
        }

        pub fn emit_ui_command(&self, cmd: UiCommand) {
            let cb = self
                .shared
                .ui_callback
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(f) = cb {
                f(cmd);
            }
        }

        pub fn wake(&self) {
            self.shared.post_to_dock(WM_APP_WAKE, 0, 0);
        }

        pub fn set_dock_visible(&self, visible: bool) {
            self.shared
                .post_to_dock(WM_APP_SET_DOCK_VISIBLE, usize::from(visible), 0);
        }

        pub fn toggle_popover(&self) {
            self.shared.post_to_dock(WM_APP_TOGGLE_POPOVER, 0, 0);
        }

        pub fn show_popover_initial(&self) {
            self.shared.post_to_dock(WM_APP_SHOW_POPOVER_INITIAL, 0, 0);
        }

        pub fn toggle_drawer(&self) {
            self.shared.post_to_dock(WM_APP_TOGGLE_DRAWER, 0, 0);
        }

        pub fn toggle_voice_pill(&self) {
            self.shared.post_to_dock(WM_APP_TOGGLE_VOICE_PILL, 0, 0);
        }

        pub fn set_voice_pill_visible(&self, visible: bool) {
            self.shared
                .post_to_dock(WM_APP_SET_VOICE_PILL_VISIBLE, usize::from(visible), 0);
        }

        pub fn hide_overlay_now(&self) {
            self.shared.post_to_dock(WM_APP_HIDE_OVERLAY, 0, 0);
        }

        pub fn is_overlay_visible(&self) -> bool {
            self.shared.overlay_visible.load(Ordering::SeqCst)
        }

        pub fn is_dock_visible(&self) -> bool {
            self.shared.dock_visible.load(Ordering::SeqCst)
        }

        pub fn is_popover_visible(&self) -> bool {
            self.shared.popover_visible.load(Ordering::SeqCst)
        }

        pub fn is_drawer_visible(&self) -> bool {
            self.shared.drawer_visible.load(Ordering::SeqCst)
        }

        pub fn is_voice_pill_visible(&self) -> bool {
            self.shared.voice_pill_visible.load(Ordering::SeqCst)
        }

        pub fn slot_anchors(&self) -> Vec<(f32, f32)> {
            self.shared
                .slot_anchors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

        pub fn shutdown(&self) {
            self.shared.shutdown_requested.store(true, Ordering::SeqCst);
            self.shared.post_to_dock(WM_APP_SHUTDOWN, 0, 0);
            let _ = &self.physics;
            if let Ok(mut guard) = self.join_handle.lock() {
                if let Some(jh) = guard.take() {
                    // Prevent self-join deadlock if invoked from the Win32 UI thread itself!
                    if jh.thread().id() != thread::current().id() {
                        let _ = jh.join();
                    }
                }
            }
        }

        pub fn request_quit(&self) {
            self.shutdown();
            if !self.shared.quit_notified.swap(true, Ordering::SeqCst) {
                (self.on_quit)();
            }
        }
    }

    fn run_win32_glass_loop(
        physics: SharedPhysics,
        on_quit: Arc<dyn Fn() + Send + Sync + 'static>,
        shared: Arc<SharedVisibility>,
        ready_tx: std::sync::mpsc::SyncSender<()>,
    ) {
        unsafe {
            let (work_rect, screen_w, screen_h) = query_primary_work_area();
            {
                let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
                eng.set_screen_size(screen_w, screen_h);
            }

            let dock = RightCursorDock::new(
                work_rect.left,
                work_rect.top,
                work_rect.right - work_rect.left,
                work_rect.bottom - work_rect.top,
            );
            dock.sync_anchors(&physics);
            *shared.slot_anchors.lock().unwrap_or_else(|e| e.into_inner()) = dock.slot_anchors();

            let Ok(overlay) = MultiCursorOverlay::new(screen_w, screen_h) else {
                tracing::error!("Failed to create Win32 MultiCursorOverlay");
                let _ = ready_tx.send(());
                return;
            };
            let Ok(hmodule) = GetModuleHandleW(PCWSTR::null()) else {
                let _ = ready_tx.send(());
                return;
            };
            let hinstance = HINSTANCE(hmodule.0);

            for (name, proc_fn, cursor_id) in [
                (
                    "AetherLiquidDockV5Class",
                    dock_wnd_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                    IDC_HAND,
                ),
                ("AetherLiquidPopoverV5Class", popover_wnd_proc as _, IDC_ARROW),
                ("AetherLiquidDrawerV5Class", drawer_wnd_proc as _, IDC_ARROW),
                ("AetherLiquidVoicePillV5Class", voice_pill_wnd_proc as _, IDC_ARROW),
            ] {
                let cn = wide_null(name);
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(proc_fn),
                    hInstance: hinstance,
                    hCursor: LoadCursorW(HINSTANCE::default(), cursor_id).unwrap_or_default(),
                    lpszClassName: PCWSTR(cn.as_ptr()),
                    ..Default::default()
                };
                let _ = RegisterClassExW(&wc);
            }

            let geom = dock.geometry();
            let (px, py, pw, ph) = geom.popover_rect(work_rect.top, work_rect.bottom);
            let (dx, dy, dw, dh) = geom.drawer_rect(work_rect.top, work_rect.bottom);
            let cfg_opt = shared.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let voice_pill_pos = cfg_opt
                .as_ref()
                .and_then(|c| c.voice_pill_pos())
                .map(|(x, y)| {
                    clamp_voice_pill_pos(
                        x,
                        y,
                        work_rect.left,
                        work_rect.top,
                        work_rect.right - work_rect.left,
                        work_rect.bottom - work_rect.top,
                    )
                })
                .unwrap_or_else(|| {
                    default_voice_pill_pos(
                        work_rect.left,
                        work_rect.top,
                        work_rect.right - work_rect.left,
                        work_rect.bottom - work_rect.top,
                    )
                });

            // ALL 4 HWNDs use WS_EX_LAYERED + UpdateLayeredWindow (ULW_ALPHA) exclusively.
            // Zero DwmExtendFrameIntoClientArea / DWMWCP_ROUND -> zero rectangular corner bleed!
            let dock_hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(wide_null("AetherLiquidDockV5Class").as_ptr()),
                PCWSTR(wide_null("Aether Dock").as_ptr()),
                WS_POPUP,
                geom.left,
                geom.top,
                geom.width as i32,
                geom.height as i32,
                HWND::default(),
                HMENU::default(),
                hinstance,
                None,
            )
            .unwrap_or_default();

            let popover_hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(wide_null("AetherLiquidPopoverV5Class").as_ptr()),
                PCWSTR(wide_null("Aether Menu").as_ptr()),
                WS_POPUP,
                px,
                py,
                pw as i32,
                ph as i32,
                HWND::default(),
                HMENU::default(),
                hinstance,
                None,
            )
            .unwrap_or_default();

            let drawer_hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                PCWSTR(wide_null("AetherLiquidDrawerV5Class").as_ptr()),
                PCWSTR(wide_null("Aether More").as_ptr()),
                WS_POPUP,
                dx,
                dy,
                dw as i32,
                dh as i32,
                HWND::default(),
                HMENU::default(),
                hinstance,
                None,
            )
            .unwrap_or_default();

            let voice_pill_hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(wide_null("AetherLiquidVoicePillV5Class").as_ptr()),
                PCWSTR(wide_null("Aether Live Voice").as_ptr()),
                WS_POPUP,
                voice_pill_pos.0,
                voice_pill_pos.1,
                VOICE_PILL_WIDTH as i32,
                VOICE_PILL_HEIGHT as i32,
                HWND::default(),
                HMENU::default(),
                hinstance,
                None,
            )
            .unwrap_or_default();

            for hwnd in [dock_hwnd, popover_hwnd, drawer_hwnd, voice_pill_hwnd] {
                if !hwnd.is_invalid() {
                    apply_layered_capture_exclusion(hwnd);
                }
            }

            let destroy_all_hw = || {
                for hwnd in [voice_pill_hwnd, drawer_hwnd, popover_hwnd, dock_hwnd] {
                    if !hwnd.is_invalid() {
                        let _ = DestroyWindow(hwnd);
                    }
                }
            };

            let (
                Ok(dock_surface),
                Ok(popover_surface),
                Ok(drawer_surface),
                Ok(voice_pill_surface),
            ) = (
                LayeredSurface::new(DOCK_WIDTH, DOCK_HEIGHT),
                LayeredSurface::new(POPOVER_WIDTH, POPOVER_HEIGHT),
                LayeredSurface::new(DRAWER_WIDTH, DRAWER_HEIGHT),
                LayeredSurface::new(VOICE_PILL_WIDTH, VOICE_PILL_HEIGHT),
            ) else {
                destroy_all_hw();
                let _ = ready_tx.send(());
                return;
            };

            let voice_pill = VoicePillState::default();
            let Some(voice_pill_pixmap) = Pixmap::new(VOICE_PILL_WIDTH, VOICE_PILL_HEIGHT) else {
                destroy_all_hw();
                let _ = ready_tx.send(());
                return;
            };

            let mut state = Box::new(UiThreadState {
                physics: Arc::clone(&physics),
                on_quit,
                shared: Arc::clone(&shared),
                dock,
                overlay,
                voice_pill,
                voice_pill_pos,
                voice_pill_pixmap,
                dock_hwnd,
                popover_hwnd,
                drawer_hwnd,
                voice_pill_hwnd,
                dock_surface,
                popover_surface,
                drawer_surface,
                voice_pill_surface,
                work_rect,
                timer_running: false,
                tint_timer_running: false,
                last_tick: Instant::now(),
                tray_icon: None,
                tray_added: false,
                tracking_popover_mouse: false,
                tracking_drawer_mouse: false,
                tracking_pill_mouse: false,
                dragging_pill: false,
                pill_can_drag: false,
                pill_down_pos: None,
                drag_offset: (0, 0),
                popover_pos: (px, py),
                drawer_pos: (dx, dy),
                quit_posted: false,
            });

            let ptr: *mut UiThreadState = &mut *state;
            for hwnd in [dock_hwnd, popover_hwnd, drawer_hwnd, voice_pill_hwnd] {
                if !hwnd.is_invalid() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
                }
            }
            *shared.dock_hwnd_raw.lock().unwrap_or_else(|e| e.into_inner()) = dock_hwnd.0 as isize;

            state.install_tray();
            if let Some(t) =
                sample_screen_rect_glass(geom.left, geom.top, geom.width as i32, geom.height as i32)
            {
                state.dock.set_dock_tint(t);
            }
            let init_frame = physics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot_frame();
            state.present_dock_with(&init_frame);
            state.present_popover();
            state.present_drawer();
            state.present_voice_pill();

            let _ = ShowWindow(dock_hwnd, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(popover_hwnd, SW_HIDE);
            let _ = ShowWindow(drawer_hwnd, SW_HIDE);
            let _ = ShowWindow(voice_pill_hwnd, SW_HIDE); // Live Voice starts OFF
            state.ensure_tint_timer();

            let _ = ready_tx.send(());

            if !shared.shutdown_requested.load(Ordering::SeqCst) {
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            state.stop_120hz_timer();
            state.stop_tint_timer();
            state.remove_tray();
            *shared.dock_hwnd_raw.lock().unwrap_or_else(|e| e.into_inner()) = 0;
            for hwnd in [voice_pill_hwnd, drawer_hwnd, popover_hwnd, dock_hwnd] {
                if !hwnd.is_invalid() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }
}

#[cfg(windows)]
pub use win32_glass::GlassEngineHandle;

// ---------------------------------------------------------------------------
// Headless Cross-Platform GlassEngineHandle / DockHandle (Linux & Tests)
// ---------------------------------------------------------------------------

#[cfg(not(windows))]
mod headless_glass {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use tiny_skia::Pixmap;

    use super::{RightCursorDock, UiCommand, UiCommandCallback};
    use crate::config::ConfigStore;
    use crate::physics::SharedPhysics;
    use crate::platform::hooks::KillSwitch;
    use crate::platform::overlay::MultiCursorOverlay;
    use crate::platform::voice_pill::{
        render_voice_pill_frame, VoicePillState, VOICE_PILL_HEIGHT, VOICE_PILL_WIDTH,
    };
    use crate::protocol::{OperatingMode, PaceMode, VoiceState};

    struct HeadlessState {
        dock: RightCursorDock,
        overlay: MultiCursorOverlay,
        voice_pill: VoicePillState,
        voice_pill_pixmap: Pixmap,
        config: Option<ConfigStore>,
        ui_callback: Option<UiCommandCallback>,
        on_quit: Arc<dyn Fn() + Send + Sync + 'static>,
    }

    /// Cross-platform headless `GlassEngineHandle` mirroring the Win32 120fps GUI + Tray API.
    #[derive(Clone)]
    pub struct GlassEngineHandle {
        physics: SharedPhysics,
        state: Arc<Mutex<HeadlessState>>,
        overlay_visible: Arc<AtomicBool>,
        dock_visible: Arc<AtomicBool>,
        popover_visible: Arc<AtomicBool>,
        drawer_visible: Arc<AtomicBool>,
        voice_pill_visible: Arc<AtomicBool>,
        shutdown_flag: Arc<AtomicBool>,
    }

    impl GlassEngineHandle {
        pub fn spawn(
            physics: SharedPhysics,
            kill_switch: Arc<KillSwitch>,
            on_quit: Arc<dyn Fn() + Send + Sync + 'static>,
        ) -> Self {
            let (sw, sh) = {
                let g = physics.lock().unwrap_or_else(|e| e.into_inner());
                g.screen_size()
            };
            let dock = RightCursorDock::new(0, 0, sw as i32, sh as i32);
            dock.sync_anchors(&physics);
            let overlay = MultiCursorOverlay::new(sw, sh).expect("headless overlay pixmap");
            let voice_pill = VoicePillState::default();
            let voice_pill_pixmap =
                Pixmap::new(VOICE_PILL_WIDTH, VOICE_PILL_HEIGHT).expect("headless voice pill");

            let overlay_visible = Arc::new(AtomicBool::new(false));
            let dock_visible = Arc::new(AtomicBool::new(true));
            let popover_visible = Arc::new(AtomicBool::new(false));
            let drawer_visible = Arc::new(AtomicBool::new(false));
            let voice_pill_visible = Arc::new(AtomicBool::new(false)); // Starts OFF!
            let shutdown_flag = Arc::new(AtomicBool::new(false));

            let state = Arc::new(Mutex::new(HeadlessState {
                dock,
                overlay,
                voice_pill,
                voice_pill_pixmap,
                config: None,
                ui_callback: None,
                on_quit,
            }));

            {
                let ks_state = Arc::clone(&state);
                let ks_ov = Arc::clone(&overlay_visible);
                kill_switch.register_on_trip(Box::new(move || {
                    if let Ok(mut st) = ks_state.lock() {
                        st.overlay.hide_immediately();
                    }
                    ks_ov.store(false, Ordering::SeqCst);
                }));
            }

            Self {
                physics,
                state,
                overlay_visible,
                dock_visible,
                popover_visible,
                drawer_visible,
                voice_pill_visible,
                shutdown_flag,
            }
        }

        pub fn attach_config(&self, config: ConfigStore) {
            if let Ok(mut st) = self.state.lock() {
                let mode = config.mode();
                let pace = config.pace();
                st.dock.popover_state_mut().active_mode = mode;
                st.dock.drawer_state_mut().sync_from_config(&config);
                st.voice_pill.mode_badge = mode.display_name().to_string();
                st.dock.drawer_state_mut().pace = pace;
                st.config = Some(config);
            }
        }

        pub fn set_antigravity_connected(&self, connected: bool) {
            if let Ok(mut st) = self.state.lock() {
                st.dock.popover_state_mut().set_antigravity_connected(connected);
                if st.dock.is_popover_visible() {
                    let _ = st.dock.render_popover();
                }
            }
        }

        pub fn set_voice_state(&self, voice: VoiceState) {
            if let Ok(mut st) = self.state.lock() {
                let call_open = voice.is_call_open();
                st.dock.popover_state_mut().voice_call_open = call_open;
                match &voice {
                    VoiceState::Idle => st.voice_pill.clear_feedback(),
                    VoiceState::Listening { partial_text, .. }
                        if !partial_text.trim().is_empty() =>
                    {
                        st.voice_pill.clear_feedback();
                    }
                    VoiceState::Transcribing => st.voice_pill.clear_feedback(),
                    VoiceState::SpeakingFeedback { text } => {
                        st.voice_pill.set_feedback(text.clone());
                    }
                    _ => {}
                }
                st.voice_pill.voice_state = voice;
                st.voice_pill.visible = call_open;
                self.voice_pill_visible.store(call_open, Ordering::SeqCst);
                st.render_voice_pill();
            }
        }

        pub fn voice_state(&self) -> VoiceState {
            self.state
                .lock()
                .map(|st| st.voice_pill.voice_state.clone())
                .unwrap_or_default()
        }

        pub fn set_mode_visual(&self, mode: OperatingMode) {
            if let Ok(mut st) = self.state.lock() {
                st.dock.popover_state_mut().active_mode = mode;
                st.voice_pill.mode_badge = mode.display_name().to_string();
                if st.dock.is_popover_visible() {
                    let _ = st.dock.render_popover();
                }
                st.render_voice_pill();
            }
        }

        pub fn set_pace_visual(&self, pace: PaceMode) {
            if let Ok(mut st) = self.state.lock() {
                st.dock.drawer_state_mut().pace = pace;
                if st.dock.is_drawer_visible() {
                    let _ = st.dock.render_drawer();
                }
            }
        }

        pub fn set_status_toast(&self, text: impl Into<String>, ttl_ms: u64) {
            if let Ok(mut st) = self.state.lock() {
                st.dock.popover_state_mut().toast_override =
                    Some((text.into(), Instant::now() + Duration::from_millis(ttl_ms.max(500))));
                if st.dock.is_popover_visible() {
                    let _ = st.dock.render_popover();
                }
            }
        }

        pub fn register_on_ui_command(&self, cb: UiCommandCallback) {
            if let Ok(mut st) = self.state.lock() {
                st.ui_callback = Some(cb);
            }
        }

        pub fn emit_ui_command(&self, cmd: UiCommand) {
            let cb = self.state.lock().ok().and_then(|st| st.ui_callback.clone());
            if let Some(f) = cb {
                f(cmd);
            }
        }

        pub fn wake(&self) {
            if self.shutdown_flag.load(Ordering::SeqCst) {
                return;
            }
            let frame = {
                let guard = self.physics.lock().unwrap_or_else(|e| e.into_inner());
                guard.snapshot_frame()
            };
            if let Ok(mut st) = self.state.lock() {
                st.overlay.present_frame(&frame);
                let _ = st.dock.render_dock(&frame);
                st.voice_pill.thinking_shimmer = frame.thinking_shimmer;
                st.voice_pill.shimmer_phase = frame.thinking_shimmer_phase;
                st.voice_pill.has_active_motion = frame.has_active_motion;
                if st.voice_pill.visible {
                    st.render_voice_pill();
                }
                self.overlay_visible.store(st.overlay.is_visible(), Ordering::SeqCst);
            }
        }

        pub fn set_dock_visible(&self, visible: bool) {
            self.dock_visible.store(visible, Ordering::SeqCst);
            if let Ok(mut st) = self.state.lock() {
                st.dock.set_dock_visible(visible);
                if !visible {
                    st.dock.set_popover_visible(false);
                    self.popover_visible.store(false, Ordering::SeqCst);
                    self.drawer_visible.store(false, Ordering::SeqCst);
                }
            }
        }

        pub fn toggle_popover(&self) {
            if let Ok(mut st) = self.state.lock() {
                let next = st.dock.toggle_popover();
                if next {
                    let _ = st.dock.render_popover();
                } else {
                    self.drawer_visible.store(false, Ordering::SeqCst);
                }
                self.popover_visible.store(next, Ordering::SeqCst);
            }
        }

        pub fn show_popover_initial(&self) {
            if let Ok(mut st) = self.state.lock() {
                st.dock.set_popover_visible(true);
                let _ = st.dock.render_popover();
                self.popover_visible.store(true, Ordering::SeqCst);
            }
        }

        pub fn toggle_drawer(&self) {
            if let Ok(mut st) = self.state.lock() {
                if !st.dock.is_popover_visible() {
                    st.dock.set_popover_visible(true);
                    self.popover_visible.store(true, Ordering::SeqCst);
                }
                let next = st.dock.toggle_drawer();
                if next {
                    if let Some(cfg) = st.config.clone() {
                        st.dock.drawer_state_mut().sync_from_config(&cfg);
                    }
                    let _ = st.dock.render_drawer();
                }
                let _ = st.dock.render_popover();
                self.drawer_visible.store(next, Ordering::SeqCst);
            }
        }

        pub fn toggle_voice_pill(&self) {
            let next = !self.voice_pill_visible.load(Ordering::SeqCst);
            self.set_voice_pill_visible(next);
        }

        pub fn set_voice_pill_visible(&self, visible: bool) {
            if let Ok(mut st) = self.state.lock() {
                st.voice_pill.visible = visible;
                st.dock.popover_state_mut().voice_call_open = visible;
                if visible {
                    st.render_voice_pill();
                } else {
                    st.voice_pill.clear_feedback();
                }
                self.voice_pill_visible.store(visible, Ordering::SeqCst);
            }
        }

        pub fn hide_overlay_now(&self) {
            if let Ok(mut st) = self.state.lock() {
                st.overlay.hide_immediately();
            }
            self.overlay_visible.store(false, Ordering::SeqCst);
        }

        pub fn is_overlay_visible(&self) -> bool {
            self.overlay_visible.load(Ordering::SeqCst)
        }

        pub fn is_dock_visible(&self) -> bool {
            self.dock_visible.load(Ordering::SeqCst)
        }

        pub fn is_popover_visible(&self) -> bool {
            self.popover_visible.load(Ordering::SeqCst)
        }

        pub fn is_drawer_visible(&self) -> bool {
            self.drawer_visible.load(Ordering::SeqCst)
        }

        pub fn is_voice_pill_visible(&self) -> bool {
            self.voice_pill_visible.load(Ordering::SeqCst)
        }

        pub fn slot_anchors(&self) -> Vec<(f32, f32)> {
            self.state.lock().map(|st| st.dock.slot_anchors()).unwrap_or_default()
        }

        pub fn shutdown(&self) {
            self.shutdown_flag.store(true, Ordering::SeqCst);
            self.hide_overlay_now();
        }

        pub fn request_quit(&self) {
            self.shutdown();
            let cb = self.state.lock().ok().map(|st| Arc::clone(&st.on_quit));
            if let Some(f) = cb {
                f();
            }
        }
    }

    impl HeadlessState {
        fn render_voice_pill(&mut self) {
            render_voice_pill_frame(&mut self.voice_pill_pixmap, &self.voice_pill);
        }
    }
}

#[cfg(not(windows))]
pub use headless_glass::GlassEngineHandle;

/// Alias exported for callers importing `DockHandle`.
pub type DockHandle = GlassEngineHandle;

#[cfg(test)]
mod tests {
    #[cfg(not(windows))]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[cfg(not(windows))]
    use std::sync::Mutex;

    use super::*;
    #[cfg(not(windows))]
    use crate::config::AetherConfig;
    use crate::physics::{PhysicsEngine, FRAME_DT_120HZ};
    #[cfg(not(windows))]
    use crate::platform::hooks::KillSwitch;
    use crate::protocol::CursorRole;
    #[cfg(not(windows))]
    use crate::protocol::VoiceState;

    fn count_nonzero_alpha(data: &[u8]) -> usize {
        data.chunks_exact(4).filter(|px| px[3] > 0).count()
    }

    fn corner_alphas_zero(pm: &Pixmap) -> bool {
        let w = pm.width() - 1;
        let h = pm.height() - 1;
        pm.pixel(0, 0).unwrap().alpha() == 0
            && pm.pixel(w, 0).unwrap().alpha() == 0
            && pm.pixel(0, h).unwrap().alpha() == 0
            && pm.pixel(w, h).unwrap().alpha() == 0
    }

    #[test]
    fn dock_geometry_pins_right_edge_and_places_menu_and_drawer_cleanly() {
        let geom = compute_dock_geometry(0, 0, 1920, 1080);
        let (px, py, pw, ph) = geom.popover_rect(0, 1080);
        assert_eq!((pw, ph), (POPOVER_WIDTH, POPOVER_HEIGHT));
        assert!(px + pw as i32 <= geom.left + GLASS_PAD as i32);
        assert!(py > 0 && py + (ph as i32) < 1080);

        let (dx, dy, dw, dh) = geom.drawer_rect(0, 1080);
        assert_eq!((dw, dh), (DRAWER_WIDTH, DRAWER_HEIGHT));
        assert!(dx + dw as i32 <= px + GLASS_PAD as i32);
        assert_eq!(dy, py);
    }

    #[test]
    fn popover_has_live_voice_two_modes_no_team_quit_and_transparent_corners() {
        let mut pm = Pixmap::new(POPOVER_WIDTH, POPOVER_HEIGHT).unwrap();
        let state = PopoverState {
            antigravity_connected: true,
            status_pill_text: "Antigravity Ready".to_string(),
            toast_override: None,
            voice_call_open: false,
            active_mode: OperatingMode::Skydive,
            drawer_open: false,
            hovered_button: Some(PopoverAction::SelectMode(OperatingMode::Burst)),
            hover_pos: Some((180.0, 250.0)),
            adaptive_tint: DEFAULT_GLASS_TINT,
        };
        render_popover_frame(&mut pm, &state);
        assert!(count_nonzero_alpha(pm.data()) > 20_000);
        assert!(corner_alphas_zero(&pm));

        let rects = popover_button_rects();
        assert_eq!(rects.len(), 7);
        let labels: Vec<&str> = rects.iter().map(|b| b.label).collect();
        assert_eq!(
            labels,
            vec![
                "Close",
                "Start Live Voice",
                "Connect Antigravity",
                "More",
                "Skydive",
                "Burst",
                "Quit"
            ]
        );
        assert!(!labels.contains(&"Team"));
        for btn in rects {
            let cx = btn.x + btn.w * 0.5;
            let cy = btn.y + btn.h * 0.5;
            assert_eq!(hit_test_popover_button(cx, cy), Some(btn.action));
        }
    }

    #[test]
    fn more_drawer_renders_speed_quick_open_setup_tools_and_transparent_corners() {
        let mut state = DrawerState::default();
        assert_eq!(state.tasks.len(), 3);
        let mut pm = Pixmap::new(DRAWER_WIDTH, DRAWER_HEIGHT).unwrap();
        render_drawer_frame(&mut pm, &state);
        assert!(count_nonzero_alpha(pm.data()) > 12_000);
        assert!(corner_alphas_zero(&pm));

        let l = drawer_layout();
        assert_eq!(hit_test_drawer(l.close_x, l.close_y, &state), Some(DrawerAction::Close));
        assert_eq!(
            hit_test_drawer(l.content_x + 20.0, l.pace_y + 15.0, &state),
            Some(DrawerAction::SelectPace(PaceMode::Smooth))
        );
        assert_eq!(
            hit_test_drawer(l.content_x + l.content_w * 0.5, l.pace_y + 15.0, &state),
            Some(DrawerAction::SelectPace(PaceMode::Fast))
        );
        assert_eq!(
            hit_test_drawer(l.content_x + l.content_w - 15.0, l.pace_y + 15.0, &state),
            Some(DrawerAction::SelectPace(PaceMode::Insane))
        );
        assert_eq!(
            hit_test_drawer(l.content_x + 40.0, l.tasks_y + 10.0, &state),
            Some(DrawerAction::RunTask("youtube".into()))
        );
        assert_eq!(
            hit_test_drawer(l.content_x + 40.0, l.setup_shortcut_y + 10.0, &state),
            Some(DrawerAction::CreateDesktopShortcut)
        );
        assert_eq!(
            hit_test_drawer(l.content_x + 40.0, l.setup_fl_y + 10.0, &state),
            Some(DrawerAction::InstallFlBridge)
        );
        assert_eq!(
            hit_test_drawer(l.add_btn_x + 12.0, l.add_btn_y + 8.0, &state),
            Some(DrawerAction::OpenAddForm)
        );

        // Verify >4 Quick Open items expose scroll chevrons and keep all custom tasks reachable
        for idx in 1..=3 {
            state.new_title = format!("Custom {idx}");
            state.new_target = format!("https://example{idx}.com");
            let t = state.build_new_custom_task().expect("custom task");
            state.tasks.push(t);
        }
        assert_eq!(state.tasks.len(), 6);
        assert_eq!(
            hit_test_drawer(l.scroll_dn_x + 6.0, l.add_btn_y + 8.0, &state),
            Some(DrawerAction::ScrollTasksDown)
        );
        state.scroll_by(2);
        assert_eq!(state.scroll_offset(), 2);
        assert!(matches!(
            hit_test_drawer(l.content_x + 40.0, l.tasks_y + 3.0 * (l.task_row_h + 3.0) + 10.0, &state),
            Some(DrawerAction::RunTask(ref id)) if id.starts_with("custom-3-")
        ));
        let mut scrolled_pm = Pixmap::new(DRAWER_WIDTH, DRAWER_HEIGHT).unwrap();
        render_drawer_frame(&mut scrolled_pm, &state);
        assert_ne!(pm.data(), scrolled_pm.data());

        state.adding_custom = true;
        state.new_title = "Docs RS".to_string();
        state.new_target = "https://docs.rs".to_string();
        let mut form_pm = Pixmap::new(DRAWER_WIDTH, DRAWER_HEIGHT).unwrap();
        render_drawer_frame(&mut form_pm, &state);
        assert_ne!(pm.data(), form_pm.data());
        let created = state.build_new_custom_task().expect("custom task");
        assert_eq!(created.title, "Docs RS");
        assert_eq!(created.url.as_deref(), Some("https://docs.rs"));
    }

    #[test]
    fn dock_renders_resting_active_shimmer_and_transparent_corners() {
        let mut engine = PhysicsEngine::new(1920, 1080, PaceMode::Fast);
        let mut dock = RightCursorDock::new(0, 0, 1920, 1080);

        let idle_px = dock.render_dock(&engine.snapshot_frame()).to_vec();
        assert!(corner_alphas_zero(dock.dock_pixmap()));
        engine.launch_cursor(0, 500.0, 400.0, CursorRole::Navigator, Some("Skydive"), None, None);
        let active_px = dock.render_dock(&engine.tick(0.06)).to_vec();
        assert_ne!(idle_px, active_px);

        engine.return_cursor_to_dock(0);
        let mut sf = engine.snapshot_frame();
        for _ in 0..40 {
            sf = engine.tick(FRAME_DT_120HZ);
            if sf.has_dock_shimmer {
                break;
            }
        }
        assert!(sf.has_dock_shimmer);
        let shimmer_px = dock.render_dock(&sf).to_vec();
        assert_ne!(shimmer_px, idle_px);
    }

    #[cfg(not(windows))]
    #[test]
    fn headless_glass_handle_starts_voice_off_and_toggles_drawer_pace_and_quit_cleanly() {
        let physics = PhysicsEngine::shared_with_mode(1920, 1080, OperatingMode::Skydive);
        let ks = KillSwitch::new();
        let quit_called = Arc::new(AtomicBool::new(false));
        let q = Arc::clone(&quit_called);
        let handle = GlassEngineHandle::spawn(
            Arc::clone(&physics),
            Arc::clone(&ks),
            Arc::new(move || q.store(true, Ordering::SeqCst)),
        );

        let cfg = ConfigStore::new_in_memory(AetherConfig::default());
        handle.attach_config(cfg);

        let captured = Arc::new(Mutex::new(Vec::<UiCommand>::new()));
        let cap = Arc::clone(&captured);
        handle.register_on_ui_command(Arc::new(move |cmd| {
            cap.lock().unwrap().push(cmd);
        }));

        // Live Voice MUST start OFF on launch
        assert!(!handle.is_voice_pill_visible());
        handle.toggle_voice_pill();
        assert!(handle.is_voice_pill_visible());
        handle.toggle_voice_pill();
        assert!(!handle.is_voice_pill_visible());

        // More drawer opens cleanly with popover
        handle.toggle_drawer();
        assert!(handle.is_drawer_visible());
        assert!(handle.is_popover_visible());
        handle.toggle_drawer();
        assert!(!handle.is_drawer_visible());

        handle.set_mode_visual(OperatingMode::Burst);
        handle.set_pace_visual(PaceMode::Smooth);
        handle.set_voice_state(VoiceState::Listening {
            rms: 0.65,
            partial_text: "Open YouTube".to_string(),
        });
        assert!(handle.voice_state().is_listening());
        assert!(handle.is_voice_pill_visible());

        handle.set_voice_state(VoiceState::Idle);
        assert!(!handle.is_voice_pill_visible());

        handle.emit_ui_command(UiCommand::ToggleVoiceCall);
        assert_eq!(captured.lock().unwrap().len(), 1);

        handle.request_quit();
        assert!(quit_called.load(Ordering::SeqCst));
    }
}
