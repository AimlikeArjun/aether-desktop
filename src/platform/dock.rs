//! Aether v3.0 Signature Right-Side Liquid Translucent Glass Dock, Minimal Status Popover,
//! and Native Windows 11 System Tray (`Shell_NotifyIconW`).
//!
//! ## Visual Design (Apple VisionOS Liquid Glass × Obsidian Minimalism)
//! - **Right-Side Vertical Capsule (`50px` wide, `14px` flush right margin, vertically centered)**:
//!   - Native Windows 11 DWM Acrylic (`DWMWA_USE_IMMERSIVE_DARK_MODE=20`,
//!     `DWMWA_WINDOW_CORNER_PREFERENCE=33 [DWMWCP_ROUND]`,
//!     `DWMWA_SYSTEMBACKDROP_TYPE=38 [DWMSBT_TRANSIENTWINDOW]`) +
//!     `DwmExtendFrameIntoClientArea(-1)`.
//!   - Pure-Rust `tiny-skia` frosted obsidian layer (`#0E1016` @ ~82% alpha) with razor-thin
//!     `1px` specular white glass rim, soft top caustic reflection, and 6 glowing resting
//!     mini-cursors that breathe gently when docked, dim to clean hollow indicator rings while
//!     out working, and shimmer briefly (`240ms`) on return.
//!   - Syncs exact global pixel slot centers (`slot_anchors() -> Vec<(f32, f32)>`) directly into
//!     `SharedPhysics` so every cursor launches out of and returns into its exact dock slot.
//! - **Minimal Liquid Glass Status Popover (`260px` wide, opens to the left of the dock on click)**:
//!   - Title `Aether` + live MCP connection pill (`Antigravity Ready` / `Not Connected` / `Connected ✓`).
//!   - Clean 4-button action stack (zero AI slop, zero clutter):
//!     1. `Connect Antigravity` (`crate::installer::connect_antigravity(None)`)
//!     2. `Install FL Bridge` (`crate::fl_studio::install_fl_scripts(None)`)
//!     3. `Test Burst (1.5s)` (5-cursor 120fps Higgsfield burst out of dock and straight back in)
//!     4. `Quit Aether` (sets shutdown flag, invokes `on_quit`, posts `WM_QUIT` cleanly)
//! - **Native Windows System Tray (`Shell_NotifyIconW`)**:
//!   - Left-click toggles the Liquid Glass popover; right-click (on tray OR dock) opens the
//!     native menu (`Toggle Status`, `Connect Antigravity`, `Quit Aether`).
//! - **0.0% Idle CPU**:
//!   - Runs 120Hz (`8ms`) frame pacing ONLY while `physics.has_active_motion()` or
//!     `physics.has_dock_shimmer()` is true; suspends timer and sleeps in `GetMessageW` when idle.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, PathBuilder, Pixmap,
    Point, SpreadMode, Stroke, Transform,
};

use crate::physics::{OverlayFrame, SharedPhysics};
use crate::platform::overlay::{
    build_pointer_path, fill_circle, rounded_rect_path, stroke_circle,
};
use crate::platform::text::{draw_text, draw_text_centered, measure_text, truncate_with_ellipsis};
use crate::protocol::{
    slot_color_hex, AnnotationKind, AnnotationMark, CursorRole, CursorState, CursorVisual,
    MAX_CURSORS,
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

/// Width of the Minimal Liquid Glass status popover card (pixels).
pub const POPOVER_WIDTH: u32 = 260;

/// Height of the Minimal Liquid Glass status popover card (pixels).
pub const POPOVER_HEIGHT: u32 = 256;

/// Horizontal gap between the popover card and the right-side dock capsule (pixels).
pub const POPOVER_GAP_PX: i32 = 10;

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

/// Push exact global slot centers from `geom` into `SharedPhysics` so every cursor launches out
/// of and returns cleanly into its exact right-side dock slot pixel coordinates.
pub fn sync_dock_anchors_to_physics(physics: &SharedPhysics, geom: &DockGeometry) {
    let anchors = geom.slot_anchors();
    if let Ok(mut guard) = physics.lock() {
        for (slot, (ax, ay)) in anchors.into_iter().enumerate() {
            guard.set_dock_slot_position(slot, ax, ay);
        }
    }
}

/// Actionable buttons inside the Minimal Liquid Glass Popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopoverAction {
    ConnectAntigravity,
    InstallFlBridge,
    TestBurst,
    QuitAether,
}

/// Hit-test rectangle for a single popover button.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PopoverButtonRect {
    pub action: PopoverAction,
    pub label: &'static str,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub is_danger: bool,
}

impl PopoverButtonRect {
    #[inline]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= (self.x + self.w) && py >= self.y && py <= (self.y + self.h)
    }
}

/// Return the exact layout rectangles for the 4 clean buttons in the Minimal Liquid Glass Popover.
pub fn popover_button_rects() -> [PopoverButtonRect; 4] {
    let x = 14.0_f32;
    let w = (POPOVER_WIDTH as f32) - 28.0;
    let h = 36.0_f32;
    let gap = 8.0_f32;
    let start_y = 74.0_f32;

    [
        PopoverButtonRect {
            action: PopoverAction::ConnectAntigravity,
            label: "Connect Antigravity",
            x,
            y: start_y,
            w,
            h,
            is_danger: false,
        },
        PopoverButtonRect {
            action: PopoverAction::InstallFlBridge,
            label: "Install FL Bridge",
            x,
            y: start_y + (h + gap),
            w,
            h,
            is_danger: false,
        },
        PopoverButtonRect {
            action: PopoverAction::TestBurst,
            label: "Test Burst (1.5s)",
            x,
            y: start_y + 2.0 * (h + gap),
            w,
            h,
            is_danger: false,
        },
        PopoverButtonRect {
            action: PopoverAction::QuitAether,
            label: "Quit Aether",
            x,
            y: start_y + 3.0 * (h + gap),
            w,
            h,
            is_danger: true,
        },
    ]
}

/// Hit-test local popover coordinates `(x, y)` against the 4 action buttons.
pub fn hit_test_popover_button(x: f32, y: f32) -> Option<PopoverAction> {
    popover_button_rects()
        .into_iter()
        .find(|btn| btn.contains(x, y))
        .map(|btn| btn.action)
}

/// Visual state rendered inside the Minimal Liquid Glass Status Popover.
#[derive(Debug, Clone)]
pub struct PopoverState {
    pub antigravity_connected: bool,
    pub status_pill_text: String,
    pub feedback_line: Option<String>,
    pub hovered_button: Option<PopoverAction>,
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
            feedback_line: None,
            hovered_button: None,
        }
    }
}

