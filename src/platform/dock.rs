//! Aether v4.0 Adaptive Liquid Glass Dock, Main Popover (`image_2.png`),
//! Left Quick Tasks Drawer (`image_3.png` & `image_4.png`), Movable Prompt Bar (`image_5.png`),
//! and Native Windows 11 System Tray (`Shell_NotifyIconW`).
//!
//! ## Visual Design (Adaptive Obsidian Liquid Glass × Purple-to-Cyan Specular Rim)
//! - **Right-Side Vertical Capsule (`50px` wide, `14px` flush right margin, vertically centered)**:
//!   - Native Windows 11 DWM Acrylic (`DWMSBT_TRANSIENTWINDOW = 3` + `DWMWCP_ROUND = 2` +
//!     `DwmExtendFrameIntoClientArea(-1)`).
//!   - 6 glowing resting mini-cursors, hollow active rings, `240ms` landing shimmer, bottom readiness dot.
//! - **Main Popover (`344 × 276`, matching `image_2.png`)**:
//!   - Glowing cyan cursor logo + `Aether` wordmark + `● Antigravity Ready` pill (`Not Connected` in amber).
//!   - Clean 3-row stack: `Connect Antigravity`, `Install FL Bridge`, `More` (toggles Left Quick Tasks Drawer).
//!   - Bottom 3-mode segmented glass tray with glowing active bottom rim: `Skydive` | `Burst` | `Team`.
//!   - Zero clutter: `Quit Aether` lives strictly in the System Tray / right-click context menu.
//! - **Left Quick Tasks Drawer (`188 × 276`, matching `image_3.png` & `image_4.png`)**:
//!   - Crisp vector brand icons for `YouTube`, `Chrome`, `GitHub`, plus persisted user `custom_tasks`.
//!   - Inline `+ Add Custom Task` form persisting directly to `ConfigStore::add_custom_task`.
//! - **Movable Floating Prompt Bar (`520 × 56`, matching `image_5.png`)**:
//!   - Bottom-center default, draggable anywhere on screen with persisted `(x, y)` coordinates.

use std::sync::Arc;

use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, PathBuilder, Pixmap,
    Point, SpreadMode, Stroke, Transform,
};

use crate::config::ConfigStore;
use crate::physics::OverlayFrame;
use crate::platform::overlay::{
    build_pointer_path, fill_circle, rounded_rect_path, stroke_circle,
};
use crate::platform::text::{draw_text, draw_text_centered, measure_text, truncate_with_ellipsis};
use crate::protocol::{
    builtin_quick_tasks, slot_color_hex, CursorState, CursorVisual, OperatingMode,
    PromptSubmitRequest, QuickTask, VoiceState, MAX_CURSORS,
};

/// Width of the signature right-side vertical liquid-glass capsule (pixels).
pub const DOCK_WIDTH: u32 = 50;

/// Height of the right-side vertical liquid-glass capsule (6 resting slots + live status dot).
pub const DOCK_HEIGHT: u32 = 252;

/// Flush margin from the right edge of the primary monitor work area (pixels).
pub const DOCK_EDGE_MARGIN: i32 = 14;

/// Local Y coordinate of slot 0 inside the dock capsule.
pub const DOCK_FIRST_SLOT_Y: f32 = 28.0;

/// Vertical center-to-center spacing between resting cursor slots.
pub const DOCK_SLOT_SPACING: f32 = 34.0;

/// Width of the v4.0 Liquid Glass Main Popover card matching `image_2.png` (pixels).
pub const POPOVER_WIDTH: u32 = 344;

/// Height of the v4.0 Liquid Glass Main Popover card matching `image_2.png` (pixels).
pub const POPOVER_HEIGHT: u32 = 276;

/// Horizontal gap between the popover card and the right-side dock capsule (pixels).
pub const POPOVER_GAP_PX: i32 = 10;

/// Width of the Left Quick Tasks Drawer matching `image_3.png` & `image_4.png` (pixels).
pub const DRAWER_WIDTH: u32 = 188;

/// Height of the Left Quick Tasks Drawer matching `image_3.png` & `image_4.png` (pixels).
pub const DRAWER_HEIGHT: u32 = 276;

/// Horizontal gap between the Left Quick Tasks Drawer and the main popover card (pixels).
pub const DRAWER_GAP_PX: i32 = 10;

/// Unified UI command emitted by Dock, Popover, Left Quick Tasks Drawer, and Prompt Bar
/// so `v4-bridge` can dispatch every user interaction straight into `ipc::dispatch_ipc_command`.
#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    SetMode(OperatingMode),
    SubmitPrompt(PromptSubmitRequest),
    TogglePromptBar,
    ToggleDrawer,
    AddCustomTask(QuickTask),
    RemoveCustomTask { id: String },
    ToggleVoice,
    EmergencyStop,
    ConnectAntigravity,
    InstallFlBridge,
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

    /// Screen rectangle `(left, top, width, height)` for the popover card opening cleanly to the
    /// left of the right-side dock capsule, vertically aligned with the dock center.
    pub fn popover_rect(&self, work_top: i32, work_bottom: i32) -> (i32, i32, u32, u32) {
        let left = (self.left - POPOVER_GAP_PX - POPOVER_WIDTH as i32).max(8);
        let dock_mid_y = self.top + (self.height as i32) / 2;
        let ideal_top = dock_mid_y - (POPOVER_HEIGHT as i32) / 2;
        let max_top = (work_bottom - POPOVER_HEIGHT as i32 - 8).max(work_top + 8);
        let top = ideal_top.clamp(work_top + 8, max_top);
        (left, top, POPOVER_WIDTH, POPOVER_HEIGHT)
    }

    /// Screen rectangle `(left, top, width, height)` for the Left Quick Tasks Drawer anchored
    /// directly to the left of the popover card (`image_3.png` & `image_4.png`).
    pub fn drawer_rect(&self, work_top: i32, work_bottom: i32) -> (i32, i32, u32, u32) {
        let (pop_left, pop_top, _, _) = self.popover_rect(work_top, work_bottom);
        let left = (pop_left - DRAWER_GAP_PX - DRAWER_WIDTH as i32).max(8);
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
    let h = work_h.max(300);
    let left = work_left + w - (DOCK_WIDTH as i32) - DOCK_EDGE_MARGIN;
    let top = work_top + (h - (DOCK_HEIGHT as i32)) / 2;
    DockGeometry {
        left: left.max(work_left + 8),
        top: top.max(work_top + 8),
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
// Main Popover Hit-Testing & State (`image_2.png`)
// ---------------------------------------------------------------------------

/// Actionable controls inside the v4.0 Main Liquid Glass Popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopoverAction {
    ConnectAntigravity,
    InstallFlBridge,
    ToggleMore,
    SelectMode(OperatingMode),
}

/// Hit-test rectangle for a single popover button or mode segment.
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

/// Layout geometry for the 3 stacked glass rows + 3-mode segmented tray (`image_2.png`).
pub fn popover_button_rects() -> [PopoverButtonRect; 6] {
    let x = 18.0_f32;
    let w = (POPOVER_WIDTH as f32) - 36.0;
    let row_h = 38.0_f32;
    let row_gap = 10.0_f32;
    let row0_y = 60.0_f32;

    let tray_y = row0_y + 3.0 * (row_h + row_gap) + 4.0;
    let tray_h = 64.0_f32;
    let seg_w = w / 3.0;

    [
        PopoverButtonRect {
            action: PopoverAction::ConnectAntigravity,
            label: "Connect Antigravity",
            x,
            y: row0_y,
            w,
            h: row_h,
        },
        PopoverButtonRect {
            action: PopoverAction::InstallFlBridge,
            label: "Install FL Bridge",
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
            action: PopoverAction::SelectMode(OperatingMode::Team),
            label: "Team",
            x: x + 2.0 * seg_w,
            y: tray_y,
            w: seg_w,
            h: tray_h,
        },
    ]
}

/// Hit-test local popover coordinates `(x, y)` against the 3 action rows + 3 mode segments.
pub fn hit_test_popover_button(x: f32, y: f32) -> Option<PopoverAction> {
    popover_button_rects()
        .into_iter()
        .find(|btn| btn.contains(x, y))
        .map(|btn| btn.action)
}

/// Visual state rendered inside the v4.0 Main Liquid Glass Popover (`image_2.png`).
#[derive(Debug, Clone)]
pub struct PopoverState {
    pub antigravity_connected: bool,
    pub status_pill_text: String,
    pub active_mode: OperatingMode,
    pub drawer_open: bool,
    pub hovered_button: Option<PopoverAction>,
    pub adaptive_tint: [u8; 4],
}

impl Default for PopoverState {
    fn default() -> Self {
        let connected = crate::installer::is_antigravity_connected();
        Self {
            antigravity_connected: connected,
            status_pill_text: if connected {
                "Antigravity Ready".to_string()
            } else {
                "Not Connected".to_string()
            },
            active_mode: OperatingMode::Skydive,
            drawer_open: false,
            hovered_button: None,
            adaptive_tint: [14, 16, 28, 224],
        }
    }
}

impl PopoverState {
    pub fn refresh_connection_status(&mut self) {
        let connected = crate::installer::is_antigravity_connected();
        self.antigravity_connected = connected;
        self.status_pill_text = if connected {
            "Antigravity Ready".to_string()
        } else {
            "Not Connected".to_string()
        };
    }
}

// ---------------------------------------------------------------------------
// Left Quick Tasks Drawer Hit-Testing & State (`image_3.png` & `image_4.png`)
// ---------------------------------------------------------------------------

/// Which inline quick-add field is currently focused inside the Left Quick Tasks Drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawerAddField {
    Title,
    Target,
}

/// Actionable hit target inside the Left Quick Tasks Drawer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrawerAction {
    Close,
    RunTask(String),
    RemoveTask(String),
    OpenAddForm,
    FocusAddTitle,
    FocusAddTarget,
    SaveNewTask,
    CancelAddForm,
}

/// Visual state backing the Left Quick Tasks Drawer (`image_3.png` & `image_4.png`).
#[derive(Debug, Clone)]
pub struct DrawerState {
    pub tasks: Vec<QuickTask>,
    pub hovered_task_id: Option<String>,
    pub adding_custom: bool,
    pub new_title: String,
    pub new_target: String,
    pub active_field: DrawerAddField,
    pub adaptive_tint: [u8; 4],
}

impl Default for DrawerState {
    fn default() -> Self {
        Self {
            tasks: builtin_quick_tasks(),
            hovered_task_id: None,
            adding_custom: false,
            new_title: String::new(),
            new_target: String::new(),
            active_field: DrawerAddField::Title,
            adaptive_tint: [14, 16, 28, 224],
        }
    }
}

impl DrawerState {
    pub fn sync_from_config(&mut self, config: &ConfigStore) {
        self.tasks = config.all_quick_tasks();
    }