impl PopoverState {
    pub fn refresh_connection_status(&mut self) {
        let connected = crate::installer::is_antigravity_connected();
        self.antigravity_connected = connected;
        if connected && self.status_pill_text == "Not Connected" {
            self.status_pill_text = "Antigravity Ready".to_string();
        } else if !connected {
            self.status_pill_text = "Not Connected".to_string();
        }
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust tiny-skia Liquid Glass Rendering (Dock Capsule + Popover Card)
// ---------------------------------------------------------------------------

#[inline]
fn rgba_alpha(rgb: [u8; 4], alpha: f32) -> Color {
    Color::from_rgba8(rgb[0], rgb[1], rgb[2], (alpha.clamp(0.0, 1.0) * 255.0) as u8)
}

/// Render Aether's signature right-side monochrome Obsidian Liquid Glass capsule (`50 × 252`).
///
/// - Frosted obsidian body (`#0E1016` @ ~82% alpha) allowing native Win11 Acrylic blur behind it.
/// - Razor-thin `1px` specular white glass border + top caustic reflection arc.
/// - 6 cursor slots:
///   - Docked: gentle breathing accent glow + crisp resting mini vector cursor.
///   - Out working: refined hollow indicator ring showing the cursor is active on screen.
///   - Returning (`shimmer_progress: Some(p)`): crisp `240ms` glass settle shimmer pulse.
pub fn render_dock_frame(
    pixmap: &mut Pixmap,
    frame: &OverlayFrame,
    mcp_connected: Option<bool>,
) {
    pixmap.fill(Color::TRANSPARENT);

    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let radius = (w * 0.5).min(25.0);

    // 1. Frosted obsidian glass capsule body (#0E1016 @ ~82% alpha with vertical sheen)
    if let Some(capsule) = rounded_rect_path(0.5, 0.5, w - 1.0, h - 1.0, radius) {
        let mut fill = Paint::default();
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(0.0, h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(22, 26, 38, 214)),
                GradientStop::new(0.32, Color::from_rgba8(14, 16, 22, 208)),
                GradientStop::new(1.0, Color::from_rgba8(11, 13, 19, 216)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            fill.shader = grad;
        } else {
            fill.set_color(Color::from_rgba8(14, 16, 22, 210));
        }
        fill.anti_alias = true;
        pixmap.fill_path(&capsule, &fill, FillRule::Winding, Transform::identity(), None);

        // Razor-thin 1px specular white glass border
        let mut border = Paint::default();
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(0.0, h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 76)),
                GradientStop::new(0.25, Color::from_rgba8(255, 255, 255, 38)),
                GradientStop::new(0.82, Color::from_rgba8(255, 255, 255, 24)),
                GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 44)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            border.shader = grad;
        } else {
            border.set_color(Color::from_rgba8(255, 255, 255, 46));
        }
        border.anti_alias = true;
        let stroke = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&capsule, &border, &stroke, Transform::identity(), None);
    }

    // 2. Subtle top liquid-glass caustic highlight arc
    if w >= 24.0 {
        let mut pb = PathBuilder::new();
        pb.move_to(w * 0.28, 3.0);
        pb.quad_to(w * 0.5, 1.2, w * 0.72, 3.0);
        if let Some(caustic) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(255, 255, 255, 84));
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

    // 4. Delicate glass hairline divider + minimal MCP readiness dot at bottom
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
            [0x38, 0xBD, 0xF8, 0xFF] // Ice Cyan when swarm active
        } else if connected {
            [0x34, 0xD3, 0x99, 0xFF] // Mint Emerald when Antigravity MCP ready
        } else {
            [0x94, 0xA3, 0xB8, 0xFF] // Calm slate when not yet connected
        };
        fill_circle(pixmap, cx, dot_y, 5.2, rgba_alpha(dot_rgb, 0.20));
        fill_circle(pixmap, cx, dot_y, 2.7, rgba_alpha(dot_rgb, 0.92));
    }
}

/// Render a single cursor slot inside the right-side capsule.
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

    // Subtle frosted circular slot recess
    fill_circle(pixmap, cx, cy, 13.0, Color::from_rgba8(255, 255, 255, 10));

    if is_docked {
        // Gentle idle breathing glow halo behind the resting mini-cursor
        fill_circle(pixmap, cx, cy, 11.2, rgba_alpha(rgba, 0.14 * breath));
        fill_circle(pixmap, cx, cy, 6.8, rgba_alpha(rgba, 0.18 * breath));

        // Subtle glass slot rim
        stroke_circle(
            pixmap,
            cx,
            cy,
            13.0,
            0.85,
            Color::from_rgba8(255, 255, 255, 20),
        );

        // Sleek resting mini-cursor pointer centered inside the slot
        let mini_scale = 0.56_f32;
        if let Some(pointer) = build_pointer_path(mini_scale) {
            let xform = Transform::from_translate(cx - 3.4, cy - 5.4);

            // Soft drop shadow
            let mut shadow = Paint::default();
            shadow.set_color(Color::from_rgba8(0, 0, 0, 88));
            shadow.anti_alias = true;
            pixmap.fill_path(
                &pointer,
                &shadow,
                FillRule::Winding,
                Transform::from_translate(cx - 2.8, cy - 4.6),
                None,
            );

            // Accent-tinted liquid glass fill
            let mut fill = Paint::default();
            fill.set_color(rgba_alpha(rgba, 0.88 * breath));
            fill.anti_alias = true;
            pixmap.fill_path(&pointer, &fill, FillRule::Winding, xform, None);

            // Crisp white hairline outline
            let mut rim = Paint::default();
            rim.set_color(Color::from_rgba8(255, 255, 255, (220.0 * breath) as u8));
            rim.anti_alias = true;
            let st = Stroke {
                width: 1.0,
                line_join: LineJoin::Round,
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(&pointer, &rim, &st, xform, None);
        }

        // Crisp 240ms glass landing shimmer when a cursor glides back home into this slot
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
            stroke_circle(
                pixmap,
                cx,
                cy,
                ring_r * 0.82,
                1.4,
                rgba_alpha(rgba, 0.85 * fade),
            );
        }
    } else {
        // Out working on screen: dim to a clean hollow indicator ring + faint center pinpoint
        stroke_circle(pixmap, cx, cy, 8.2, 1.35, rgba_alpha(rgba, 0.56));
        stroke_circle(
            pixmap,
            cx,
            cy,
            13.0,
            0.85,
            rgba_alpha(rgba, 0.22),
        );
        fill_circle(pixmap, cx, cy, 2.0, rgba_alpha(rgba, 0.44));
    }
}

/// Render the Minimal Liquid Glass Status Popover (`260 × 256`) that opens to the left of the dock.
pub fn render_popover_frame(pixmap: &mut Pixmap, state: &PopoverState) {
    pixmap.fill(Color::TRANSPARENT);

    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let card_radius = 16.0_f32;

    // 1. Dark obsidian frosted glass card body
    if let Some(card) = rounded_rect_path(0.5, 0.5, w - 1.0, h - 1.0, card_radius) {
        let mut fill = Paint::default();
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(0.0, h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(22, 26, 38, 232)),
                GradientStop::new(0.45, Color::from_rgba8(14, 16, 22, 226)),
                GradientStop::new(1.0, Color::from_rgba8(11, 13, 18, 234)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            fill.shader = grad;
        } else {
            fill.set_color(Color::from_rgba8(14, 16, 22, 228));
        }
        fill.anti_alias = true;
        pixmap.fill_path(&card, &fill, FillRule::Winding, Transform::identity(), None);

        // Specular 1px glass border
        let mut border = Paint::default();
        border.set_color(Color::from_rgba8(255, 255, 255, 52));
        border.anti_alias = true;
        let st = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&card, &border, &st, Transform::identity(), None);
    }

    // Subtle top caustic highlight line
    let mut top_pb = PathBuilder::new();
    top_pb.move_to(card_radius + 4.0, 1.5);
    top_pb.line_to(w - card_radius - 4.0, 1.5);
    if let Some(sheen) = top_pb.finish() {
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(255, 255, 255, 62));
        let st = Stroke {
            width: 1.0,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&sheen, &p, &st, Transform::identity(), None);
    }

    // 2. Header: "Aether" title + live MCP status pill
    draw_text(
        pixmap,
        16.0,
        18.0,
        "Aether",
        1.32,
        Color::from_rgba8(246, 249, 255, 248),
    );

    let pill_scale = 0.88_f32;
    let pill_label = truncate_with_ellipsis(&state.status_pill_text, 128.0, pill_scale);
    let (tw, th) = measure_text(&pill_label, pill_scale);
    let pill_w = tw + 24.0;
    let pill_h = 22.0_f32;
    let pill_x = w - 14.0 - pill_w;
    let pill_y = 15.0_f32;

    let status_rgb = if state.antigravity_connected {
        [0x34, 0xD3, 0x99, 0xFF] // Mint Emerald
    } else {
        [0xFB, 0xBF, 0x24, 0xFF] // Warm Amber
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

    fill_circle(
        pixmap,
        pill_x + 9.0,
        pill_y + pill_h * 0.5,
        2.7,
        rgba_alpha(status_rgb, 0.96),
    );
    draw_text(
        pixmap,
        pill_x + 16.0,
        pill_y + (pill_h - th) * 0.5 + 0.5,
        &pill_label,
        pill_scale,
        Color::from_rgba8(236, 244, 252, 238),
    );

    // Subtle divider under header (with optional compact feedback line)
    if let Some(ref fb) = state.feedback_line {
        let clipped = truncate_with_ellipsis(fb, w - 32.0, 0.88);
        draw_text(
            pixmap,
            16.0,
            48.0,
            &clipped,
            0.88,
            Color::from_rgba8(148, 210, 248, 224),
        );
    } else {
        let mut div_pb = PathBuilder::new();
        div_pb.move_to(14.0, 54.0);
        div_pb.line_to(w - 14.0, 54.0);
        if let Some(line) = div_pb.finish() {
            let mut p = Paint::default();
            p.set_color(Color::from_rgba8(255, 255, 255, 22));
            let st = Stroke {
                width: 1.0,
                ..Stroke::default()
            };
            pixmap.stroke_path(&line, &p, &st, Transform::identity(), None);
        }
    }

    // 3. Four minimal frosted glass buttons
    for btn in popover_button_rects() {
        let hovered = state.hovered_button == Some(btn.action);
        let Some(rect_path) = rounded_rect_path(btn.x, btn.y, btn.w, btn.h, 10.0) else {
            continue;
        };

        let (bg_col, border_col, text_col) = if btn.is_danger {
            if hovered {
                (
                    Color::from_rgba8(251, 113, 133, 52),
                    Color::from_rgba8(251, 113, 133, 115),
                    Color::from_rgba8(255, 218, 224, 248),
                )
            } else {
                (
                    Color::from_rgba8(255, 255, 255, 11),
                    Color::from_rgba8(255, 255, 255, 26),
                    Color::from_rgba8(232, 180, 188, 232),
                )
            }
        } else if btn.action == PopoverAction::ConnectAntigravity && !state.antigravity_connected {
            if hovered {
                (
                    Color::from_rgba8(56, 189, 248, 66),
                    Color::from_rgba8(56, 189, 248, 150),
                    Color::from_rgba8(255, 255, 255, 252),
                )
            } else {
                (
                    Color::from_rgba8(56, 189, 248, 34),
                    Color::from_rgba8(56, 189, 248, 92),
                    Color::from_rgba8(242, 248, 255, 248),
                )
            }
        } else if hovered {
            (
                Color::from_rgba8(255, 255, 255, 32),
                Color::from_rgba8(255, 255, 255, 86),
                Color::from_rgba8(255, 255, 255, 252),
            )
        } else {
            (
                Color::from_rgba8(255, 255, 255, 15),
                Color::from_rgba8(255, 255, 255, 34),
                Color::from_rgba8(236, 241, 250, 238),
            )
        };

        let mut bf = Paint::default();
        bf.set_color(bg_col);
        bf.anti_alias = true;
        pixmap.fill_path(&rect_path, &bf, FillRule::Winding, Transform::identity(), None);

        let mut br = Paint::default();
        br.set_color(border_col);
        br.anti_alias = true;
        let st = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&rect_path, &br, &st, Transform::identity(), None);

        draw_text_centered(
            pixmap,
            btn.x + btn.w * 0.5,
            btn.y + btn.h * 0.5 + 0.5,
            btn.label,
            1.02,
            text_col,
        );
    }
}