    /// Commit the inline `+ Add Custom Task` form into a `QuickTask` if title is non-empty.
    pub fn build_new_custom_task(&mut self) -> Option<QuickTask> {
        let title = self.new_title.trim().to_string();
        if title.is_empty() {
            return None;
        }
        let target = self.new_target.trim().to_string();
        let (url, prompt_template, subtitle) = if target.starts_with("http://")
            || target.starts_with("https://")
        {
            (Some(target.clone()), None, "Open custom URL".to_string())
        } else if !target.is_empty() && !target.contains(' ') && target.contains('.') {
            (
                Some(format!("https://{target}")),
                None,
                "Open custom site".to_string(),
            )
        } else if !target.is_empty() {
            (None, Some(target), "Run custom prompt".to_string())
        } else {
            (None, Some(title.clone()), "Run custom task".to_string())
        };

        self.adding_custom = false;
        self.new_title.clear();
        self.new_target.clear();
        Some(QuickTask {
            id: String::new(),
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

/// Hit-test local coordinates `(x, y)` inside the Left Quick Tasks Drawer.
pub fn hit_test_drawer(x: f32, y: f32, state: &DrawerState) -> Option<DrawerAction> {
    let w = DRAWER_WIDTH as f32;
    let h = DRAWER_HEIGHT as f32;

    // Top-right close '×' button
    if x >= w - 34.0 && x <= w - 4.0 && y >= 4.0 && y <= 34.0 {
        return Some(DrawerAction::Close);
    }

    if state.adding_custom {
        // Inline quick-add form inside drawer
        if x >= 14.0 && x <= w - 14.0 && y >= 56.0 && y <= 88.0 {
            return Some(DrawerAction::FocusAddTitle);
        }
        if x >= 14.0 && x <= w - 14.0 && y >= 108.0 && y <= 140.0 {
            return Some(DrawerAction::FocusAddTarget);
        }
        if x >= 14.0 && x <= w * 0.5 - 4.0 && y >= h - 52.0 && y <= h - 18.0 {
            return Some(DrawerAction::SaveNewTask);
        }
        if x >= w * 0.5 + 4.0 && x <= w - 14.0 && y >= h - 52.0 && y <= h - 18.0 {
            return Some(DrawerAction::CancelAddForm);
        }
        return None;
    }

    // Bottom "+ Add Custom Task" row
    let add_y = h - 54.0;
    if x >= 12.0 && x <= w - 12.0 && y >= add_y && y <= h - 10.0 {
        return Some(DrawerAction::OpenAddForm);
    }

    // Visible task cards (up to 4 cards comfortably above + Add Custom Task)
    let start_y = 36.0_f32;
    let row_h = 46.0_f32;
    for (idx, task) in state.tasks.iter().take(4).enumerate() {
        let ry = start_y + (idx as f32) * row_h;
        if y >= ry && y < ry + row_h && x >= 10.0 && x <= w - 10.0 {
            if !task.builtin && x >= w - 32.0 {
                return Some(DrawerAction::RemoveTask(task.id.clone()));
            }
            return Some(DrawerAction::RunTask(task.id.clone()));
        }
    }

    None
}

// ---------------------------------------------------------------------------
// Adaptive Glass Panel & Vector Icon Primitives
// ---------------------------------------------------------------------------

#[inline]
fn rgba_alpha(rgb: [u8; 4], alpha: f32) -> Color {
    Color::from_rgba8(rgb[0], rgb[1], rgb[2], (alpha.clamp(0.0, 1.0) * 255.0) as u8)
}

/// Paint an adaptive obsidian liquid-glass card with the signature purple-to-cyan specular rim glow.
fn draw_adaptive_glass_card(pixmap: &mut Pixmap, radius: f32, tint: [u8; 4]) {
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let [tr, tg, tb, ta] = tint;

    if let Some(card) = rounded_rect_path(1.0, 1.0, w - 2.0, h - 2.0, radius) {
        // Soft outer luminous aura
        let mut glow = Paint::default();
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(w, h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(168, 85, 247, 56)),
                GradientStop::new(0.55, Color::from_rgba8(59, 130, 246, 26)),
                GradientStop::new(1.0, Color::from_rgba8(56, 189, 248, 56)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            glow.shader = grad;
        } else {
            glow.set_color(Color::from_rgba8(120, 100, 255, 42));
        }
        glow.anti_alias = true;
        let gs = Stroke {
            width: 2.6,
            ..Stroke::default()
        };
        pixmap.stroke_path(&card, &glow, &gs, Transform::identity(), None);

        // Adaptive frosted obsidian fill
        let mut fill = Paint::default();
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(w, h),
            vec![
                GradientStop::new(
                    0.0,
                    Color::from_rgba8(tr.saturating_add(16), tg.saturating_add(6), tb.saturating_add(34), ta),
                ),
                GradientStop::new(0.5, Color::from_rgba8(tr, tg, tb, ta.saturating_sub(6))),
                GradientStop::new(
                    1.0,
                    Color::from_rgba8(tr, tg.saturating_add(10), tb.saturating_add(30), ta),
                ),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            fill.shader = grad;
        } else {
            fill.set_color(Color::from_rgba8(tr, tg, tb, ta));
        }
        fill.anti_alias = true;
        pixmap.fill_path(&card, &fill, FillRule::Winding, Transform::identity(), None);

        // Crisp 1.25px purple-to-cyan specular border rim
        let mut border = Paint::default();
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(w, h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(192, 132, 252, 212)),
                GradientStop::new(0.35, Color::from_rgba8(129, 140, 248, 92)),
                GradientStop::new(0.75, Color::from_rgba8(56, 189, 248, 128)),
                GradientStop::new(1.0, Color::from_rgba8(56, 189, 248, 224)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            border.shader = grad;
        } else {
            border.set_color(Color::from_rgba8(255, 255, 255, 68));
        }
        border.anti_alias = true;
        let st = Stroke {
            width: 1.25,
            ..Stroke::default()
        };
        pixmap.stroke_path(&card, &border, &st, Transform::identity(), None);
    }

    // Subtle top caustic highlight line
    let mut top_pb = PathBuilder::new();
    top_pb.move_to(radius + 6.0, 2.0);
    top_pb.line_to(w - radius - 6.0, 2.0);
    if let Some(sheen) = top_pb.finish() {
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(255, 255, 255, 68));
        let st = Stroke {
            width: 1.0,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&sheen, &p, &st, Transform::identity(), None);
    }
}

/// Draw crisp vector outlined cursor glyph tinted with `rgb`.
fn draw_outlined_cursor(pixmap: &mut Pixmap, x: f32, y: f32, scale: f32, rgb: [u8; 3], filled: bool) {
    let Some(ptr) = build_pointer_path(scale) else {
        return;
    };
    let xf = Transform::from_translate(x, y);
    if filled {
        let mut fill = Paint::default();
        fill.set_color(Color::from_rgba8(rgb[0], rgb[1], rgb[2], 64));
        fill.anti_alias = true;
        pixmap.fill_path(&ptr, &fill, FillRule::Winding, xf, None);
    }
    let mut stroke_p = Paint::default();
    stroke_p.set_color(Color::from_rgba8(rgb[0], rgb[1], rgb[2], 248));
    stroke_p.anti_alias = true;
    let st = Stroke {
        width: 1.45,
        line_join: LineJoin::Round,
        line_cap: LineCap::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&ptr, &stroke_p, &st, xf, None);
}

/// Draw chain-link icon for `Connect Antigravity` row (`image_2.png`).
fn draw_link_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, col: Color) {
    let mut p = Paint::default();
    p.set_color(col);
    p.anti_alias = true;
    let st = Stroke {
        width: 1.6,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    let xf = Transform::from_rotate_at(-42.0, cx, cy);
    if let Some(a) = rounded_rect_path(cx - 8.5, cy - 3.6, 9.5, 7.2, 3.6) {
        pixmap.stroke_path(&a, &p, &st, xf, None);
    }
    if let Some(b) = rounded_rect_path(cx - 1.0, cy - 3.6, 9.5, 7.2, 3.6) {
        pixmap.stroke_path(&b, &p, &st, xf, None);
    }
}

/// Draw download tray icon for `Install FL Bridge` row (`image_2.png`).
fn draw_download_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, col: Color) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - 7.0);
    pb.line_to(cx, cy + 2.5);
    pb.move_to(cx - 4.2, cy - 1.5);
    pb.line_to(cx, cy + 3.0);
    pb.line_to(cx + 4.2, cy - 1.5);
    pb.move_to(cx - 7.2, cy + 3.2);
    pb.line_to(cx - 7.2, cy + 6.6);
    pb.line_to(cx + 7.2, cy + 6.6);
    pb.line_to(cx + 7.2, cy + 3.2);
    if let Some(path) = pb.finish() {
        let mut p = Paint::default();
        p.set_color(col);
        p.anti_alias = true;
        let st = Stroke {
            width: 1.6,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &p, &st, Transform::identity(), None);
    }
}

/// Draw left (`<`) or down (`⌄`) chevron icon.
fn draw_chevron_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, left: bool, col: Color) {
    let mut pb = PathBuilder::new();
    if left {
        pb.move_to(cx + 3.0, cy - 5.2);
        pb.line_to(cx - 2.6, cy);
        pb.line_to(cx + 3.0, cy + 5.2);
    } else {
        pb.move_to(cx - 5.0, cy - 2.2);
        pb.line_to(cx, cy + 2.8);
        pb.line_to(cx + 5.0, cy - 2.2);
    }
    if let Some(path) = pb.finish() {
        let mut p = Paint::default();
        p.set_color(col);
        p.anti_alias = true;
        let st = Stroke {
            width: 1.75,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &p, &st, Transform::identity(), None);
    }
}

/// Draw crisp vector brand icons inside the Left Quick Tasks Drawer (`image_4.png`).
fn draw_quick_task_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, icon: &str) {
    match icon {
        "youtube" => {
            if let Some(pill) = rounded_rect_path(cx - 12.0, cy - 8.5, 24.0, 17.0, 5.2) {
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(244, 63, 94, 240));
                p.anti_alias = true;
                let st = Stroke {
                    width: 1.7,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&pill, &p, &st, Transform::identity(), None);
            }
            let mut tri = PathBuilder::new();
            tri.move_to(cx - 2.8, cy - 4.0);
            tri.line_to(cx + 4.4, cy);
            tri.line_to(cx - 2.8, cy + 4.0);
            tri.close();
            if let Some(path) = tri.finish() {
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(255, 224, 232, 246));
                p.anti_alias = true;
                let st = Stroke {
                    width: 1.4,
                    line_join: LineJoin::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&path, &p, &st, Transform::identity(), None);
            }
        }
        "chrome" => {
            // Luminous multicolor ring matching image_4.png Chrome glyph
            stroke_circle(pixmap, cx, cy, 11.2, 2.5, Color::from_rgba8(56, 189, 248, 225));
            let mut arc_r = PathBuilder::new();
            arc_r.move_to(cx - 9.2, cy - 5.8);
            arc_r.quad_to(cx, cy - 13.8, cx + 9.2, cy - 5.8);
            if let Some(p) = arc_r.finish() {
                let mut paint = Paint::default();
                paint.set_color(Color::from_rgba8(244, 63, 94, 245));
                paint.anti_alias = true;
                let st = Stroke {
                    width: 2.8,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&p, &paint, &st, Transform::identity(), None);
            }
            let mut arc_y = PathBuilder::new();
            arc_y.move_to(cx + 10.6, cy - 2.5);
            arc_y.quad_to(cx + 12.2, cy + 7.5, cx + 2.0, cy + 11.0);
            if let Some(p) = arc_y.finish() {
                let mut paint = Paint::default();
                paint.set_color(Color::from_rgba8(251, 191, 36, 245));
                paint.anti_alias = true;
                let st = Stroke {
                    width: 2.8,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&p, &paint, &st, Transform::identity(), None);
            }
            let mut arc_g = PathBuilder::new();
            arc_g.move_to(cx - 1.5, cy + 11.0);
            arc_g.quad_to(cx - 12.2, cy + 8.0, cx - 10.2, cy - 3.5);
            if let Some(p) = arc_g.finish() {
                let mut paint = Paint::default();
                paint.set_color(Color::from_rgba8(52, 211, 153, 245));
                paint.anti_alias = true;
                let st = Stroke {
                    width: 2.8,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&p, &paint, &st, Transform::identity(), None);
            }
            stroke_circle(pixmap, cx, cy, 4.8, 1.8, Color::from_rgba8(96, 165, 250, 248));
        }
        "github" => {
            // Crisp glowing Octocat-style circular silhouette outline matching image_4.png
            stroke_circle(pixmap, cx, cy, 11.0, 1.7, Color::from_rgba8(244, 247, 255, 238));
            let mut ears = PathBuilder::new();
            ears.move_to(cx - 5.5, cy + 8.5);
            ears.line_to(cx - 5.5, cy + 3.0);
            ears.quad_to(cx - 7.8, cy + 0.5, cx - 6.6, cy - 3.0);
            ears.line_to(cx - 7.2, cy - 6.8);
            ears.line_to(cx - 3.2, cy - 4.8);
            ears.quad_to(cx, cy - 5.5, cx + 3.2, cy - 4.8);
            ears.line_to(cx + 7.2, cy - 6.8);
            ears.line_to(cx + 6.6, cy - 3.0);
            ears.quad_to(cx + 7.8, cy + 0.5, cx + 5.5, cy + 3.0);
            ears.line_to(cx + 5.5, cy + 8.5);
            if let Some(p) = ears.finish() {
                let mut paint = Paint::default();
                paint.set_color(Color::from_rgba8(244, 247, 255, 242));
                paint.anti_alias = true;
                let st = Stroke {
                    width: 1.45,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&p, &paint, &st, Transform::identity(), None);
            }
        }
        _ => {
            // Custom task glass rounded square badge with sparkle
            if let Some(sq) = rounded_rect_path(cx - 10.0, cy - 10.0, 20.0, 20.0, 6.0) {
                let mut f = Paint::default();
                f.set_color(Color::from_rgba8(168, 85, 247, 46));
                f.anti_alias = true;
                pixmap.fill_path(&sq, &f, FillRule::Winding, Transform::identity(), None);
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(192, 132, 252, 224));
                p.anti_alias = true;
                let st = Stroke {
                    width: 1.35,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&sq, &p, &st, Transform::identity(), None);
            }
            fill_circle(pixmap, cx, cy, 3.0, Color::from_rgba8(56, 189, 248, 240));
        }
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust tiny-skia Renderers (Dock Capsule, Main Popover, Left Drawer)
// ---------------------------------------------------------------------------