/// Launch a snappy 1.5s 5-cursor Higgsfield visual physics burst out of the right-side dock
/// and straight back in so the user can verify 120fps Liquid Glass & click-through instantly.
///
/// Strictly visual-only (never injects OS mouse clicks into user applications).
pub fn launch_test_burst(
    physics: SharedPhysics,
    wake_fn: Arc<dyn Fn() + Send + Sync + 'static>,
) {
    let _ = thread::Builder::new()
        .name("aether-test-burst".to_string())
        .spawn(move || {
            let (sw, sh) = {
                let guard = physics.lock().unwrap_or_else(|e| e.into_inner());
                guard.screen_size()
            };
            let w = sw as f32;
            let h = sh as f32;

            let wave1: [(usize, &str, CursorRole, f32, f32, &str); 5] = [
                (0, "Navigator", CursorRole::Navigator, 0.24, 0.28, "scan workspace"),
                (1, "Drums", CursorRole::Worker, 0.46, 0.24, "writing hats"),
                (2, "Chords", CursorRole::Worker, 0.64, 0.36, "voicing minor 9"),
                (3, "Melody", CursorRole::Specialist, 0.36, 0.62, "top-line hook"),
                (4, "808 Bass", CursorRole::Worker, 0.60, 0.68, "locking sub"),
            ];

            {
                let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
                for (slot, name, role, nx, ny, lbl) in wave1 {
                    eng.launch_cursor(
                        slot,
                        w * nx,
                        h * ny,
                        role,
                        Some(name),
                        None,
                        Some(lbl),
                    );
                }
                eng.add_annotation(AnnotationMark {
                    id: "burst-ring".to_string(),
                    kind: AnnotationKind::Ring,
                    x: 460.0,
                    y: 440.0,
                    w: 62.0,
                    h: 62.0,
                    text: "120fps Click-Through".to_string(),
                    color_hex: "#38BDF8".to_string(),
                    ttl_ms: 1150,
                    raw_px: false,
                });
            }
            wake_fn();

            thread::sleep(Duration::from_millis(340));

            // Mid-burst synchronized glides + crisp dual-ring liquid shockwaves
            let wave2: [(usize, f32, f32, &str); 5] = [
                (0, 0.30, 0.44, "focus panel"),
                (1, 0.52, 0.38, "accent snare"),
                (2, 0.56, 0.52, "strum chords"),
                (3, 0.44, 0.54, "arp shimmer"),
                (4, 0.68, 0.58, "glide slide"),
            ];
            {
                let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
                for (slot, nx, ny, lbl) in wave2 {
                    eng.move_cursor_to(slot, w * nx, h * ny, Some(lbl));
                }
            }
            wake_fn();

            thread::sleep(Duration::from_millis(260));
            for (slot, nx, ny, lbl) in wave2 {
                {
                    let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
                    eng.trigger_click(slot, Some((w * nx, h * ny)), Some(lbl));
                }
                wake_fn();
                thread::sleep(Duration::from_millis(55));
            }

            thread::sleep(Duration::from_millis(360));

            // Snap all 5 cursors cleanly back into their exact right-side dock slots (0.12s arc + 240ms shimmer)
            {
                let mut eng = physics.lock().unwrap_or_else(|e| e.into_inner());
                eng.recall_all_to_dock();
            }
            wake_fn();
        });
}

// ---------------------------------------------------------------------------
// Cross-Platform RightCursorDock Controller
// ---------------------------------------------------------------------------

/// High-level right-side Liquid Glass dock + Minimal Status Popover state holder.
pub struct RightCursorDock {
    geometry: DockGeometry,
    dock_pixmap: Pixmap,
    popover_pixmap: Pixmap,
    popover_state: PopoverState,
    popover_visible: bool,
    dock_visible: bool,
}

impl RightCursorDock {
    /// Construct a `RightCursorDock` pinned to the right edge of `(work_left, work_top, work_w, work_h)`.
    pub fn new(work_left: i32, work_top: i32, work_w: i32, work_h: i32) -> Self {
        let geometry = compute_dock_geometry(work_left, work_top, work_w, work_h);
        let dock_pixmap = Pixmap::new(DOCK_WIDTH, DOCK_HEIGHT)
            .expect("valid dock pixmap dimensions");
        let popover_pixmap = Pixmap::new(POPOVER_WIDTH, POPOVER_HEIGHT)
            .expect("valid popover pixmap dimensions");
        Self {
            geometry,
            dock_pixmap,
            popover_pixmap,
            popover_state: PopoverState::default(),
            popover_visible: false,
            dock_visible: true,
        }
    }

    #[inline]
    pub fn geometry(&self) -> DockGeometry {
        self.geometry
    }

    /// Exact screen pixel centers `(x, y)` of all `MAX_CURSORS` dock slots.
    pub fn slot_anchors(&self) -> Vec<(f32, f32)> {
        self.geometry.slot_anchors()
    }

    /// Sync this dock's exact slot pixel anchors into `SharedPhysics`.
    pub fn sync_anchors(&self, physics: &SharedPhysics) {
        sync_dock_anchors_to_physics(physics, &self.geometry);
    }

    /// Render the right-side capsule pixmap for `frame` and return premultiplied RGBA bytes.
    pub fn render_dock(&mut self, frame: &OverlayFrame) -> &[u8] {
        render_dock_frame(
            &mut self.dock_pixmap,
            frame,
            Some(self.popover_state.antigravity_connected),
        );
        self.dock_pixmap.data()
    }

    /// Render the minimal status popover pixmap and return premultiplied RGBA bytes.
    pub fn render_popover(&mut self) -> &[u8] {
        render_popover_frame(&mut self.popover_pixmap, &self.popover_state);
        self.popover_pixmap.data()
    }

    #[inline]
    pub fn dock_pixmap(&self) -> &Pixmap {
        &self.dock_pixmap
    }

    #[inline]
    pub fn popover_pixmap(&self) -> &Pixmap {
        &self.popover_pixmap
    }

    #[inline]
    pub fn popover_state(&self) -> &PopoverState {
        &self.popover_state
    }

    #[inline]
    pub fn popover_state_mut(&mut self) -> &mut PopoverState {
        &mut self.popover_state
    }

    #[inline]
    pub fn is_popover_visible(&self) -> bool {
        self.popover_visible
    }

    pub fn set_popover_visible(&mut self, visible: bool) {
        if visible {
            self.popover_state.refresh_connection_status();
        }
        self.popover_visible = visible;
    }

    pub fn toggle_popover(&mut self) -> bool {
        let next = !self.popover_visible;
        self.set_popover_visible(next);
        next
    }

    #[inline]
    pub fn is_dock_visible(&self) -> bool {
        self.dock_visible
    }

    pub fn set_dock_visible(&mut self, visible: bool) {
        self.dock_visible = visible;
    }