/// Render Aether's signature right-side Obsidian Liquid Glass capsule (`50 × 252`).
pub fn render_dock_frame(
    pixmap: &mut Pixmap,
    frame: &OverlayFrame,
    mcp_connected: Option<bool>,
) {
    pixmap.fill(Color::TRANSPARENT);

    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let radius = (w * 0.5).min(25.0);

    // 1. Frosted obsidian glass capsule body with subtle purple-cyan specular rim
    if let Some(capsule) = rounded_rect_path(0.5, 0.5, w - 1.0, h - 1.0, radius) {
        let mut fill = Paint::default();
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(0.0, h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(24, 24, 44, 218)),
                GradientStop::new(0.35, Color::from_rgba8(14, 16, 26, 210)),
                GradientStop::new(1.0, Color::from_rgba8(12, 14, 24, 218)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            fill.shader = grad;
        } else {
            fill.set_color(Color::from_rgba8(14, 16, 24, 212));
        }
        fill.anti_alias = true;
        pixmap.fill_path(&capsule, &fill, FillRule::Winding, Transform::identity(), None);

        let mut border = Paint::default();
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(w, h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(192, 132, 252, 128)),
                GradientStop::new(0.35, Color::from_rgba8(255, 255, 255, 58)),
                GradientStop::new(0.85, Color::from_rgba8(56, 189, 248, 92)),
                GradientStop::new(1.0, Color::from_rgba8(56, 189, 248, 138)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            border.shader = grad;
        } else {
            border.set_color(Color::from_rgba8(255, 255, 255, 54));
        }
        border.anti_alias = true;
        let stroke = Stroke {
            width: 1.1,
            ..Stroke::default()
        };
        pixmap.stroke_path(&capsule, &border, &stroke, Transform::identity(), None);
    }

    // 2. Subtle top caustic arc
    if w >= 24.0 {
        let mut pb = PathBuilder::new();
        pb.move_to(w * 0.28, 3.0);
        pb.quad_to(w * 0.5, 1.2, w * 0.72, 3.0);
        if let Some(caustic) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(255, 255, 255, 86));
            paint.anti_alias = true;
            let st = Stroke {
                width: 1.1,
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(&caustic, &paint, &st, Transform::identity(), None);
        }
    }

    // 3. Six resting / active cursor slots
    let cx = w * 0.5;
    for slot in 0..MAX_CURSORS {
        let cy = DOCK_FIRST_SLOT_Y + (slot as f32) * DOCK_SLOT_SPACING;
        let cursor_opt = frame.cursors.iter().find(|c| c.slot == slot);
        render_dock_slot(pixmap, cx, cy, slot, cursor_opt);
    }

    // 4. Delicate divider + live readiness dot at bottom
    let div_y = DOCK_FIRST_SLOT_Y + ((MAX_CURSORS - 1) as f32) * DOCK_SLOT_SPACING + 21.0;
    if div_y + 16.0 < h {
        let mut pb = PathBuilder::new();
        pb.move_to(13.0, div_y);
        pb.line_to(w - 13.0, div_y);
        if let Some(line) = pb.finish() {
            let mut p = Paint::default();
            p.set_color(Color::from_rgba8(255, 255, 255, 26));
            let st = Stroke {
                width: 1.0,
                ..Stroke::default()
            };
            pixmap.stroke_path(&line, &p, &st, Transform::identity(), None);
        }

        let dot_y = (div_y + h - 8.0) * 0.5;
        let connected = mcp_connected.unwrap_or(true);
        let dot_rgb = if frame.has_active_motion {
            [0x38, 0xBD, 0xF8, 0xFF]
        } else if connected {
            [0x34, 0xD3, 0x99, 0xFF]
        } else {
            [0x94, 0xA3, 0xB8, 0xFF]
        };
        fill_circle(pixmap, cx, dot_y, 5.2, rgba_alpha(dot_rgb, 0.22));
        fill_circle(pixmap, cx, dot_y, 2.7, rgba_alpha(dot_rgb, 0.94));
    }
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

    fill_circle(pixmap, cx, cy, 13.0, Color::from_rgba8(255, 255, 255, 10));

    if is_docked {
        fill_circle(pixmap, cx, cy, 11.2, rgba_alpha(rgba, 0.16 * breath));
        fill_circle(pixmap, cx, cy, 6.8, rgba_alpha(rgba, 0.20 * breath));
        stroke_circle(
            pixmap,
            cx,
            cy,
            13.0,
            if slot == 0 { 1.35 } else { 0.9 },
            if slot == 0 {
                rgba_alpha(rgba, 0.72)
            } else {
                Color::from_rgba8(255, 255, 255, 22)
            },
        );

        if let Some(pointer) = build_pointer_path(0.56) {
            let xform = Transform::from_translate(cx - 3.4, cy - 5.4);
            let mut fill = Paint::default();
            fill.set_color(rgba_alpha(rgba, 0.88 * breath));
            fill.anti_alias = true;
            pixmap.fill_path(&pointer, &fill, FillRule::Winding, xform, None);

            let mut rim = Paint::default();
            rim.set_color(Color::from_rgba8(255, 255, 255, (226.0 * breath) as u8));
            rim.anti_alias = true;
            let st = Stroke {
                width: 1.0,
                line_join: LineJoin::Round,
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(&pointer, &rim, &st, xform, None);
        }

        if let Some(p) = shimmer {
            let t = p.clamp(0.0, 1.0);
            let fade = (1.0 - t).powf(1.4);
            let ring_r = 7.5 + 8.5 * t;
            fill_circle(pixmap, cx, cy, 12.5, rgba_alpha(rgba, 0.28 * fade));
            stroke_circle(
                pixmap,
                cx,
                cy,
                ring_r,
                1.8 * (1.0 - 0.5 * t),
                Color::from_rgba8(255, 255, 255, (230.0 * fade) as u8),
            );
        }
    } else {
        stroke_circle(pixmap, cx, cy, 8.2, 1.35, rgba_alpha(rgba, 0.56));
        stroke_circle(pixmap, cx, cy, 13.0, 0.85, rgba_alpha(rgba, 0.22));
        fill_circle(pixmap, cx, cy, 2.0, rgba_alpha(rgba, 0.44));
    }
}

/// Render the v4.0 Main Liquid Glass Popover (`344 × 276`) matching `image_2.png` EXACTLY!
pub fn render_popover_frame(pixmap: &mut Pixmap, state: &PopoverState) {
    pixmap.fill(Color::TRANSPARENT);
    let w = pixmap.width() as f32;

    // 1. Adaptive purple-to-cyan frosted glass card body
    draw_adaptive_glass_card(pixmap, 18.0, state.adaptive_tint);

    // 2. Header: glowing cyan vector cursor logo + "Aether" + "● Antigravity Ready" pill
    fill_circle(pixmap, 30.0, 30.0, 13.0, Color::from_rgba8(56, 189, 248, 36));
    draw_outlined_cursor(pixmap, 22.0, 18.0, 1.18, [0x38, 0xBD, 0xF8], true);

    draw_text(
        pixmap,
        50.0,
        21.0,
        "Aether",
        1.42,
        Color::from_rgba8(246, 249, 255, 250),
    );

    // Status pill
    let pill_scale = 0.84_f32;
    let pill_label = truncate_with_ellipsis(&state.status_pill_text, 130.0, pill_scale);
    let (tw, th) = measure_text(&pill_label, pill_scale);
    let pill_w = tw + 26.0;
    let pill_h = 24.0_f32;
    let pill_x = w - 18.0 - pill_w;
    let pill_y = 17.0_f32;

    let status_rgb = if state.antigravity_connected {
        [0x34, 0xD3, 0x99, 0xFF]
    } else {
        [0xFB, 0xBF, 0x24, 0xFF]
    };
    if let Some(pill) = rounded_rect_path(pill_x, pill_y, pill_w, pill_h, pill_h * 0.5) {
        let mut pf = Paint::default();
        pf.set_color(rgba_alpha(status_rgb, 0.14));
        pf.anti_alias = true;
        pixmap.fill_path(&pill, &pf, FillRule::Winding, Transform::identity(), None);

        let mut pr = Paint::default();
        pr.set_color(rgba_alpha(status_rgb, 0.42));
        pr.anti_alias = true;
        let st = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&pill, &pr, &st, Transform::identity(), None);
    }
    fill_circle(pixmap, pill_x + 10.0, pill_y + pill_h * 0.5, 3.0, rgba_alpha(status_rgb, 0.96));
    draw_text(
        pixmap,
        pill_x + 18.0,
        pill_y + (pill_h - th) * 0.5 + 0.5,
        &pill_label,
        pill_scale,
        Color::from_rgba8(226, 248, 240, 242),
    );

    // 3. Clean 3-row action pills (Connect Antigravity, Install FL Bridge, More)
    let btns = popover_button_rects();
    for btn in &btns[0..3] {
        let hovered = state.hovered_button == Some(btn.action)
            || (btn.action == PopoverAction::ToggleMore && state.drawer_open);
        let Some(rect_path) = rounded_rect_path(btn.x, btn.y, btn.w, btn.h, btn.h * 0.5) else {
            continue;
        };

        let (bg, rim, text_col) = if hovered {
            (
                Color::from_rgba8(255, 255, 255, 34),
                Color::from_rgba8(192, 198, 255, 132),
                Color::from_rgba8(255, 255, 255, 252),
            )
        } else {
            (
                Color::from_rgba8(32, 38, 72, 108),
                Color::from_rgba8(168, 178, 255, 68),
                Color::from_rgba8(236, 241, 252, 242),
            )
        };

        let mut bf = Paint::default();
        bf.set_color(bg);
        bf.anti_alias = true;
        pixmap.fill_path(&rect_path, &bf, FillRule::Winding, Transform::identity(), None);

        let mut br = Paint::default();
        br.set_color(rim);
        br.anti_alias = true;
        let st = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&rect_path, &br, &st, Transform::identity(), None);

        let cy = btn.y + btn.h * 0.5;
        let icon_col = Color::from_rgba8(236, 241, 255, 238);
        match btn.action {
            PopoverAction::ConnectAntigravity => {
                draw_link_icon(pixmap, btn.x + 28.0, cy, icon_col);
                // Hairline divider matching image_2.png
                let mut dv = PathBuilder::new();
                dv.move_to(btn.x + 56.0, btn.y + 9.0);
                dv.line_to(btn.x + 56.0, btn.y + btn.h - 9.0);
                if let Some(line) = dv.finish() {
                    let mut p = Paint::default();
                    p.set_color(Color::from_rgba8(255, 255, 255, 42));
                    let st = Stroke { width: 1.0, ..Stroke::default() };
                    pixmap.stroke_path(&line, &p, &st, Transform::identity(), None);
                }
                draw_text(
                    pixmap,
                    btn.x + 76.0,
                    cy - 6.0,
                    btn.label,
                    1.08,
                    text_col,
                );
            }
            PopoverAction::InstallFlBridge => {
                draw_download_icon(pixmap, btn.x + 28.0, cy, icon_col);
                let mut dv = PathBuilder::new();
                dv.move_to(btn.x + 56.0, btn.y + 9.0);
                dv.line_to(btn.x + 56.0, btn.y + btn.h - 9.0);
                if let Some(line) = dv.finish() {
                    let mut p = Paint::default();
                    p.set_color(Color::from_rgba8(255, 255, 255, 42));
                    let st = Stroke { width: 1.0, ..Stroke::default() };
                    pixmap.stroke_path(&line, &p, &st, Transform::identity(), None);
                }
                draw_text(
                    pixmap,
                    btn.x + 76.0,
                    cy - 6.0,
                    btn.label,
                    1.08,
                    text_col,
                );
            }
            PopoverAction::ToggleMore => {
                if state.drawer_open {
                    // `< More` matching image_3.png & image_4.png!
                    draw_chevron_icon(pixmap, btn.x + 24.0, cy, true, icon_col);
                } else {
                    // `... More` matching image_2.png!
                    for dx in [-6.0, 0.0, 6.0] {
                        fill_circle(pixmap, btn.x + 24.0 + dx, cy, 1.9, icon_col);
                    }
                    draw_chevron_icon(pixmap, btn.x + btn.w - 22.0, cy, false, icon_col);
                }
                draw_text(
                    pixmap,
                    btn.x + 48.0,
                    cy - 6.0,
                    btn.label,
                    1.06,
                    text_col,
                );
            }
            PopoverAction::SelectMode(_) => {}
        }
    }

    // 4. Bottom 3-mode segmented glass tray (`Skydive | Burst | Team`) matching image_2.png
    let tray_x = btns[3].x;
    let tray_y = btns[3].y;
    let tray_w = btns[3].w * 3.0;
    let tray_h = btns[3].h;

    if let Some(tray) = rounded_rect_path(tray_x, tray_y, tray_w, tray_h, 16.0) {
        let mut tf = Paint::default();
        tf.set_color(Color::from_rgba8(20, 24, 52, 134));
        tf.anti_alias = true;
        pixmap.fill_path(&tray, &tf, FillRule::Winding, Transform::identity(), None);

        let mut tr = Paint::default();
        tr.set_color(Color::from_rgba8(148, 172, 255, 76));
        tr.anti_alias = true;
        let st = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&tray, &tr, &st, Transform::identity(), None);
    }

    // Vertical separators between the 3 mode segments
    for i in 1..3 {
        let sx = tray_x + (i as f32) * (tray_w / 3.0);
        let mut sep = PathBuilder::new();
        sep.move_to(sx, tray_y + 12.0);
        sep.line_to(sx, tray_y + tray_h - 12.0);
        if let Some(line) = sep.finish() {
            let mut p = Paint::default();
            p.set_color(Color::from_rgba8(255, 255, 255, 34));
            let st = Stroke {
                width: 1.0,
                ..Stroke::default()
            };
            pixmap.stroke_path(&line, &p, &st, Transform::identity(), None);
        }
    }

    for btn in &btns[3..6] {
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
            OperatingMode::Team => [0xFBBF24_u32.to_be_bytes()[1], 0xBF, 0x24],
        };

        if active {
            // Luminous bottom active rim glow matching image_2.png Skydive segment!
            if let Some(seg_hl) = rounded_rect_path(btn.x + 2.0, btn.y + 2.0, btn.w - 4.0, tray_h - 4.0, 14.0) {
                let mut hf = Paint::default();
                hf.set_color(Color::from_rgba8(active_rgb[0], active_rgb[1], active_rgb[2], 32));
                hf.anti_alias = true;
                pixmap.fill_path(&seg_hl, &hf, FillRule::Winding, Transform::identity(), None);
            }
            let mut glow_line = PathBuilder::new();
            glow_line.move_to(btn.x + 12.0, btn.y + tray_h - 1.5);
            glow_line.line_to(btn.x + btn.w - 12.0, btn.y + tray_h - 1.5);
            if let Some(line) = glow_line.finish() {
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(active_rgb[0], active_rgb[1], active_rgb[2], 230));
                p.anti_alias = true;
                let st = Stroke {
                    width: 2.2,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&line, &p, &st, Transform::identity(), None);
            }
            fill_circle(
                pixmap,
                seg_cx,
                btn.y + tray_h - 1.0,
                10.0,
                Color::from_rgba8(active_rgb[0], active_rgb[1], active_rgb[2], 42),
            );
        } else if hovered {
            if let Some(seg_hl) = rounded_rect_path(btn.x + 2.0, btn.y + 2.0, btn.w - 4.0, tray_h - 4.0, 14.0) {
                let mut hf = Paint::default();
                hf.set_color(Color::from_rgba8(255, 255, 255, 18));
                hf.anti_alias = true;
                pixmap.fill_path(&seg_hl, &hf, FillRule::Winding, Transform::identity(), None);
            }
        }

        // Crisp vector mode icon cluster matching image_2.png
        match mode {
            OperatingMode::Skydive => {
                draw_outlined_cursor(pixmap, seg_cx - 6.0, icon_cy - 10.0, 1.02, [0x38, 0xBD, 0xF8], active);
            }
            OperatingMode::Burst => {
                let v = [0xA7, 0x8B, 0xFA];
                draw_outlined_cursor(pixmap, seg_cx - 18.0, icon_cy - 5.0, 0.52, v, false);
                draw_outlined_cursor(pixmap, seg_cx - 7.0, icon_cy - 10.0, 0.56, v, false);
                draw_outlined_cursor(pixmap, seg_cx + 5.0, icon_cy - 8.0, 0.54, v, false);
                draw_outlined_cursor(pixmap, seg_cx + 15.0, icon_cy - 2.0, 0.50, v, false);
                draw_outlined_cursor(pixmap, seg_cx - 2.0, icon_cy - 1.0, 0.54, v, active);
            }
            OperatingMode::Team => {
                // Paired cyan + amber teams matching image_3.png / image_2.png!
                let cyan = [0x38, 0xBD, 0xF8];
                let amber = [0xFB, 0xBF, 0x24];
                draw_outlined_cursor(pixmap, seg_cx - 20.0, icon_cy - 6.0, 0.58, cyan, active);
                draw_outlined_cursor(pixmap, seg_cx - 10.0, icon_cy - 6.0, 0.58, cyan, active);
                draw_outlined_cursor(pixmap, seg_cx + 4.0, icon_cy - 6.0, 0.58, amber, active);
                draw_outlined_cursor(pixmap, seg_cx + 14.0, icon_cy - 6.0, 0.58, amber, active);
            }
        }

        draw_text_centered(
            pixmap,
            seg_cx,
            btn.y + 49.0,
            btn.label,
            0.94,
            if active {
                Color::from_rgba8(248, 250, 255, 252)
            } else {
                Color::from_rgba8(204, 214, 232, 224)
            },
        );
    }
}

/// Render the Left Quick Tasks Drawer (`188 × 276`) matching `image_3.png` & `image_4.png`!
pub fn render_drawer_frame(pixmap: &mut Pixmap, state: &DrawerState) {
    pixmap.fill(Color::TRANSPARENT);
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;

    draw_adaptive_glass_card(pixmap, 18.0, state.adaptive_tint);

    // Top-right close '×' button matching image_3.png & image_4.png
    let mut x_pb = PathBuilder::new();
    x_pb.move_to(w - 22.0, 14.0);
    x_pb.line_to(w - 14.0, 22.0);
    x_pb.move_to(w - 14.0, 14.0);
    x_pb.line_to(w - 22.0, 22.0);
    if let Some(xp) = x_pb.finish() {
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(236, 241, 252, 232));
        p.anti_alias = true;
        let st = Stroke {
            width: 1.65,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&xp, &p, &st, Transform::identity(), None);
    }

    if state.adding_custom {
        draw_text(
            pixmap,
            16.0,
            16.0,
            "New Custom Task",
            0.96,
            Color::from_rgba8(240, 245, 255, 246),
        );

        let title_border = if state.active_field == DrawerAddField::Title {
            Color::from_rgba8(56, 189, 248, 220)
        } else {
            Color::from_rgba8(255, 255, 255, 54)
        };
        draw_text(pixmap, 16.0, 42.0, "Title", 0.80, Color::from_rgba8(180, 194, 218, 220));
        if let Some(r) = rounded_rect_path(14.0, 56.0, w - 28.0, 32.0, 9.0) {
            let mut f = Paint::default();
            f.set_color(Color::from_rgba8(10, 14, 28, 175));
            f.anti_alias = true;
            pixmap.fill_path(&r, &f, FillRule::Winding, Transform::identity(), None);
            let mut p = Paint::default();
            p.set_color(title_border);
            p.anti_alias = true;
            pixmap.stroke_path(&r, &p, &Stroke { width: 1.1, ..Stroke::default() }, Transform::identity(), None);
        }
        let t_disp = if state.new_title.is_empty() { "e.g. Docs RS" } else { state.new_title.as_str() };
        draw_text(
            pixmap,
            22.0,
            66.0,
            &truncate_with_ellipsis(t_disp, w - 44.0, 0.88),
            0.88,
            if state.new_title.is_empty() {
                Color::from_rgba8(140, 154, 180, 165)
            } else {
                Color::from_rgba8(245, 248, 255, 248)
            },
        );

        let url_border = if state.active_field == DrawerAddField::Target {
            Color::from_rgba8(56, 189, 248, 220)
        } else {
            Color::from_rgba8(255, 255, 255, 54)
        };
        draw_text(pixmap, 16.0, 94.0, "URL or Prompt", 0.80, Color::from_rgba8(180, 194, 218, 220));
        if let Some(r) = rounded_rect_path(14.0, 108.0, w - 28.0, 32.0, 9.0) {
            let mut f = Paint::default();
            f.set_color(Color::from_rgba8(10, 14, 28, 175));
            f.anti_alias = true;
            pixmap.fill_path(&r, &f, FillRule::Winding, Transform::identity(), None);
            let mut p = Paint::default();
            p.set_color(url_border);
            p.anti_alias = true;
            pixmap.stroke_path(&r, &p, &Stroke { width: 1.1, ..Stroke::default() }, Transform::identity(), None);
        }
        let u_disp = if state.new_target.is_empty() { "https://..." } else { state.new_target.as_str() };
        draw_text(
            pixmap,
            22.0,
            118.0,
            &truncate_with_ellipsis(u_disp, w - 44.0, 0.84),
            0.84,
            if state.new_target.is_empty() {
                Color::from_rgba8(140, 154, 180, 165)
            } else {
                Color::from_rgba8(245, 248, 255, 248)
            },
        );

        // Save / Cancel pills
        if let Some(save_r) = rounded_rect_path(14.0, h - 50.0, w * 0.5 - 18.0, 32.0, 10.0) {
            let mut f = Paint::default();
            f.set_color(Color::from_rgba8(56, 189, 248, 170));
            f.anti_alias = true;
            pixmap.fill_path(&save_r, &f, FillRule::Winding, Transform::identity(), None);
            draw_text_centered(pixmap, 14.0 + (w * 0.5 - 18.0) * 0.5, h - 34.0, "Save", 0.92, Color::WHITE);
        }
        if let Some(cancel_r) = rounded_rect_path(w * 0.5 + 4.0, h - 50.0, w * 0.5 - 18.0, 32.0, 10.0) {
            let mut f = Paint::default();
            f.set_color(Color::from_rgba8(255, 255, 255, 24));
            f.anti_alias = true;
            pixmap.fill_path(&cancel_r, &f, FillRule::Winding, Transform::identity(), None);
            draw_text_centered(pixmap, w * 0.5 + 4.0 + (w * 0.5 - 18.0) * 0.5, h - 34.0, "Cancel", 0.92, Color::from_rgba8(226, 232, 244, 240));
        }
        return;
    }

    // Populated Quick Tasks list (YouTube, Chrome, GitHub + custom_tasks)
    let start_y = 36.0_f32;
    let row_h = 46.0_f32;
    for (idx, task) in state.tasks.iter().take(4).enumerate() {
        let ry = start_y + (idx as f32) * row_h;
        let hovered = state.hovered_task_id.as_deref() == Some(task.id.as_str());
        if hovered {
            if let Some(hl) = rounded_rect_path(8.0, ry + 2.0, w - 16.0, row_h - 4.0, 10.0) {
                let mut f = Paint::default();
                f.set_color(Color::from_rgba8(255, 255, 255, 20));
                f.anti_alias = true;
                pixmap.fill_path(&hl, &f, FillRule::Winding, Transform::identity(), None);
            }
        }

        draw_quick_task_icon(pixmap, 30.0, ry + row_h * 0.5, &task.icon);

        let title_clipped = truncate_with_ellipsis(&task.title, w - 76.0, 0.94);
        draw_text(
            pixmap,
            52.0,
            ry + 11.0,
            &title_clipped,
            0.94,
            Color::from_rgba8(246, 249, 255, 248),
        );
        let sub_clipped = truncate_with_ellipsis(&task.subtitle, w - 76.0, 0.72);
        draw_text(
            pixmap,
            52.0,
            ry + 27.0,
            &sub_clipped,
            0.72,
            Color::from_rgba8(186, 198, 222, 204),
        );

        // Tiny '×' delete button on user-created custom tasks
        if !task.builtin {
            let rx = w - 22.0;
            let cy = ry + row_h * 0.5;
            let mut del = PathBuilder::new();
            del.move_to(rx - 3.5, cy - 3.5);
            del.line_to(rx + 3.5, cy + 3.5);
            del.move_to(rx + 3.5, cy - 3.5);
            del.line_to(rx - 3.5, cy + 3.5);
            if let Some(dp) = del.finish() {
                let mut p = Paint::default();
                p.set_color(Color::from_rgba8(251, 113, 133, 210));
                p.anti_alias = true;
                pixmap.stroke_path(&dp, &p, &Stroke { width: 1.35, line_cap: LineCap::Round, ..Stroke::default() }, Transform::identity(), None);
            }
        }

        // Crisp subtle row divider matching image_4.png
        let mut div = PathBuilder::new();
        div.move_to(14.0, ry + row_h);
        div.line_to(w - 14.0, ry + row_h);
        if let Some(line) = div.finish() {
            let mut p = Paint::default();
            p.set_color(Color::from_rgba8(255, 255, 255, 26));
            pixmap.stroke_path(&line, &p, &Stroke { width: 1.0, ..Stroke::default() }, Transform::identity(), None);
        }
    }

    // Bottom "+ Add Custom Task" button matching image_4.png
    let add_y = h - 46.0;
    if let Some(plus_box) = rounded_rect_path(16.0, add_y, 28.0, 28.0, 8.0) {
        let mut f = Paint::default();
        f.set_color(Color::from_rgba8(255, 255, 255, 16));
        f.anti_alias = true;
        pixmap.fill_path(&plus_box, &f, FillRule::Winding, Transform::identity(), None);
        let mut r = Paint::default();
        r.set_color(Color::from_rgba8(255, 255, 255, 76));
        r.anti_alias = true;
        pixmap.stroke_path(&plus_box, &r, &Stroke { width: 1.0, ..Stroke::default() }, Transform::identity(), None);
    }
    let mut plus = PathBuilder::new();
    plus.move_to(30.0, add_y + 8.0);
    plus.line_to(30.0, add_y + 20.0);
    plus.move_to(24.0, add_y + 14.0);
    plus.line_to(36.0, add_y + 14.0);
    if let Some(pp) = plus.finish() {
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(244, 247, 255, 244));
        p.anti_alias = true;
        pixmap.stroke_path(&pp, &p, &Stroke { width: 1.7, line_cap: LineCap::Round, ..Stroke::default() }, Transform::identity(), None);
    }
    draw_text(
        pixmap,
        54.0,
        add_y + 2.0,
        "Add Custom",
        0.88,
        Color::from_rgba8(236, 241, 252, 238),
    );
    draw_text(
        pixmap,
        54.0,
        add_y + 16.0,
        "Task",
        0.88,
        Color::from_rgba8(236, 241, 252, 238),
    );
}