    /// Execute one of the 4 minimal popover button actions. Returns `true` if Quit was requested.
    pub fn execute_popover_action(
        &mut self,
        action: PopoverAction,
        physics: &SharedPhysics,
        wake_fn: Arc<dyn Fn() + Send + Sync + 'static>,
        on_quit: &Arc<dyn Fn() + Send + Sync + 'static>,
    ) -> bool {
        match action {
            PopoverAction::ConnectAntigravity => {
                match crate::installer::connect_antigravity(None) {
                    Ok(_) => {
                        self.popover_state.antigravity_connected = true;
                        self.popover_state.status_pill_text = "Connected ✓".to_string();
                        self.popover_state.feedback_line =
                            Some("Antigravity MCP + SKILL ready ✓".to_string());
                    }
                    Err(err) => {
                        self.popover_state.feedback_line = Some(format!("Error: {err}"));
                    }
                }
                false
            }
            PopoverAction::InstallFlBridge => {
                match crate::fl_studio::install_fl_scripts(None) {
                    Ok(_) => {
                        self.popover_state.feedback_line =
                            Some("FL Studio bridge installed ✓".to_string());
                    }
                    Err(err) => {
                        self.popover_state.feedback_line = Some(format!("FL Bridge: {err}"));
                    }
                }
                false
            }
            PopoverAction::TestBurst => {
                self.popover_state.feedback_line =
                    Some("120fps 5-cursor burst running…".to_string());
                launch_test_burst(Arc::clone(physics), wake_fn);
                false
            }
            PopoverAction::QuitAether => {
                on_quit();
                true
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Native Windows 11 DWM Acrylic Dock + Popover + System Tray + 120fps Loop
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win32_glass {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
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
        BeginPaint, BitBlt, CreateBitmap, DeleteObject, EndPaint, InvalidateRect, PAINTSTRUCT,
        SRCCOPY,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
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
        SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
        TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WA_INACTIVE,
        WDA_EXCLUDEFROMCAPTURE, WM_ACTIVATE, WM_APP,
        WM_CONTEXTMENU, WM_ERASEBKGND, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP,
        WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    use super::{
        hit_test_popover_button, launch_test_burst, PopoverAction, RightCursorDock, DOCK_HEIGHT,
        DOCK_WIDTH, POPOVER_HEIGHT, POPOVER_WIDTH,
    };
    use crate::physics::{OverlayFrame, SharedPhysics};
    use crate::platform::hooks::KillSwitch;
    use crate::platform::overlay::{
        build_pointer_path, copy_rgba_to_bgra, rounded_rect_path, LayeredSurface,
        MultiCursorOverlay,
    };

    const WM_APP_WAKE: u32 = WM_APP + 1;
    const WM_APP_TOGGLE_POPOVER: u32 = WM_APP + 2;
    const WM_APP_HIDE_OVERLAY: u32 = WM_APP + 3;
    const WM_APP_SET_DOCK_VISIBLE: u32 = WM_APP + 4;
    const WM_APP_TEST_BURST: u32 = WM_APP + 5;
    const WM_APP_SHUTDOWN: u32 = WM_APP + 6;
    const WM_APP_TRAY: u32 = WM_APP + 20;

    const TIMER_FAST_120HZ: usize = 1;
    const TRAY_UID: u32 = 0xAE74;

    const MENU_TOGGLE_STATUS: u32 = 1001;
    const MENU_CONNECT_ANTIGRAVITY: u32 = 1002;
    const MENU_QUIT_AETHER: u32 = 1003;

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

            // Windows 11 native Acrylic transient backdrop (`DWMSBT_TRANSIENTWINDOW = 3`)
            let backdrop = DWMSBT_TRANSIENTWINDOW;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&backdrop as *const _) as *const c_void,
                size_of::<i32>() as u32,
            );

            // Extend glass frame over entire client area so per-pixel alpha reveals live Acrylic
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

            // Best-effort capture exclusion so AI screenshots never see Aether's own dock/popover
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
    }

    /// Generate a crisp 32×32 obsidian + Ice Cyan Aether tray icon directly in memory.
    fn create_aether_tray_icon() -> Option<HICON> {
        let size = 32u32;
        let mut pm = Pixmap::new(size, size)?;
        if let Some(bg) = rounded_rect_path(2.0, 2.0, 28.0, 28.0, 8.0) {
            let mut paint = Paint::default();
            paint.set_color(Color::from_rgba8(14, 16, 22, 245));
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
            let color_bmp = CreateBitmap(
                size as i32,
                size as i32,
                1,
                32,
                Some(bgra.as_ptr() as *const c_void),
            );
            let mask_bytes = vec![0u8; ((size * size) / 8) as usize];
            let mask_bmp = CreateBitmap(
                size as i32,
                size as i32,
                1,
                1,
                Some(mask_bytes.as_ptr() as *const c_void),
            );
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
        shutdown_requested: AtomicBool,
        dock_hwnd_raw: Mutex<isize>,
        ui_thread_id: AtomicU32,
        slot_anchors: Mutex<Vec<(f32, f32)>>,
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
    }

    struct UiThreadState {
        physics: SharedPhysics,
        on_quit: Arc<dyn Fn() + Send + Sync + 'static>,
        shared: Arc<SharedVisibility>,
        dock: RightCursorDock,
        overlay: MultiCursorOverlay,
        dock_hwnd: HWND,
        popover_hwnd: HWND,
        dock_surface: LayeredSurface,
        popover_surface: LayeredSurface,
        work_rect: RECT,
        timer_running: bool,
        last_tick: Instant,
        tray_icon: Option<HICON>,
        tray_added: bool,
        tracking_popover_mouse: bool,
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

        fn repaint_dock_with(&mut self, frame: &OverlayFrame) {
            let rgba = self.dock.render_dock(frame);
            copy_rgba_to_bgra(rgba, self.dock_surface.bgra_slice_mut());
            unsafe {
                let _ = InvalidateRect(self.dock_hwnd, None, BOOL(0));
            }
        }

        fn repaint_popover(&mut self) {
            let rgba = self.dock.render_popover();
            copy_rgba_to_bgra(rgba, self.popover_surface.bgra_slice_mut());
            unsafe {
                let _ = InvalidateRect(self.popover_hwnd, None, BOOL(0));
            }
        }

        fn show_popover(&mut self, visible: bool) {
            self.dock.set_popover_visible(visible);
            self.shared.popover_visible.store(visible, Ordering::SeqCst);
            if visible {
                self.repaint_popover();
                let (px, py, pw, ph) = self
                    .dock
                    .geometry()
                    .popover_rect(self.work_rect.top, self.work_rect.bottom);
                unsafe {
                    let _ = SetWindowPos(
                        self.popover_hwnd,
                        HWND_TOPMOST,
                        px,
                        py,
                        pw as i32,
                        ph as i32,
                        SWP_SHOWWINDOW,
                    );
                    let _ = ShowWindow(self.popover_hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(self.popover_hwnd);
                }
            } else {
                self.dock.popover_state_mut().hovered_button = None;
                unsafe {
                    let _ = ShowWindow(self.popover_hwnd, SW_HIDE);
                }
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

            // CRITICAL: overlay.present_frame IMMEDIATELY calls SW_HIDE when !frame.has_active_motion
            self.overlay.present_frame(&frame);
            self.shared
                .overlay_visible
                .store(self.overlay.is_visible(), Ordering::SeqCst);

            self.repaint_dock_with(&frame);

            // 0.0% idle CPU guarantee: stop 120Hz timer the instant motion & shimmer finish!
            if completely_idle {
                self.stop_120hz_timer();
            }
        }

        fn show_context_menu(&mut self) {
            unsafe {
                let Ok(menu) = CreatePopupMenu() else {
                    return;
                };
                let item_toggle = wide_null("Toggle Status");
                let item_connect = wide_null("Connect Antigravity");
                let item_quit = wide_null("Quit Aether");

                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    MENU_TOGGLE_STATUS as usize,
                    PCWSTR(item_toggle.as_ptr()),
                );
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    MENU_CONNECT_ANTIGRAVITY as usize,
                    PCWSTR(item_connect.as_ptr()),
                );
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    MENU_QUIT_AETHER as usize,
                    PCWSTR(item_quit.as_ptr()),
                );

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
                    MENU_CONNECT_ANTIGRAVITY => {
                        let wake = self.make_wake_fn();
                        let _ = self.dock.execute_popover_action(
                            PopoverAction::ConnectAntigravity,
                            &self.physics,
                            wake,
                            &self.on_quit,
                        );
                        if self.dock.is_popover_visible() {
                            self.repaint_popover();
                        }
                        let snap = self
                            .physics
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .snapshot_frame();
                        self.repaint_dock_with(&snap);
                    }
                    MENU_QUIT_AETHER => {
                        self.request_quit();
                    }
                    _ => {}
                }
            }
        }

        fn make_wake_fn(&self) -> Arc<dyn Fn() + Send + Sync + 'static> {
            let shared = Arc::clone(&self.shared);
            Arc::new(move || {
                shared.post_to_dock(WM_APP_WAKE, 0, 0);
            })
        }