// ---------------------------------------------------------------------------
// Cross-Platform RightCursorDock Controller
// ---------------------------------------------------------------------------

/// High-level right-side Liquid Glass dock + v4.0 Popover + Left Quick Tasks Drawer holder.
pub struct RightCursorDock {
    geometry: DockGeometry,
    dock_pixmap: Pixmap,
    popover_pixmap: Pixmap,
    drawer_pixmap: Pixmap,
    popover_state: PopoverState,
    drawer_state: DrawerState,
    popover_visible: bool,
    drawer_visible: bool,
    dock_visible: bool,
}

impl RightCursorDock {
    /// Construct a `RightCursorDock` pinned to the right edge of `(work_left, work_top, work_w, work_h)`.
    pub fn new(work_left: i32, work_top: i32, work_w: i32, work_h: i32) -> Self {
        let geometry = compute_dock_geometry(work_left, work_top, work_w, work_h);
        Self {
            geometry,
            dock_pixmap: Pixmap::new(DOCK_WIDTH, DOCK_HEIGHT).expect("valid dock pixmap"),
            popover_pixmap: Pixmap::new(POPOVER_WIDTH, POPOVER_HEIGHT).expect("valid popover pixmap"),
            drawer_pixmap: Pixmap::new(DRAWER_WIDTH, DRAWER_HEIGHT).expect("valid drawer pixmap"),
            popover_state: PopoverState::default(),
            drawer_state: DrawerState::default(),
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

    pub fn render_dock(&mut self, frame: &OverlayFrame) -> &[u8] {
        render_dock_frame(
            &mut self.dock_pixmap,
            frame,
            Some(self.popover_state.antigravity_connected),
        );
        self.dock_pixmap.data()
    }

    pub fn render_popover(&mut self) -> &[u8] {
        render_popover_frame(&mut self.popover_pixmap, &self.popover_state);
        self.popover_pixmap.data()
    }

    pub fn render_drawer(&mut self) -> &[u8] {
        render_drawer_frame(&mut self.drawer_pixmap, &self.drawer_state);
        self.drawer_pixmap.data()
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
        if visible {
            self.popover_state.refresh_connection_status();
        } else {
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

/// Callback type invoked whenever the user interacts with a v4.0 UI surface.
pub type UiCommandCallback = Arc<dyn Fn(UiCommand) + Send + Sync + 'static>;

// ---------------------------------------------------------------------------
// Native Windows 11 DWM Acrylic Dock + Popover + Drawer + Prompt Bar + Tray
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
    use windows::Win32::Foundation::{
        BOOL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW,
        DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateBitmap, DeleteObject, EndPaint, InvalidateRect, UpdateWindow,
        PAINTSTRUCT, SRCCOPY,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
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
        PostQuitMessage, RegisterClassExW, SetForegroundWindow,
        SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        SystemParametersInfoW, TrackPopupMenu, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
        GWLP_USERDATA, HICON, HMENU, HWND_TOPMOST, ICONINFO, IDC_ARROW, IDC_HAND,
        IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA,
        SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_CHAR, WM_CONTEXTMENU,
        WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_PAINT, WM_RBUTTONUP, WM_SETFOCUS, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    use super::{
        hit_test_drawer, hit_test_popover_button, DrawerAction, DrawerAddField, PopoverAction,
        RightCursorDock, UiCommand, UiCommandCallback, DOCK_HEIGHT, DOCK_WIDTH, DRAWER_HEIGHT,
        DRAWER_WIDTH, POPOVER_HEIGHT, POPOVER_WIDTH,
    };
    use crate::config::ConfigStore;
    use crate::physics::{OverlayFrame, SharedPhysics};
    use crate::platform::hooks::KillSwitch;
    use crate::platform::overlay::{
        build_pointer_path, copy_rgba_to_bgra, rounded_rect_path, LayeredSurface,
        MultiCursorOverlay,
    };
    use crate::platform::prompt_bar::{
        clamp_prompt_bar_pos, hit_test_prompt_bar, render_prompt_bar_frame, PromptBarAction,
        PromptBarState, PROMPT_BAR_HEIGHT, PROMPT_BAR_WIDTH,
    };
    use crate::protocol::{OperatingMode, VoiceState};

    const WM_APP_WAKE: u32 = WM_APP + 1;
    const WM_APP_TOGGLE_POPOVER: u32 = WM_APP + 2;
    const WM_APP_HIDE_OVERLAY: u32 = WM_APP + 3;
    const WM_APP_SET_DOCK_VISIBLE: u32 = WM_APP + 4;
    const WM_APP_SHUTDOWN: u32 = WM_APP + 6;
    const WM_APP_TOGGLE_DRAWER: u32 = WM_APP + 7;
    const WM_APP_TOGGLE_PROMPT_BAR: u32 = WM_APP + 8;
    const WM_APP_SYNC_UI: u32 = WM_APP + 9;
    const WM_APP_TRAY: u32 = WM_APP + 20;

    const TIMER_FAST_120HZ: usize = 1;
    const TIMER_CARET_BLINK: usize = 2;
    const TRAY_UID: u32 = 0xAE74;

    const MENU_TOGGLE_STATUS: u32 = 1001;
    const MENU_TOGGLE_PROMPT_BAR: u32 = 1002;
    const MENU_CONNECT_ANTIGRAVITY: u32 = 1003;
    const MENU_QUIT_AETHER: u32 = 1004;

    fn wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn apply_win11_acrylic_glass(hwnd: HWND) {
        unsafe {
            let dark = BOOL(1);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark as *const BOOL) as *const c_void,
                size_of::<BOOL>() as u32,
            );
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner as *const _) as *const c_void,
                size_of::<i32>() as u32,
            );
            let backdrop = DWMSBT_TRANSIENTWINDOW;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&backdrop as *const _) as *const c_void,
                size_of::<i32>() as u32,
            );
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
    }

    fn create_aether_tray_icon() -> Option<HICON> {
        let size = 32u32;
        let mut pm = Pixmap::new(size, size)?;
        if let Some(bg) = rounded_rect_path(2.0, 2.0, 28.0, 28.0, 8.0) {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(14, 16, 28, 248));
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
                if !color_bmp.is_invalid() { let _ = DeleteObject(color_bmp); }
                if !mask_bmp.is_invalid() { let _ = DeleteObject(mask_bmp); }
                return None;
            }
            let info = ICONINFO { fIcon: BOOL(1), xHotspot: 0, yHotspot: 0, hbmMask: mask_bmp, hbmColor: color_bmp };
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
        prompt_bar_visible: AtomicBool,
        shutdown_requested: AtomicBool,
        dock_hwnd_raw: Mutex<isize>,
        slot_anchors: Mutex<Vec<(f32, f32)>>,
        config: Mutex<Option<ConfigStore>>,
        ui_callback: Mutex<Option<UiCommandCallback>>,
        voice_state: Mutex<VoiceState>,
        mode_visual: Mutex<OperatingMode>,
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
            let cb = self.ui_callback.lock().unwrap_or_else(|e| e.into_inner()).clone();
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
        prompt_bar: PromptBarState,
        prompt_bar_pixmap: Pixmap,
        dock_hwnd: HWND,
        popover_hwnd: HWND,
        drawer_hwnd: HWND,
        prompt_bar_hwnd: HWND,
        dock_surface: LayeredSurface,
        popover_surface: LayeredSurface,
        drawer_surface: LayeredSurface,
        prompt_bar_surface: LayeredSurface,
        work_rect: RECT,
        timer_running: bool,
        last_tick: Instant,
        tray_icon: Option<HICON>,
        tray_added: bool,
        tracking_popover_mouse: bool,
        dragging_prompt_bar: bool,
        prompt_bar_down_pos: Option<(i32, i32)>,
        drag_offset: (i32, i32),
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