        fn request_quit(&mut self) {
            self.shared.shutdown_requested.store(true, Ordering::SeqCst);
            self.stop_120hz_timer();
            self.overlay.hide_immediately();
            self.shared.overlay_visible.store(false, Ordering::SeqCst);
            (self.on_quit)();
            unsafe {
                PostQuitMessage(0);
            }
        }

        fn install_tray(&mut self) {
            let icon = create_aether_tray_icon().or_else(|| unsafe {
                LoadIconW(HINSTANCE::default(), IDI_APPLICATION).ok()
            });
            let Some(hicon) = icon else {
                return;
            };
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
            let tip: Vec<u16> = "Aether — 120fps Liquid Glass Engine"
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
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.is_invalid() {
                        let _ = BitBlt(
                            hdc,
                            0,
                            0,
                            DOCK_WIDTH as i32,
                            DOCK_HEIGHT as i32,
                            st.dock_surface.mem_dc,
                            0,
                            0,
                            SRCCOPY,
                        );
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
                WM_APP_TEST_BURST => {
                    let wake = st.make_wake_fn();
                    launch_test_burst(Arc::clone(&st.physics), wake);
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
                    let tray_event = (lparam.0 & 0xFFFF) as u32;
                    if tray_event == WM_LBUTTONUP {
                        let next = !st.dock.is_popover_visible();
                        st.show_popover(next);
                    } else if tray_event == WM_RBUTTONUP || tray_event == WM_CONTEXTMENU {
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
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.is_invalid() {
                        let _ = BitBlt(
                            hdc,
                            0,
                            0,
                            POPOVER_WIDTH as i32,
                            POPOVER_HEIGHT as i32,
                            st.popover_surface.mem_dc,
                            0,
                            0,
                            SRCCOPY,
                        );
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
                WM_LBUTTONUP => {
                    let mx = (lparam.0 & 0xFFFF) as i16 as f32;
                    let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                    if let Some(action) = hit_test_popover_button(mx, my) {
                        let wake = st.make_wake_fn();
                        let should_quit = st.dock.execute_popover_action(
                            action,
                            &st.physics,
                            wake,
                            &st.on_quit,
                        );
                        if should_quit {
                            st.request_quit();
                        } else {
                            st.repaint_popover();
                            let snap = st
                                .physics
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .snapshot_frame();
                            st.repaint_dock_with(&snap);
                        }
                    }
                    return LRESULT(0);
                }
                WM_ACTIVATE => {
                    if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                        st.show_popover(false);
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
        /// Spawn the dedicated Win32 GUI thread hosting:
        /// - Fullscreen click-through `MultiCursorOverlay` (starts `SW_HIDE`, 120fps when active)
        /// - Right-side Windows 11 DWM Acrylic `RightCursorDock` capsule (`50px` wide)
        /// - Minimal Liquid Glass Status Popover (`260px` wide)
        /// - Native System Tray icon (`Shell_NotifyIconW`)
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
                shutdown_requested: AtomicBool::new(false),
                dock_hwnd_raw: Mutex::new(0),
                ui_thread_id: AtomicU32::new(0),
                slot_anchors: Mutex::new(init_geom.slot_anchors()),
            });

            // Wire <1ms hardware Esc ×2 kill switch to immediately hide overlay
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

        /// Wake the 120Hz render loop immediately whenever new cursor motion/annotations start.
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

        pub fn trigger_test_burst(&self) {
            self.shared.post_to_dock(WM_APP_TEST_BURST, 0, 0);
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
                    let _ = jh.join();
                }
            }
        }

        /// Invoke quit callback cleanly (used in tests and programmatic quit).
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
            shared.ui_thread_id.store(GetCurrentThreadId(), Ordering::SeqCst);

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

            let overlay = match MultiCursorOverlay::new(screen_w, screen_h) {
                Ok(ov) => ov,
                Err(err) => {
                    tracing::error!("Failed to create Win32 MultiCursorOverlay: {err}");
                    return;
                }
            };

            let Ok(hmodule) = GetModuleHandleW(PCWSTR::null()) else {
                tracing::error!("GetModuleHandleW failed in win32 glass thread");
                return;
            };
            let hinstance = HINSTANCE(hmodule.0);

            let dock_class = wide_null("AetherLiquidDockClass");
            let dock_wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(dock_wnd_proc),
                hInstance: hinstance,
                hCursor: LoadCursorW(HINSTANCE::default(), IDC_HAND).unwrap_or_default(),
                lpszClassName: PCWSTR(dock_class.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassExW(&dock_wc);

            let pop_class = wide_null("AetherLiquidPopoverClass");
            let pop_wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(popover_wnd_proc),
                hInstance: hinstance,
                hCursor: LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(pop_class.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassExW(&pop_wc);

            let geom = dock.geometry();
            let dock_title = wide_null("Aether Dock");
            let Ok(dock_hwnd) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(dock_class.as_ptr()),
                PCWSTR(dock_title.as_ptr()),
                WS_POPUP,
                geom.left,
                geom.top,
                geom.width as i32,
                geom.height as i32,
                HWND::default(),
                HMENU::default(),
                hinstance,
                None,
            ) else {
                tracing::error!("CreateWindowExW(dock) failed");
                return;
            };

            let (px, py, pw, ph) = geom.popover_rect(work_rect.top, work_rect.bottom);
            let pop_title = wide_null("Aether Status");
            let Ok(popover_hwnd) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                PCWSTR(pop_class.as_ptr()),
                PCWSTR(pop_title.as_ptr()),
                WS_POPUP,
                px,
                py,
                pw as i32,
                ph as i32,
                dock_hwnd,
                HMENU::default(),
                hinstance,
                None,
            ) else {
                let _ = DestroyWindow(dock_hwnd);
                tracing::error!("CreateWindowExW(popover) failed");
                return;
            };

            // Apply native Windows 11 DWM Acrylic + rounded corners to BOTH dock & popover
            apply_win11_acrylic_glass(dock_hwnd);
            apply_win11_acrylic_glass(popover_hwnd);

            let (Ok(dock_surface), Ok(popover_surface)) = (
                LayeredSurface::new(DOCK_WIDTH, DOCK_HEIGHT),
                LayeredSurface::new(POPOVER_WIDTH, POPOVER_HEIGHT),
            ) else {
                let _ = DestroyWindow(popover_hwnd);
                let _ = DestroyWindow(dock_hwnd);
                tracing::error!("Failed to allocate dock/popover DIB surfaces");
                return;
            };

            let mut state = Box::new(UiThreadState {
                physics: Arc::clone(&physics),
                on_quit,
                shared: Arc::clone(&shared),
                dock,
                overlay,
                dock_hwnd,
                popover_hwnd,
                dock_surface,
                popover_surface,
                work_rect,
                timer_running: false,
                last_tick: Instant::now(),
                tray_icon: None,
                tray_added: false,
                tracking_popover_mouse: false,
            });

            let state_ptr: *mut UiThreadState = &mut *state;
            SetWindowLongPtrW(dock_hwnd, GWLP_USERDATA, state_ptr as isize);
            SetWindowLongPtrW(popover_hwnd, GWLP_USERDATA, state_ptr as isize);
            *shared.dock_hwnd_raw.lock().unwrap_or_else(|e| e.into_inner()) = dock_hwnd.0 as isize;

            state.install_tray();

            // Paint initial idle resting state of right-side dock & show without stealing focus
            let initial_frame = physics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot_frame();
            state.repaint_dock_with(&initial_frame);
            state.repaint_popover();
            let _ = ShowWindow(dock_hwnd, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(popover_hwnd, SW_HIDE);
            let _ = ready_tx.send(());

            if !shared.shutdown_requested.load(Ordering::SeqCst) {
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            // Clean teardown
            state.stop_120hz_timer();
            state.remove_tray();
            *shared.dock_hwnd_raw.lock().unwrap_or_else(|e| e.into_inner()) = 0;
            SetWindowLongPtrW(dock_hwnd, GWLP_USERDATA, 0);
            SetWindowLongPtrW(popover_hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(popover_hwnd);
            let _ = DestroyWindow(dock_hwnd);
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

    use super::{launch_test_burst, RightCursorDock};
    use crate::physics::SharedPhysics;
    use crate::platform::hooks::KillSwitch;
    use crate::platform::overlay::MultiCursorOverlay;

    struct HeadlessState {
        dock: RightCursorDock,
        overlay: MultiCursorOverlay,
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
        shutdown_flag: Arc<AtomicBool>,
    }

    impl GlassEngineHandle {
        /// Spawn the headless Liquid Glass dock + click-through overlay state machine.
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
            let overlay =
                MultiCursorOverlay::new(sw, sh).expect("headless overlay pixmap allocation");

            let overlay_visible = Arc::new(AtomicBool::new(false));
            let dock_visible = Arc::new(AtomicBool::new(true));
            let popover_visible = Arc::new(AtomicBool::new(false));
            let shutdown_flag = Arc::new(AtomicBool::new(false));

            let state = Arc::new(Mutex::new(HeadlessState {
                dock,
                overlay,
                on_quit,
            }));

            // Wire Esc ×2 kill switch to immediately hide overlay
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
                shutdown_flag,
            }
        }

        /// Snapshot physics and update headless overlay/dock visibility & buffers immediately.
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
                self.overlay_visible
                    .store(st.overlay.is_visible(), Ordering::SeqCst);
            }
        }

        pub fn set_dock_visible(&self, visible: bool) {
            self.dock_visible.store(visible, Ordering::SeqCst);
            if let Ok(mut st) = self.state.lock() {
                st.dock.set_dock_visible(visible);
                if !visible {
                    st.dock.set_popover_visible(false);
                    self.popover_visible.store(false, Ordering::SeqCst);
                }
            }
        }

        pub fn toggle_popover(&self) {
            if let Ok(mut st) = self.state.lock() {
                let next = st.dock.toggle_popover();
                if next {
                    let _ = st.dock.render_popover();
                }
                self.popover_visible.store(next, Ordering::SeqCst);
            }
        }

        pub fn trigger_test_burst(&self) {
            let handle = self.clone();
            let wake_fn: Arc<dyn Fn() + Send + Sync + 'static> = Arc::new(move || {
                handle.wake();
            });
            launch_test_burst(Arc::clone(&self.physics), wake_fn);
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

        pub fn slot_anchors(&self) -> Vec<(f32, f32)> {
            self.state
                .lock()
                .map(|st| st.dock.slot_anchors())
                .unwrap_or_default()
        }

        pub fn shutdown(&self) {
            self.shutdown_flag.store(true, Ordering::SeqCst);
            self.hide_overlay_now();
            let _ = &self.state;
        }

        /// Invoke quit callback cleanly (used in tests and popover Quit action).
        pub fn request_quit(&self) {
            self.shutdown();
            if let Ok(st) = self.state.lock() {
                (st.on_quit)();
            }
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

    use super::*;
    use crate::physics::{PhysicsEngine, FRAME_DT_120HZ};
    use crate::platform::hooks::KillSwitch;
    use crate::protocol::{CursorRole, PaceMode};

    fn count_nonzero_alpha(data: &[u8]) -> usize {
        data.chunks_exact(4).filter(|px| px[3] > 0).count()
    }

    #[test]
    fn dock_geometry_pins_flush_right_centered_and_syncs_exact_slot_anchors() {
        let geom = compute_dock_geometry(0, 0, 1920, 1080);
        assert_eq!(geom.width, DOCK_WIDTH);
        assert_eq!(geom.height, DOCK_HEIGHT);
        assert_eq!(geom.left, 1920 - DOCK_WIDTH as i32 - DOCK_EDGE_MARGIN);
        assert_eq!(geom.top, (1080 - DOCK_HEIGHT as i32) / 2);

        let anchors = geom.slot_anchors();
        assert_eq!(anchors.len(), MAX_CURSORS);
        let expected_x = geom.left as f32 + (DOCK_WIDTH as f32) * 0.5;
        for (i, &(ax, ay)) in anchors.iter().enumerate() {
            assert!((ax - expected_x).abs() < 1e-3);
            if i > 0 {
                assert!((ay - anchors[i - 1].1 - DOCK_SLOT_SPACING).abs() < 1e-3);
            }
        }

        // Sync anchors into PhysicsEngine and confirm every cursor starts at its exact dock slot
        let physics = PhysicsEngine::shared(1920, 1080, PaceMode::Fast);
        sync_dock_anchors_to_physics(&physics, &geom);
        let cursors = physics.lock().unwrap().snapshot_cursors();
        for (i, c) in cursors.iter().enumerate() {
            assert!((c.dock_x - anchors[i].0).abs() < 1e-3);
            assert!((c.dock_y - anchors[i].1).abs() < 1e-3);
        }

        // Popover opens cleanly to the left of the right-side dock
        let (px, py, pw, ph) = geom.popover_rect(0, 1080);
        assert_eq!(pw, POPOVER_WIDTH);
        assert_eq!(ph, POPOVER_HEIGHT);
        assert_eq!(px + pw as i32 + POPOVER_GAP_PX, geom.left);
        assert!(py > 0 && py + (ph as i32) < 1080);
    }

    #[test]
    fn dock_renders_resting_cursors_active_hollow_rings_and_return_shimmer() {
        let mut engine = PhysicsEngine::new(1920, 1080, PaceMode::Fast);
        let mut dock = RightCursorDock::new(0, 0, 1920, 1080);

        // 1. Resting idle frame
        let idle_frame = engine.snapshot_frame();
        let idle_px = dock.render_dock(&idle_frame).to_vec();
        assert!(count_nonzero_alpha(&idle_px) > 5000);

        // 2. Launch slot 0 out working -> dock frame changes (hollow ring replaces mini-cursor)
        engine.launch_cursor(0, 500.0, 400.0, CursorRole::Navigator, Some("Nav"), None, None);
        let active_frame = engine.tick(0.06);
        let active_px = dock.render_dock(&active_frame).to_vec();
        assert_ne!(idle_px, active_px, "Dock must visually distinguish active hollow ring vs resting cursor");

        // 3. Return slot 0 to dock -> 240ms landing shimmer renders distinct highlight
        engine.return_cursor_to_dock(0);
        let mut shimmer_frame = active_frame;
        for _ in 0..18 {
            shimmer_frame = engine.tick(FRAME_DT_120HZ);
            if shimmer_frame.has_dock_shimmer {
                break;
            }
        }
        assert!(shimmer_frame.has_dock_shimmer);
        let shimmer_px = dock.render_dock(&shimmer_frame).to_vec();
        assert_ne!(shimmer_px, idle_px, "Dock landing shimmer should visibly illuminate returning slot");
    }

    #[test]
    fn popover_renders_and_hit_tests_all_four_buttons() {
        let mut pm = Pixmap::new(POPOVER_WIDTH, POPOVER_HEIGHT).expect("popover pixmap");
        let state = PopoverState {
            antigravity_connected: true,
            status_pill_text: "Antigravity Ready".to_string(),
            feedback_line: Some("Connected ✓".to_string()),
            hovered_button: Some(PopoverAction::TestBurst),
        };
        render_popover_frame(&mut pm, &state);
        assert!(count_nonzero_alpha(pm.data()) > 10_000);

        let rects = popover_button_rects();
        assert_eq!(rects.len(), 4);
        for btn in rects {
            let cx = btn.x + btn.w * 0.5;
            let cy = btn.y + btn.h * 0.5;
            assert_eq!(hit_test_popover_button(cx, cy), Some(btn.action));
        }
        assert_eq!(hit_test_popover_button(5.0, 5.0), None);
    }

    #[test]
    fn headless_glass_engine_handle_syncs_anchors_toggles_popover_and_respects_kill_switch() {
        let wait_until = |mut pred: Box<dyn FnMut() -> bool>| -> bool {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(800);
            loop {
                if pred() {
                    return true;
                }
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        let physics = PhysicsEngine::shared(1920, 1080, PaceMode::Fast);
        let ks = KillSwitch::new();
        let quit_called = Arc::new(AtomicBool::new(false));
        let q = Arc::clone(&quit_called);
        let handle = GlassEngineHandle::spawn(
            Arc::clone(&physics),
            Arc::clone(&ks),
            Arc::new(move || q.store(true, Ordering::SeqCst)),
        );

        assert!(handle.is_dock_visible());
        assert!(!handle.is_overlay_visible());
        assert!(!handle.is_popover_visible());
        assert_eq!(handle.slot_anchors().len(), MAX_CURSORS);

        // Toggle popover
        handle.toggle_popover();
        assert!(wait_until(Box::new({
            let h = handle.clone();
            move || h.is_popover_visible()
        })));
        handle.toggle_popover();
        assert!(wait_until(Box::new({
            let h = handle.clone();
            move || !h.is_popover_visible()
        })));

        // Launch cursor -> wake() reveals overlay; Esc ×2 kill switch hides it immediately!
        physics.lock().unwrap().launch_cursor(
            0,
            600.0,
            400.0,
            CursorRole::Navigator,
            Some("Nav"),
            None,
            Some("click"),
        );
        handle.wake();
        assert!(wait_until(Box::new({
            let h = handle.clone();
            move || h.is_overlay_visible()
        })));

        ks.trip();
        assert!(wait_until(Box::new({
            let h = handle.clone();
            move || !h.is_overlay_visible()
        })));

        handle.request_quit();
        assert!(quit_called.load(Ordering::SeqCst));
    }
}