        fn sync_shared_state(&mut self) {
            let mode = *self.shared.mode_visual.lock().unwrap_or_else(|e| e.into_inner());
            let voice = self.shared.voice_state.lock().unwrap_or_else(|e| e.into_inner()).clone();
            self.dock.popover_state_mut().active_mode = mode;
            self.prompt_bar.mode = mode;
            self.prompt_bar.voice_state = voice;
            if let Some(cfg) = self.shared.config.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                self.dock.drawer_state_mut().sync_from_config(&cfg);
            }
        }

        fn repaint_dock_with(&mut self, frame: &OverlayFrame) {
            let rgba = self.dock.render_dock(frame);
            copy_rgba_to_bgra(rgba, self.dock_surface.bgra_slice_mut());
            unsafe {
                let _ = InvalidateRect(self.dock_hwnd, None, BOOL(0));
                let _ = UpdateWindow(self.dock_hwnd);
            }
        }

        fn repaint_popover(&mut self) {
            let rgba = self.dock.render_popover();
            copy_rgba_to_bgra(rgba, self.popover_surface.bgra_slice_mut());
            unsafe {
                let _ = InvalidateRect(self.popover_hwnd, None, BOOL(0));
                let _ = UpdateWindow(self.popover_hwnd);
            }
        }

        fn repaint_drawer(&mut self) {
            let rgba = self.dock.render_drawer();
            copy_rgba_to_bgra(rgba, self.drawer_surface.bgra_slice_mut());
            unsafe {
                let _ = InvalidateRect(self.drawer_hwnd, None, BOOL(0));
                let _ = UpdateWindow(self.drawer_hwnd);
            }
        }

        fn repaint_prompt_bar(&mut self) {
            render_prompt_bar_frame(&mut self.prompt_bar_pixmap, &self.prompt_bar);
            copy_rgba_to_bgra(self.prompt_bar_pixmap.data(), self.prompt_bar_surface.bgra_slice_mut());
            unsafe {
                let _ = InvalidateRect(self.prompt_bar_hwnd, None, BOOL(0));
                let _ = UpdateWindow(self.prompt_bar_hwnd);
            }
        }

        fn show_popover(&mut self, visible: bool) {
            self.dock.set_popover_visible(visible);
            self.shared.popover_visible.store(visible, Ordering::SeqCst);
            if visible {
                self.sync_shared_state();
                self.repaint_popover();
                let (px, py, pw, ph) = self.dock.geometry().popover_rect(self.work_rect.top, self.work_rect.bottom);
                unsafe {
                    let _ = SetWindowPos(self.popover_hwnd, HWND_TOPMOST, px, py, pw as i32, ph as i32, SWP_SHOWWINDOW);
                    let _ = ShowWindow(self.popover_hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(self.popover_hwnd);
                }
            } else {
                self.show_drawer(false);
                self.dock.popover_state_mut().hovered_button = None;
                unsafe { let _ = ShowWindow(self.popover_hwnd, SW_HIDE); }
            }
        }

        fn show_drawer(&mut self, visible: bool) {
            self.dock.set_drawer_visible(visible);
            self.shared.drawer_visible.store(visible, Ordering::SeqCst);
            if visible {
                self.sync_shared_state();
                self.repaint_drawer();
                self.repaint_popover();
                let (dx, dy, dw, dh) = self.dock.geometry().drawer_rect(self.work_rect.top, self.work_rect.bottom);
                unsafe {
                    let _ = SetWindowPos(self.drawer_hwnd, HWND_TOPMOST, dx, dy, dw as i32, dh as i32, SWP_SHOWWINDOW);
                    let _ = ShowWindow(self.drawer_hwnd, SW_SHOW);
                }
            } else {
                self.dock.drawer_state_mut().adding_custom = false;
                self.repaint_popover();
                unsafe { let _ = ShowWindow(self.drawer_hwnd, SW_HIDE); }
            }
        }

        fn show_prompt_bar(&mut self, visible: bool) {
            self.prompt_bar.visible = visible;
            self.shared.prompt_bar_visible.store(visible, Ordering::SeqCst);
            if visible {
                self.sync_shared_state();
                self.repaint_prompt_bar();
                let (x, y) = self.prompt_bar.pos;
                unsafe {
                    let _ = SetWindowPos(
                        self.prompt_bar_hwnd,
                        HWND_TOPMOST,
                        x,
                        y,
                        PROMPT_BAR_WIDTH as i32,
                        PROMPT_BAR_HEIGHT as i32,
                        SWP_SHOWWINDOW | SWP_NOACTIVATE,
                    );
                    let _ = ShowWindow(self.prompt_bar_hwnd, SW_SHOWNOACTIVATE);
                }
            } else {
                self.prompt_bar.focused = false;
                unsafe { let _ = ShowWindow(self.prompt_bar_hwnd, SW_HIDE); }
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
            self.repaint_dock_with(&frame);

            self.prompt_bar.listening_rms = frame.listening_rms;
            self.prompt_bar.thinking_shimmer = frame.thinking_shimmer;
            self.prompt_bar.thinking_shimmer_phase = frame.thinking_shimmer_phase;
            self.prompt_bar.has_active_motion = frame.has_active_motion;
            if self.prompt_bar.visible {
                self.repaint_prompt_bar();
            }

            if completely_idle && !self.prompt_bar.voice_state.is_listening() {
                self.stop_120hz_timer();
            }
        }

        fn show_context_menu(&mut self) {
            unsafe {
                let Ok(menu) = CreatePopupMenu() else { return; };
                let item_toggle = wide_null("Toggle Aether");
                let item_bar = wide_null("Toggle Prompt Bar");
                let item_connect = wide_null("Connect Antigravity");
                let item_quit = wide_null("Quit Aether");

                let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_STATUS as usize, PCWSTR(item_toggle.as_ptr()));
                let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_PROMPT_BAR as usize, PCWSTR(item_bar.as_ptr()));
                let _ = AppendMenuW(menu, MF_STRING, MENU_CONNECT_ANTIGRAVITY as usize, PCWSTR(item_connect.as_ptr()));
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

                match cmd {
                    MENU_TOGGLE_STATUS => {
                        let next = !self.dock.is_popover_visible();
                        self.show_popover(next);
                    }
                    MENU_TOGGLE_PROMPT_BAR => {
                        let next = !self.prompt_bar.visible;
                        self.show_prompt_bar(next);
                    }
                    MENU_CONNECT_ANTIGRAVITY => {
                        self.shared.emit_command(UiCommand::ConnectAntigravity);
                        self.dock.popover_state_mut().refresh_connection_status();
                        if self.dock.is_popover_visible() {
                            self.repaint_popover();
                        }
                    }
                    MENU_QUIT_AETHER => {
                        self.request_quit();
                    }
                    _ => {}
                }
            }
        }

        fn request_quit(&mut self) {
            self.shared.shutdown_requested.store(true, Ordering::SeqCst);
            self.stop_120hz_timer();
            self.overlay.hide_immediately();
            self.shared.overlay_visible.store(false, Ordering::SeqCst);
            self.shared.emit_command(UiCommand::Quit);
            (self.on_quit)();
            unsafe { PostQuitMessage(0); }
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
            let tip: Vec<u16> = "Aether v4.0 — Liquid Glass Engine".encode_utf16().take(127).collect();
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
                unsafe { let _ = Shell_NotifyIconW(NIM_DELETE, &nid); }
                self.tray_added = false;
            }
            if let Some(hicon) = self.tray_icon.take() {
                unsafe { let _ = DestroyIcon(hicon); }
            }
        }
    }

    unsafe fn state_from_hwnd<'a>(hwnd: HWND) -> Option<&'a mut UiThreadState> {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut UiThreadState;
        if ptr.is_null() { None } else { Some(&mut *ptr) }
    }

    unsafe extern "system" fn dock_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if let Some(st) = state_from_hwnd(hwnd) {
            match msg {
                WM_ERASEBKGND => return LRESULT(1),
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.is_invalid() {
                        let _ = BitBlt(hdc, 0, 0, DOCK_WIDTH as i32, DOCK_HEIGHT as i32, st.dock_surface.mem_dc, 0, 0, SRCCOPY);
                    }
                    let _ = EndPaint(hwnd, &ps);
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
                WM_APP_TOGGLE_DRAWER => {
                    if !st.dock.is_popover_visible() {
                        st.show_popover(true);
                    }
                    let next = !st.dock.is_drawer_visible();
                    st.show_drawer(next);
                    return LRESULT(0);
                }
                WM_APP_TOGGLE_PROMPT_BAR => {
                    let next = !st.prompt_bar.visible;
                    st.show_prompt_bar(next);
                    return LRESULT(0);
                }
                WM_APP_SYNC_UI => {
                    st.sync_shared_state();
                    if st.dock.is_popover_visible() { st.repaint_popover(); }
                    if st.dock.is_drawer_visible() { st.repaint_drawer(); }
                    if st.prompt_bar.visible { st.repaint_prompt_bar(); }
                    st.ensure_120hz_timer();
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
                    if !vis { st.show_popover(false); }
                    return LRESULT(0);
                }
                WM_APP_SHUTDOWN => {
                    st.stop_120hz_timer();
                    st.overlay.hide_immediately();
                    st.shared.overlay_visible.store(false, Ordering::SeqCst);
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

    unsafe extern "system" fn popover_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if let Some(st) = state_from_hwnd(hwnd) {
            match msg {
                WM_ERASEBKGND => return LRESULT(1),
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.is_invalid() {
                        let _ = BitBlt(hdc, 0, 0, POPOVER_WIDTH as i32, POPOVER_HEIGHT as i32, st.popover_surface.mem_dc, 0, 0, SRCCOPY);
                    }
                    let _ = EndPaint(hwnd, &ps);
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
                    if st.dock.popover_state().hovered_button != hit {
                        st.dock.popover_state_mut().hovered_button = hit;
                        st.repaint_popover();
                    }
                    return LRESULT(0);
                }
                WM_MOUSELEAVE => {
                    st.tracking_popover_mouse = false;
                    if st.dock.popover_state().hovered_button.is_some() {
                        st.dock.popover_state_mut().hovered_button = None;
                        st.repaint_popover();
                    }
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN => {
                    let _ = SetForegroundWindow(hwnd);
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    if let Some(action) = hit_test_popover_button(mx, my) {
                        match action {
                            PopoverAction::ConnectAntigravity => {
                                match crate::installer::connect_antigravity(None) {
                                    Ok(_) => {
                                        let ps = st.dock.popover_state_mut();
                                        ps.antigravity_connected = true;
                                        ps.status_pill_text = "Antigravity Ready".to_string();
                                    }
                                    Err(err) => {
                                        tracing::warn!("Connect Antigravity failed: {err}");
                                        let ps = st.dock.popover_state_mut();
                                        ps.status_pill_text = "Connect Failed".to_string();
                                    }
                                }
                                st.repaint_popover();
                            }
                            PopoverAction::InstallFlBridge => {
                                match crate::fl_studio::install_fl_scripts(None) {
                                    Ok(_) => {
                                        st.dock.popover_state_mut().status_pill_text =
                                            "FL Bridge Ready".to_string();
                                    }
                                    Err(err) => {
                                        tracing::warn!("Install FL Bridge failed: {err}");
                                        st.dock.popover_state_mut().status_pill_text =
                                            "FL Not Found".to_string();
                                    }
                                }
                                st.repaint_popover();
                            }
                            PopoverAction::ToggleMore => {
                                // Toggle directly here without emitting UiCommand::ToggleDrawer
                                // (emitting ToggleDrawer bounced back WM_APP_TOGGLE_DRAWER and immediately closed it!).
                                let next = !st.dock.is_drawer_visible();
                                st.show_drawer(next);
                            }
                            PopoverAction::SelectMode(mode) => {
                                *st.shared.mode_visual.lock().unwrap_or_else(|e| e.into_inner()) = mode;
                                st.dock.popover_state_mut().active_mode = mode;
                                st.prompt_bar.mode = mode;
                                {
                                    let mut eng = st.physics.lock().unwrap_or_else(|e| e.into_inner());
                                    eng.set_mode(mode);
                                }
                                if let Some(cfg) = st.shared.config.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                                    let _ = cfg.set_mode(mode);
                                }
                                st.shared.emit_command(UiCommand::SetMode(mode));
                                st.repaint_popover();
                                if st.prompt_bar.visible { st.repaint_prompt_bar(); }
                            }
                        }
                    }
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe extern "system" fn drawer_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if let Some(st) = state_from_hwnd(hwnd) {
            match msg {
                WM_ERASEBKGND => return LRESULT(1),
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.is_invalid() {
                        let _ = BitBlt(hdc, 0, 0, DRAWER_WIDTH as i32, DRAWER_HEIGHT as i32, st.drawer_surface.mem_dc, 0, 0, SRCCOPY);
                    }
                    let _ = EndPaint(hwnd, &ps);
                    return LRESULT(0);
                }
                WM_MOUSEMOVE => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    let hovered = match hit_test_drawer(mx, my, st.dock.drawer_state()) {
                        Some(DrawerAction::RunTask(id)) => Some(id),
                        _ => None,
                    };
                    if st.dock.drawer_state().hovered_task_id != hovered {
                        st.dock.drawer_state_mut().hovered_task_id = hovered;
                        st.repaint_drawer();
                    }
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN => {
                    let _ = SetForegroundWindow(hwnd);
                    let _ = SetFocus(hwnd);
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    if let Some(action) = hit_test_drawer(mx, my, st.dock.drawer_state()) {
                        match action {
                            DrawerAction::Close => st.show_drawer(false),
                            DrawerAction::OpenAddForm => {
                                st.dock.drawer_state_mut().adding_custom = true;
                                st.dock.drawer_state_mut().active_field = DrawerAddField::Title;
                                let _ = SetForegroundWindow(hwnd);
                                let _ = SetFocus(hwnd);
                                st.repaint_drawer();
                            }
                            DrawerAction::CancelAddForm => {
                                st.dock.drawer_state_mut().adding_custom = false;
                                st.repaint_drawer();
                            }
                            DrawerAction::FocusAddTitle => {
                                st.dock.drawer_state_mut().active_field = DrawerAddField::Title;
                                let _ = SetForegroundWindow(hwnd);
                                let _ = SetFocus(hwnd);
                                st.repaint_drawer();
                            }
                            DrawerAction::FocusAddTarget => {
                                st.dock.drawer_state_mut().active_field = DrawerAddField::Target;
                                let _ = SetForegroundWindow(hwnd);
                                let _ = SetFocus(hwnd);
                                st.repaint_drawer();
                            }
                            DrawerAction::SaveNewTask => {
                                if let Some(task) = st.dock.drawer_state_mut().build_new_custom_task() {
                                    if let Some(cfg) = st.shared.config.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                                        let _ = cfg.add_custom_task(task.clone());
                                        st.dock.drawer_state_mut().sync_from_config(cfg);
                                    }
                                    st.shared.emit_command(UiCommand::AddCustomTask(task));
                                }
                                st.repaint_drawer();
                            }
                            DrawerAction::RemoveTask(id) => {
                                if let Some(cfg) = st.shared.config.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                                    let _ = cfg.remove_custom_task(&id);
                                    st.dock.drawer_state_mut().sync_from_config(cfg);
                                }
                                st.shared.emit_command(UiCommand::RemoveCustomTask { id });
                                st.repaint_drawer();
                            }
                            DrawerAction::RunTask(id) => {
                                if let Some(task) = st.dock.drawer_state().tasks.iter().find(|t| t.id == id).cloned() {
                                    if !st.prompt_bar.text.trim().is_empty() {
                                        st.prompt_bar.scope_quick_task(task.id, task.title);
                                        if let Some(req) = st.prompt_bar.take_submit_request() {
                                            st.shared.emit_command(UiCommand::SubmitPrompt(req));
                                            st.repaint_prompt_bar();
                                        }
                                    } else {
                                        st.prompt_bar.scope_quick_task(task.id, task.title);
                                        st.prompt_bar.focused = true;
                                        st.prompt_bar.caret_visible = true;
                                        st.show_prompt_bar(true);
                                        let _ = SetForegroundWindow(st.prompt_bar_hwnd);
                                        let _ = SetFocus(st.prompt_bar_hwnd);
                                        let _ = SetTimer(st.prompt_bar_hwnd, TIMER_CARET_BLINK, 530, None);
                                        st.repaint_prompt_bar();
                                    }
                                }
                            }
                        }
                    }
                    return LRESULT(0);
                }
                WM_CHAR => {
                    if st.dock.drawer_state().adding_custom {
                        if let Some(ch) = char::from_u32(wparam.0 as u32) {
                            if !ch.is_control() {
                                let ds = st.dock.drawer_state_mut();
                                match ds.active_field {
                                    DrawerAddField::Title => ds.new_title.push(ch),
                                    DrawerAddField::Target => ds.new_target.push(ch),
                                }
                                st.repaint_drawer();
                            }
                        }
                    }
                    return LRESULT(0);
                }
                WM_KEYDOWN if st.dock.drawer_state().adding_custom => {
                    let vk = wparam.0 as u16;
                    if vk == VK_BACK.0 {
                        let ds = st.dock.drawer_state_mut();
                        match ds.active_field {
                            DrawerAddField::Title => { ds.new_title.pop(); }
                            DrawerAddField::Target => { ds.new_target.pop(); }
                        }
                        st.repaint_drawer();
                    } else if vk == VK_TAB.0 {
                        let ds = st.dock.drawer_state_mut();
                        ds.active_field = match ds.active_field {
                            DrawerAddField::Title => DrawerAddField::Target,
                            DrawerAddField::Target => DrawerAddField::Title,
                        };
                        st.repaint_drawer();
                    } else if vk == VK_RETURN.0 {
                        let active = st.dock.drawer_state().active_field;
                        if active == DrawerAddField::Title && st.dock.drawer_state().new_target.is_empty() {
                            st.dock.drawer_state_mut().active_field = DrawerAddField::Target;
                        } else if let Some(task) = st.dock.drawer_state_mut().build_new_custom_task() {
                            if let Some(cfg) = st.shared.config.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                                let _ = cfg.add_custom_task(task.clone());
                                st.dock.drawer_state_mut().sync_from_config(cfg);
                            }
                            st.shared.emit_command(UiCommand::AddCustomTask(task));
                        }
                        st.repaint_drawer();
                    } else if vk == VK_ESCAPE.0 {
                        st.dock.drawer_state_mut().adding_custom = false;
                        st.repaint_drawer();
                    }
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe extern "system" fn prompt_bar_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if let Some(st) = state_from_hwnd(hwnd) {
            match msg {
                WM_ERASEBKGND => return LRESULT(1),
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.is_invalid() {
                        let _ = BitBlt(hdc, 0, 0, PROMPT_BAR_WIDTH as i32, PROMPT_BAR_HEIGHT as i32, st.prompt_bar_surface.mem_dc, 0, 0, SRCCOPY);
                    }
                    let _ = EndPaint(hwnd, &ps);
                    return LRESULT(0);
                }
                WM_SETFOCUS => {
                    st.prompt_bar.focused = true;
                    st.prompt_bar.caret_visible = true;
                    let _ = SetTimer(hwnd, TIMER_CARET_BLINK, 530, None);
                    st.repaint_prompt_bar();
                    return LRESULT(0);
                }
                WM_KILLFOCUS => {
                    st.prompt_bar.focused = false;
                    st.prompt_bar.caret_visible = false;
                    let _ = KillTimer(hwnd, TIMER_CARET_BLINK);
                    st.repaint_prompt_bar();
                    return LRESULT(0);
                }
                WM_TIMER if wparam.0 == TIMER_CARET_BLINK => {
                    if st.prompt_bar.focused {
                        st.prompt_bar.caret_visible = !st.prompt_bar.caret_visible;
                        st.repaint_prompt_bar();
                    }
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    st.prompt_bar_down_pos = Some((pt.x, pt.y));
                    st.drag_offset = (pt.x - st.prompt_bar.pos.0, pt.y - st.prompt_bar.pos.1);

                    let hit = hit_test_prompt_bar(mx, my, st.prompt_bar.should_show_stop());
                    if hit == PromptBarAction::FocusInput {
                        let _ = SetForegroundWindow(hwnd);
                        let _ = SetFocus(hwnd);
                        st.prompt_bar.focused = true;
                        st.prompt_bar.caret_visible = true;
                        let _ = SetTimer(hwnd, TIMER_CARET_BLINK, 530, None);
                        st.repaint_prompt_bar();
                    } else if hit == PromptBarAction::DragHandle {
                        st.dragging_prompt_bar = true;
                    }
                    SetCapture(hwnd);
                    return LRESULT(0);
                }
                WM_MOUSEMOVE => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    if let Some((dx0, dy0)) = st.prompt_bar_down_pos {
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        if !st.dragging_prompt_bar
                            && ((pt.x - dx0).abs() > 6 || (pt.y - dy0).abs() > 6)
                        {
                            st.dragging_prompt_bar = true;
                        }
                        if st.dragging_prompt_bar {
                            let (nx, ny) = clamp_prompt_bar_pos(
                                pt.x - st.drag_offset.0,
                                pt.y - st.drag_offset.1,
                                st.work_rect.left,
                                st.work_rect.top,
                                st.work_rect.right - st.work_rect.left,
                                st.work_rect.bottom - st.work_rect.top,
                            );
                            st.prompt_bar.pos = (nx, ny);
                            let _ = SetWindowPos(hwnd, HWND_TOPMOST, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                        }
                    } else {
                        let hovered = Some(hit_test_prompt_bar(mx, my, st.prompt_bar.should_show_stop()));
                        if st.prompt_bar.hovered_action != hovered {
                            st.prompt_bar.hovered_action = hovered;
                            st.repaint_prompt_bar();
                        }
                    }
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    let was_dragging = st.dragging_prompt_bar;
                    st.dragging_prompt_bar = false;
                    st.prompt_bar_down_pos = None;
                    let _ = ReleaseCapture();
                    if was_dragging {
                        if let Some(cfg) = st.shared.config.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                            let _ = cfg.set_prompt_bar_pos(Some(st.prompt_bar.pos));
                        }
                        return LRESULT(0);
                    }
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    match hit_test_prompt_bar(mx, my, st.prompt_bar.should_show_stop()) {
                        PromptBarAction::CycleMode => {
                            let next = st.prompt_bar.mode.next();
                            st.prompt_bar.mode = next;
                            st.dock.popover_state_mut().active_mode = next;
                            *st.shared.mode_visual.lock().unwrap_or_else(|e| e.into_inner()) = next;
                            {
                                let mut eng = st.physics.lock().unwrap_or_else(|e| e.into_inner());
                                eng.set_mode(next);
                            }
                            if let Some(cfg) = st.shared.config.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                                let _ = cfg.set_mode(next);
                            }
                            st.shared.emit_command(UiCommand::SetMode(next));
                            st.repaint_prompt_bar();
                            if st.dock.is_popover_visible() { st.repaint_popover(); }
                        }
                        PromptBarAction::FocusInput => {
                            st.prompt_bar.focused = true;
                            st.prompt_bar.caret_visible = true;
                            let _ = SetForegroundWindow(hwnd);
                            let _ = SetFocus(hwnd);
                            let _ = SetTimer(hwnd, TIMER_CARET_BLINK, 530, None);
                            st.repaint_prompt_bar();
                        }
                        PromptBarAction::ToggleVoice => {
                            st.shared.emit_command(UiCommand::ToggleVoice);
                            st.ensure_120hz_timer();
                        }
                        PromptBarAction::Submit => {
                            if let Some(req) = st.prompt_bar.take_submit_request() {
                                st.shared.emit_command(UiCommand::SubmitPrompt(req));
                                st.repaint_prompt_bar();
                            }
                        }
                        PromptBarAction::Stop => {
                            st.shared.emit_command(UiCommand::EmergencyStop);
                        }
                        PromptBarAction::DragHandle => {}
                    }
                    return LRESULT(0);
                }
                WM_CHAR => {
                    if let Some(ch) = char::from_u32(wparam.0 as u32) {
                        st.prompt_bar.push_char(ch);
                        st.prompt_bar.caret_visible = true;
                        st.repaint_prompt_bar();
                    }
                    return LRESULT(0);
                }
                WM_KEYDOWN => {
                    let vk = wparam.0 as u16;
                    if vk == VK_BACK.0 {
                        st.prompt_bar.pop_char();
                        st.prompt_bar.caret_visible = true;
                        st.repaint_prompt_bar();
                    } else if vk == VK_RETURN.0 {
                        if let Some(req) = st.prompt_bar.take_submit_request() {
                            st.shared.emit_command(UiCommand::SubmitPrompt(req));
                            st.repaint_prompt_bar();
                        }
                    } else if vk == VK_ESCAPE.0 {
                        st.prompt_bar.clear_quick_task_scope();
                        st.prompt_bar.focused = false;
                        st.prompt_bar.caret_visible = false;
                        let _ = KillTimer(hwnd, TIMER_CARET_BLINK);
                        st.repaint_prompt_bar();
                    }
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
            let mut work = RECT { left: 0, top: 0, right: sw as i32, bottom: sh as i32 };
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
                prompt_bar_visible: AtomicBool::new(true),
                shutdown_requested: AtomicBool::new(false),
                dock_hwnd_raw: Mutex::new(0),
                slot_anchors: Mutex::new(init_geom.slot_anchors()),
                config: Mutex::new(None),
                ui_callback: Mutex::new(None),
                voice_state: Mutex::new(VoiceState::Idle),
                mode_visual: Mutex::new(OperatingMode::Skydive),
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
            *self.shared.config.lock().unwrap_or_else(|e| e.into_inner()) = Some(config);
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

        pub fn register_on_ui_command(&self, cb: UiCommandCallback) {
            *self.shared.ui_callback.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
        }

        /// Emit a UI command through the registered callback (useful for tests).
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
            self.shared.post_to_dock(WM_APP_SET_DOCK_VISIBLE, usize::from(visible), 0);
        }

        pub fn toggle_popover(&self) {
            self.shared.post_to_dock(WM_APP_TOGGLE_POPOVER, 0, 0);
        }

        pub fn toggle_drawer(&self) {
            self.shared.post_to_dock(WM_APP_TOGGLE_DRAWER, 0, 0);
        }

        pub fn toggle_prompt_bar(&self) {
            self.shared.post_to_dock(WM_APP_TOGGLE_PROMPT_BAR, 0, 0);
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

        pub fn is_prompt_bar_visible(&self) -> bool {
            self.shared.prompt_bar_visible.load(Ordering::SeqCst)
        }

        pub fn slot_anchors(&self) -> Vec<(f32, f32)> {
            self.shared.slot_anchors.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }

        pub fn shutdown(&self) {
            self.shared.shutdown_requested.store(true, Ordering::SeqCst);
            self.shared.post_to_dock(WM_APP_SHUTDOWN, 0, 0);
            let _ = &self.physics;
            if let Ok(mut guard) = self.join_handle.lock() {
                if let Some(jh) = guard.take() {
                    let _ = jh.join();
                }
            }
        }

        pub fn request_quit(&self) {
            self.shutdown();
            (self.on_quit)();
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
                return;
            };
            let Ok(hmodule) = GetModuleHandleW(PCWSTR::null()) else { return; };
            let hinstance = HINSTANCE(hmodule.0);

            for (name, proc_fn, cursor_id) in [
                ("AetherLiquidDockClass", dock_wnd_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT, IDC_HAND),
                ("AetherLiquidPopoverClass", popover_wnd_proc as _, IDC_ARROW),
                ("AetherLiquidDrawerClass", drawer_wnd_proc as _, IDC_ARROW),
                ("AetherLiquidPromptBarClass", prompt_bar_wnd_proc as _, IDC_ARROW),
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
            let prompt_bar = PromptBarState::new_for_work_area(
                work_rect.left,
                work_rect.top,
                work_rect.right - work_rect.left,
                work_rect.bottom - work_rect.top,
                cfg_opt.as_ref(),
            );

            let dock_hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(wide_null("AetherLiquidDockClass").as_ptr()),
                PCWSTR(wide_null("Aether Dock").as_ptr()),
                WS_POPUP,
                geom.left, geom.top, geom.width as i32, geom.height as i32,
                HWND::default(), HMENU::default(), hinstance, None,
            ).unwrap_or_default();

            let popover_hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                PCWSTR(wide_null("AetherLiquidPopoverClass").as_ptr()),
                PCWSTR(wide_null("Aether").as_ptr()),
                WS_POPUP,
                px, py, pw as i32, ph as i32,
                HWND::default(), HMENU::default(), hinstance, None,
            ).unwrap_or_default();

            let drawer_hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                PCWSTR(wide_null("AetherLiquidDrawerClass").as_ptr()),
                PCWSTR(wide_null("Aether Quick Tasks").as_ptr()),
                WS_POPUP,
                dx, dy, dw as i32, dh as i32,
                HWND::default(), HMENU::default(), hinstance, None,
            ).unwrap_or_default();

            // CRITICAL: Do NOT set WS_EX_NOACTIVATE on prompt_bar_hwnd — clicking the Prompt Bar
            // must activate it so Windows delivers WM_CHAR / WM_KEYDOWN keyboard events!
            let prompt_bar_hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                PCWSTR(wide_null("AetherLiquidPromptBarClass").as_ptr()),
                PCWSTR(wide_null("Aether Prompt Bar").as_ptr()),
                WS_POPUP,
                prompt_bar.pos.0, prompt_bar.pos.1, PROMPT_BAR_WIDTH as i32, PROMPT_BAR_HEIGHT as i32,
                HWND::default(), HMENU::default(), hinstance, None,
            ).unwrap_or_default();

            for hwnd in [dock_hwnd, popover_hwnd, drawer_hwnd, prompt_bar_hwnd] {
                if !hwnd.is_invalid() {
                    apply_win11_acrylic_glass(hwnd);
                }
            }

            let (Ok(dock_surface), Ok(popover_surface), Ok(drawer_surface), Ok(prompt_bar_surface)) = (
                LayeredSurface::new(DOCK_WIDTH, DOCK_HEIGHT),
                LayeredSurface::new(POPOVER_WIDTH, POPOVER_HEIGHT),
                LayeredSurface::new(DRAWER_WIDTH, DRAWER_HEIGHT),
                LayeredSurface::new(PROMPT_BAR_WIDTH, PROMPT_BAR_HEIGHT),
            ) else {
                let _ = ready_tx.send(());
                return;
            };

            let prompt_bar_pixmap = Pixmap::new(PROMPT_BAR_WIDTH, PROMPT_BAR_HEIGHT).expect("prompt bar pixmap");
            let mut state = Box::new(UiThreadState {
                physics: Arc::clone(&physics),
                on_quit,
                shared: Arc::clone(&shared),
                dock,
                overlay,
                prompt_bar,
                prompt_bar_pixmap,
                dock_hwnd,
                popover_hwnd,
                drawer_hwnd,
                prompt_bar_hwnd,
                dock_surface,
                popover_surface,
                drawer_surface,
                prompt_bar_surface,
                work_rect,
                timer_running: false,
                last_tick: Instant::now(),
                tray_icon: None,
                tray_added: false,
                tracking_popover_mouse: false,
                dragging_prompt_bar: false,
                prompt_bar_down_pos: None,
                drag_offset: (0, 0),
            });

            let ptr: *mut UiThreadState = &mut *state;
            for hwnd in [dock_hwnd, popover_hwnd, drawer_hwnd, prompt_bar_hwnd] {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            }
            *shared.dock_hwnd_raw.lock().unwrap_or_else(|e| e.into_inner()) = dock_hwnd.0 as isize;

            state.install_tray();
            let init_frame = physics.lock().unwrap_or_else(|e| e.into_inner()).snapshot_frame();
            state.repaint_dock_with(&init_frame);
            state.repaint_popover();
            state.repaint_drawer();
            state.repaint_prompt_bar();

            let _ = ShowWindow(dock_hwnd, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(popover_hwnd, SW_HIDE);
            let _ = ShowWindow(drawer_hwnd, SW_HIDE);
            if state.prompt_bar.visible {
                let _ = ShowWindow(prompt_bar_hwnd, SW_SHOWNOACTIVATE);
            }
            let _ = ready_tx.send(());

            if !shared.shutdown_requested.load(Ordering::SeqCst) {
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            state.stop_120hz_timer();
            state.remove_tray();
            *shared.dock_hwnd_raw.lock().unwrap_or_else(|e| e.into_inner()) = 0;
            for hwnd in [prompt_bar_hwnd, drawer_hwnd, popover_hwnd, dock_hwnd] {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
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

    use tiny_skia::Pixmap;

    use super::{RightCursorDock, UiCommand, UiCommandCallback};
    use crate::config::ConfigStore;
    use crate::physics::SharedPhysics;
    use crate::platform::hooks::KillSwitch;
    use crate::platform::overlay::MultiCursorOverlay;
    use crate::platform::prompt_bar::{
        render_prompt_bar_frame, PromptBarState, PROMPT_BAR_HEIGHT, PROMPT_BAR_WIDTH,
    };
    use crate::protocol::{OperatingMode, VoiceState};

    struct HeadlessState {
        dock: RightCursorDock,
        overlay: MultiCursorOverlay,
        prompt_bar: PromptBarState,
        prompt_bar_pixmap: Pixmap,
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
        prompt_bar_visible: Arc<AtomicBool>,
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
            let prompt_bar = PromptBarState::new_for_work_area(0, 0, sw as i32, sh as i32, None);
            let prompt_bar_pixmap =
                Pixmap::new(PROMPT_BAR_WIDTH, PROMPT_BAR_HEIGHT).expect("headless prompt bar pixmap");

            let overlay_visible = Arc::new(AtomicBool::new(false));
            let dock_visible = Arc::new(AtomicBool::new(true));
            let popover_visible = Arc::new(AtomicBool::new(false));
            let drawer_visible = Arc::new(AtomicBool::new(false));
            let prompt_bar_visible = Arc::new(AtomicBool::new(true));
            let shutdown_flag = Arc::new(AtomicBool::new(false));

            let state = Arc::new(Mutex::new(HeadlessState {
                dock,
                overlay,
                prompt_bar,
                prompt_bar_pixmap,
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
                prompt_bar_visible,
                shutdown_flag,
            }
        }

        pub fn attach_config(&self, config: ConfigStore) {
            if let Ok(mut st) = self.state.lock() {
                let mode = config.mode();
                st.dock.popover_state_mut().active_mode = mode;
                st.dock.drawer_state_mut().sync_from_config(&config);
                st.prompt_bar.mode = mode;
                st.prompt_bar.visible = config.prompt_bar_visible();
                self.prompt_bar_visible.store(st.prompt_bar.visible, Ordering::SeqCst);
                st.config = Some(config);
            }
        }

        pub fn set_voice_state(&self, voice: VoiceState) {
            if let Ok(mut st) = self.state.lock() {
                st.prompt_bar.voice_state = voice;
                st.render_prompt_bar();
            }
        }

        pub fn voice_state(&self) -> VoiceState {
            self.state
                .lock()
                .map(|st| st.prompt_bar.voice_state.clone())
                .unwrap_or_default()
        }

        pub fn set_mode_visual(&self, mode: OperatingMode) {
            if let Ok(mut st) = self.state.lock() {
                st.dock.popover_state_mut().active_mode = mode;
                st.prompt_bar.mode = mode;
                if st.popover_visible_local() {
                    let _ = st.dock.render_popover();
                }
                st.render_prompt_bar();
            }
        }

        pub fn register_on_ui_command(&self, cb: UiCommandCallback) {
            if let Ok(mut st) = self.state.lock() {
                st.ui_callback = Some(cb);
            }
        }

        /// Emit a UI command through the registered callback (useful for tests).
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
                st.prompt_bar.listening_rms = frame.listening_rms;
                st.prompt_bar.thinking_shimmer = frame.thinking_shimmer;
                st.prompt_bar.thinking_shimmer_phase = frame.thinking_shimmer_phase;
                st.prompt_bar.has_active_motion = frame.has_active_motion;
                if st.prompt_bar.visible {
                    st.render_prompt_bar();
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

        pub fn toggle_prompt_bar(&self) {
            if let Ok(mut st) = self.state.lock() {
                let next = !st.prompt_bar.visible;
                st.prompt_bar.visible = next;
                if next {
                    st.render_prompt_bar();
                }
                self.prompt_bar_visible.store(next, Ordering::SeqCst);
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

        pub fn is_prompt_bar_visible(&self) -> bool {
            self.prompt_bar_visible.load(Ordering::SeqCst)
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
            self.emit_ui_command(UiCommand::Quit);
            if let Ok(st) = self.state.lock() {
                (st.on_quit)();
            }
        }
    }

    impl HeadlessState {
        fn popover_visible_local(&self) -> bool {
            self.dock.is_popover_visible()
        }

        fn render_prompt_bar(&mut self) {
            render_prompt_bar_frame(&mut self.prompt_bar_pixmap, &self.prompt_bar);
        }
    }
}

#[cfg(not(windows))]
pub use headless_glass::GlassEngineHandle;

/// Alias exported for callers importing `DockHandle`.
pub type DockHandle = GlassEngineHandle;

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    use super::*;
    use crate::config::AetherConfig;
    use crate::physics::{PhysicsEngine, FRAME_DT_120HZ};
    use crate::platform::hooks::KillSwitch;
    use crate::protocol::{CursorRole, PaceMode};

    fn count_nonzero_alpha(data: &[u8]) -> usize {
        data.chunks_exact(4).filter(|px| px[3] > 0).count()
    }

    #[test]
    fn dock_geometry_pins_flush_right_and_anchors_popover_and_left_drawer() {
        let geom = compute_dock_geometry(0, 0, 1920, 1080);
        assert_eq!(geom.left, 1920 - DOCK_WIDTH as i32 - DOCK_EDGE_MARGIN);
        let (px, py, pw, ph) = geom.popover_rect(0, 1080);
        assert_eq!((pw, ph), (POPOVER_WIDTH, POPOVER_HEIGHT));
        assert_eq!(px + (pw as i32) + POPOVER_GAP_PX, geom.left);
        assert!(py > 0 && py + (ph as i32) < 1080);

        let (dx, dy, dw, dh) = geom.drawer_rect(0, 1080);
        assert_eq!((dw, dh), (DRAWER_WIDTH, DRAWER_HEIGHT));
        assert_eq!(dx + dw as i32 + DRAWER_GAP_PX, px);
        assert_eq!(dy, py);
    }

    #[test]
    fn popover_matches_v4_image_2_layout_and_has_no_test_burst_or_quit_buttons() {
        let mut pm = Pixmap::new(POPOVER_WIDTH, POPOVER_HEIGHT).unwrap();
        let state = PopoverState {
            antigravity_connected: true,
            status_pill_text: "Antigravity Ready".to_string(),
            active_mode: OperatingMode::Skydive,
            drawer_open: false,
            hovered_button: Some(PopoverAction::SelectMode(OperatingMode::Burst)),
            adaptive_tint: [14, 16, 28, 224],
        };
        render_popover_frame(&mut pm, &state);
        assert!(count_nonzero_alpha(pm.data()) > 20_000);

        let rects = popover_button_rects();
        assert_eq!(rects.len(), 6);
        let labels: Vec<&str> = rects.iter().map(|b| b.label).collect();
        assert_eq!(
            labels,
            vec!["Connect Antigravity", "Install FL Bridge", "More", "Skydive", "Burst", "Team"]
        );
        for btn in rects {
            let cx = btn.x + btn.w * 0.5;
            let cy = btn.y + btn.h * 0.5;
            assert_eq!(hit_test_popover_button(cx, cy), Some(btn.action));
        }
    }

    #[test]
    fn left_drawer_renders_youtube_chrome_github_and_custom_add_form() {
        let mut state = DrawerState::default();
        assert_eq!(state.tasks.len(), 3);
        let mut pm = Pixmap::new(DRAWER_WIDTH, DRAWER_HEIGHT).unwrap();
        render_drawer_frame(&mut pm, &state);
        assert!(count_nonzero_alpha(pm.data()) > 12_000);

        assert_eq!(hit_test_drawer(DRAWER_WIDTH as f32 - 18.0, 18.0, &state), Some(DrawerAction::Close));
        assert_eq!(hit_test_drawer(80.0, 56.0, &state), Some(DrawerAction::RunTask("youtube".into())));
        assert_eq!(hit_test_drawer(80.0, 102.0, &state), Some(DrawerAction::RunTask("chrome".into())));
        assert_eq!(hit_test_drawer(80.0, 148.0, &state), Some(DrawerAction::RunTask("github".into())));
        assert_eq!(hit_test_drawer(80.0, DRAWER_HEIGHT as f32 - 28.0, &state), Some(DrawerAction::OpenAddForm));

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
    fn dock_renders_resting_active_and_shimmer_states() {
        let mut engine = PhysicsEngine::new(1920, 1080, PaceMode::Fast);
        let mut dock = RightCursorDock::new(0, 0, 1920, 1080);

        let idle_px = dock.render_dock(&engine.snapshot_frame()).to_vec();
        engine.launch_cursor(0, 500.0, 400.0, CursorRole::Navigator, Some("Nav"), None, None);
        let active_px = dock.render_dock(&engine.tick(0.06)).to_vec();
        assert_ne!(idle_px, active_px);

        engine.return_cursor_to_dock(0);
        let mut sf = engine.snapshot_frame();
        for _ in 0..18 {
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
    fn headless_glass_handle_supports_v4_config_voice_drawer_prompt_bar_and_callbacks() {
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

        assert!(handle.is_prompt_bar_visible());
        handle.toggle_prompt_bar();
        assert!(!handle.is_prompt_bar_visible());
        handle.toggle_prompt_bar();
        assert!(handle.is_prompt_bar_visible());

        handle.toggle_drawer();
        assert!(handle.is_drawer_visible());
        assert!(handle.is_popover_visible());

        handle.set_mode_visual(OperatingMode::Team);
        handle.set_voice_state(VoiceState::Listening {
            rms: 0.65,
            partial_text: "Open YouTube".to_string(),
        });
        assert!(handle.voice_state().is_listening());

        handle.emit_ui_command(UiCommand::ToggleVoice);
        assert_eq!(captured.lock().unwrap().len(), 1);

        handle.request_quit();
        assert!(quit_called.load(Ordering::SeqCst));
    }
}
