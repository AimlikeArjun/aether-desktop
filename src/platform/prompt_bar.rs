//! Aether v4.0 Movable Floating Liquid Glass Prompt Bar (`image_5.png` fidelity).
//!
//! - Default anchor: bottom-center above the Windows 11 taskbar (`x = (screen_w - bar_w)/2`, `y = screen_h - 136`).
//! - Fully draggable anywhere on screen; drag release persists via `ConfigStore::set_prompt_bar_pos`.
//! - Luminous purple-to-cyan specular rim glow over adaptive frosted obsidian Acrylic glass.
//! - Left sparkle AI emblem (subtle active mode dot; click cycles `Skydive -> Burst -> Team`).
//! - Center editable text field (`"Ask anything..."` placeholder; live partial transcript while
//!   `VoiceState::Listening` is active; `Enter` submits `PromptSubmitRequest`).
//! - Right Voice Control mic icon (pulses concentric liquid rings driven by `listening_rms`) and
//!   outlined paper-plane Send icon (switches to inline coral `Stop` pill while active/thinking).

use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint, PathBuilder,
    Pixmap, Point, SpreadMode, Stroke, Transform,
};

use crate::config::ConfigStore;
use crate::platform::overlay::{
    draw_diagonal_shimmer_band, fill_circle, rounded_rect_path, stroke_circle,
};
use crate::platform::text::{draw_text, draw_text_centered, measure_text, truncate_with_ellipsis};
use crate::protocol::{OperatingMode, PromptSubmitRequest, VoiceState};

/// Width of the movable Liquid Glass Prompt Bar pill (pixels).
pub const PROMPT_BAR_WIDTH: u32 = 520;

/// Height of the movable Liquid Glass Prompt Bar pill (pixels).
pub const PROMPT_BAR_HEIGHT: u32 = 56;

/// Default vertical offset above the bottom edge of the screen / taskbar (pixels).
pub const PROMPT_BAR_DEFAULT_BOTTOM_OFFSET: i32 = 136;

/// Interactive regions inside the floating Prompt Bar pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptBarAction {
    /// Left sparkle / AI emblem — click cycles `Skydive -> Burst -> Team`.
    CycleMode,
    /// Center text input region — click focuses keyboard entry.
    FocusInput,
    /// Right Voice Control microphone icon — click toggles live voice.
    ToggleVoice,
    /// Right paper-plane Send icon — click submits the prompt.
    Submit,
    /// Coral inline `Stop` pill shown when cursors are active or thinking.
    Stop,
    /// Pill background / chrome — drag to reposition anywhere on screen.
    DragHandle,
}

/// Hit-test rectangle inside local Prompt Bar coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PromptBarHitRect {
    pub action: PromptBarAction,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl PromptBarHitRect {
    #[inline]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

/// Compute default bottom-center Prompt Bar coordinates on the primary work area.
pub fn default_prompt_bar_pos(
    work_left: i32,
    work_top: i32,
    work_w: i32,
    work_h: i32,
) -> (i32, i32) {
    let x = work_left + ((work_w - PROMPT_BAR_WIDTH as i32) / 2);
    let y = work_top + work_h - PROMPT_BAR_DEFAULT_BOTTOM_OFFSET;
    clamp_prompt_bar_pos(x, y, work_left, work_top, work_w, work_h)
}

/// Clamp arbitrary `(x, y)` coordinates so the Prompt Bar always stays reachable inside the work area.
pub fn clamp_prompt_bar_pos(
    x: i32,
    y: i32,
    work_left: i32,
    work_top: i32,
    work_w: i32,
    work_h: i32,
) -> (i32, i32) {
    let min_x = work_left + 8;
    let max_x = (work_left + work_w - PROMPT_BAR_WIDTH as i32 - 8).max(min_x);
    let min_y = work_top + 8;
    let max_y = (work_top + work_h - PROMPT_BAR_HEIGHT as i32 - 8).max(min_y);
    (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

/// Return hit-test rectangles for the Prompt Bar interactive controls.
pub fn prompt_bar_control_rects(show_stop: bool) -> Vec<PromptBarHitRect> {
    let w = PROMPT_BAR_WIDTH as f32;
    let h = PROMPT_BAR_HEIGHT as f32;
    let right_btn_action = if show_stop {
        PromptBarAction::Stop
    } else {
        PromptBarAction::Submit
    };
    let right_btn_w = if show_stop { 56.0 } else { 38.0 };
    let right_btn_x = w - 10.0 - right_btn_w;
    let mic_x = right_btn_x - 42.0;

    vec![
        PromptBarHitRect {
            action: PromptBarAction::CycleMode,
            x: 8.0,
            y: 6.0,
            w: 44.0,
            h: h - 12.0,
        },
        PromptBarHitRect {
            action: PromptBarAction::FocusInput,
            x: 60.0,
            y: 6.0,
            w: (mic_x - 66.0).max(60.0),
            h: h - 12.0,
        },
        PromptBarHitRect {
            action: PromptBarAction::ToggleVoice,
            x: mic_x,
            y: 8.0,
            w: 36.0,
            h: h - 16.0,
        },
        PromptBarHitRect {
            action: right_btn_action,
            x: right_btn_x,
            y: 8.0,
            w: right_btn_w,
            h: h - 16.0,
        },
    ]
}

/// Hit-test local Prompt Bar coordinates `(x, y)`.
pub fn hit_test_prompt_bar(x: f32, y: f32, show_stop: bool) -> PromptBarAction {
    for rect in prompt_bar_control_rects(show_stop) {
        if rect.contains(x, y) {
            return rect.action;
        }
    }
    PromptBarAction::DragHandle
}

/// Cross-platform state backing the movable floating Liquid Glass Prompt Bar.
#[derive(Debug, Clone)]
pub struct PromptBarState {
    pub text: String,
    pub mode: OperatingMode,
    pub voice_state: VoiceState,
    pub listening_rms: f32,
    pub thinking_shimmer: bool,
    pub thinking_shimmer_phase: f32,
    pub has_active_motion: bool,
    pub focused: bool,
    pub caret_visible: bool,
    pub visible: bool,
    pub pos: (i32, i32),
    /// Optional pre-scoped Quick Task `(id, title)` selected from the Left Quick Tasks Drawer.
    pub scoped_quick_task: Option<(String, String)>,
    pub hovered_action: Option<PromptBarAction>,
    /// Adaptive Liquid Glass background tint `[r, g, b, a]` from `sample_background_tint`.
    pub adaptive_tint: [u8; 4],
}

impl PromptBarState {
    /// Construct a new `PromptBarState` restoring persisted coordinates & mode from `config`.
    pub fn new_for_work_area(
        work_left: i32,
        work_top: i32,
        work_w: i32,
        work_h: i32,
        config: Option<&ConfigStore>,
    ) -> Self {
        let default_pos = default_prompt_bar_pos(work_left, work_top, work_w, work_h);
        let (mode, pos, visible) = match config {
            Some(cfg) => {
                let p = cfg
                    .prompt_bar_pos()
                    .map(|(x, y)| clamp_prompt_bar_pos(x, y, work_left, work_top, work_w, work_h))
                    .unwrap_or(default_pos);
                (cfg.mode(), p, cfg.prompt_bar_visible())
            }
            None => (OperatingMode::Skydive, default_pos, true),
        };
        Self {
            text: String::new(),
            mode,
            voice_state: VoiceState::Idle,
            listening_rms: 0.0,
            thinking_shimmer: false,
            thinking_shimmer_phase: 0.0,
            has_active_motion: false,
            focused: false,
            caret_visible: true,
            visible,
            pos,
            scoped_quick_task: None,
            hovered_action: None,
            adaptive_tint: [14, 16, 28, 214],
        }
    }

    /// True when the coral inline `Stop` pill should replace the paper-plane Send icon.
    #[inline]
    pub fn should_show_stop(&self) -> bool {
        self.has_active_motion || self.thinking_shimmer
    }

    /// Pre-scope the input bar to a Quick Task (e.g. YouTube / Chrome / GitHub).
    pub fn scope_quick_task(&mut self, id: impl Into<String>, title: impl Into<String>) {
        self.scoped_quick_task = Some((id.into(), title.into()));
        self.focused = true;
        self.visible = true;
    }

    /// Clear any active Quick Task scoping.
    pub fn clear_quick_task_scope(&mut self) {
        self.scoped_quick_task = None;
    }

    /// Handle a typed printable character.
    pub fn push_char(&mut self, ch: char) {
        if !ch.is_control() && self.text.len() < 1024 {
            self.text.push(ch);
        }
    }

    /// Delete the last character (Backspace).
    pub fn pop_char(&mut self) {
        self.text.pop();
    }

    /// Build a `PromptSubmitRequest` from current text (or voice partial) and clear the bar.
    pub fn take_submit_request(&mut self) -> Option<PromptSubmitRequest> {
        let trimmed = self.text.trim().to_string();
        if trimmed.is_empty() && self.scoped_quick_task.is_none() {
            return None;
        }
        let quick_task_id = self.scoped_quick_task.take().map(|(id, _)| id);
        self.text.clear();
        Some(PromptSubmitRequest {
            text: trimmed,
            mode: Some(self.mode),
            quick_task_id,
            from_voice: false,
        })
    }

    /// Effective text placeholder shown when empty.
    pub fn placeholder(&self) -> String {
        match &self.scoped_quick_task {
            Some((_, title)) => format!("Search on {title}..."),
            None => "Ask anything...".to_string(),
        }
    }

    /// Effective display RMS level combining live `VoiceState` and `PhysicsEngine`.
    #[inline]
    pub fn effective_rms(&self) -> f32 {
        self.listening_rms.max(self.voice_state.rms()).clamp(0.0, 1.0)
    }
}

/// Accent RGB for the active [`OperatingMode`] dot under the sparkle emblem.
#[inline]
fn mode_accent_rgb(mode: OperatingMode) -> [u8; 3] {
    match mode {
        OperatingMode::Skydive => [0x38, 0xBD, 0xF8], // Ice Cyan
        OperatingMode::Burst => [0xA7, 0x8B, 0xFA],   // Electric Violet
        OperatingMode::Team => [0x34, 0xD3, 0x99],    // Mint Emerald
    }
}

/// Draw the crisp 4-point AI sparkle emblem matching `image_5.png`.
fn draw_sparkle_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, color: Color, glow_rgb: [u8; 3]) {
    // Soft luminous halo behind sparkle
    fill_circle(
        pixmap,
        cx,
        cy,
        12.0,
        Color::from_rgba8(glow_rgb[0], glow_rgb[1], glow_rgb[2], 32),
    );

    // Primary 4-point concave diamond star
    let r = 8.8_f32;
    let c = 2.0_f32;
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - r);
    pb.quad_to(cx + c, cy - c, cx + r, cy);
    pb.quad_to(cx + c, cy + c, cx, cy + r);
    pb.quad_to(cx - c, cy + c, cx - r, cy);
    pb.quad_to(cx - c, cy - c, cx, cy - r);
    pb.close();

    if let Some(star) = pb.finish() {
        let mut p = Paint::default();
        p.set_color(color);
        p.anti_alias = true;
        let st = Stroke {
            width: 1.5,
            line_join: LineJoin::Round,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&star, &p, &st, Transform::identity(), None);
    }

    // Secondary mini sparkle top-right matching image_5.png
    let sx = cx + 7.2;
    let sy = cy - 6.8;
    let sr = 3.2_f32;
    let mut sp = PathBuilder::new();
    sp.move_to(sx, sy - sr);
    sp.line_to(sx, sy + sr);
    sp.move_to(sx - sr, sy);
    sp.line_to(sx + sr, sy);
    if let Some(mini) = sp.finish() {
        let mut p = Paint::default();
        p.set_color(color);
        p.anti_alias = true;
        let st = Stroke {
            width: 1.25,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&mini, &p, &st, Transform::identity(), None);
    }
}

/// Draw the vector Voice Control microphone icon with concentric `listening_rms` liquid rings.
fn draw_mic_icon(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    rms: f32,
    is_listening: bool,
    hovered: bool,
) {
    if is_listening || rms > 0.01 {
        let lv = rms.clamp(0.12, 1.0);
        stroke_circle(
            pixmap,
            cx,
            cy,
            10.5 + lv * 6.5,
            1.6,
            Color::from_rgba8(56, 189, 248, (110.0 + 115.0 * lv) as u8),
        );
        stroke_circle(
            pixmap,
            cx,
            cy,
            14.5 + lv * 9.0,
            1.1,
            Color::from_rgba8(168, 85, 247, (65.0 + 90.0 * lv) as u8),
        );
        fill_circle(
            pixmap,
            cx,
            cy,
            13.0,
            Color::from_rgba8(56, 189, 248, (32.0 + 44.0 * lv) as u8),
        );
    } else if hovered {
        fill_circle(pixmap, cx, cy, 13.5, Color::from_rgba8(255, 255, 255, 24));
    }

    let stroke_col = if is_listening {
        Color::from_rgba8(125, 211, 252, 252)
    } else if hovered {
        Color::from_rgba8(255, 255, 255, 248)
    } else {
        Color::from_rgba8(216, 224, 242, 215)
    };

    // Capsule head
    if let Some(cap) = rounded_rect_path(cx - 3.2, cy - 7.8, 6.4, 9.6, 3.2) {
        let mut p = Paint::default();
        p.set_color(stroke_col);
        p.anti_alias = true;
        if is_listening {
            let mut fill = Paint::default();
            fill.set_color(Color::from_rgba8(56, 189, 248, 120));
            fill.anti_alias = true;
            pixmap.fill_path(&cap, &fill, FillRule::Winding, Transform::identity(), None);
        }
        let st = Stroke {
            width: 1.45,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&cap, &p, &st, Transform::identity(), None);
    }

    // U-shaped mic cradle + stem + base
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 5.8, cy - 1.5);
    pb.quad_to(cx - 5.8, cy + 4.8, cx, cy + 4.8);
    pb.quad_to(cx + 5.8, cy + 4.8, cx + 5.8, cy - 1.5);
    pb.move_to(cx, cy + 4.8);
    pb.line_to(cx, cy + 7.8);
    pb.move_to(cx - 3.2, cy + 7.8);
    pb.line_to(cx + 3.2, cy + 7.8);
    if let Some(cradle) = pb.finish() {
        let mut p = Paint::default();
        p.set_color(stroke_col);
        p.anti_alias = true;
        let st = Stroke {
            width: 1.45,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&cradle, &p, &st, Transform::identity(), None);
    }
}

/// Draw the crisp outlined diagonal paper-plane Send icon matching `image_5.png`.
fn draw_paper_plane_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, hovered: bool) {
    if hovered {
        fill_circle(pixmap, cx, cy, 14.5, Color::from_rgba8(56, 189, 248, 42));
    }
    let col = if hovered {
        Color::from_rgba8(255, 255, 255, 252)
    } else {
        Color::from_rgba8(226, 234, 248, 228)
    };

    let mut pb = PathBuilder::new();
    pb.move_to(cx - 8.2, cy - 0.8);
    pb.line_to(cx + 8.0, cy - 7.4);
    pb.line_to(cx + 1.8, cy + 8.2);
    pb.line_to(cx - 1.4, cy + 1.8);
    pb.close();
    if let Some(plane) = pb.finish() {
        let mut p = Paint::default();
        p.set_color(col);
        p.anti_alias = true;
        let st = Stroke {
            width: 1.55,
            line_join: LineJoin::Round,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&plane, &p, &st, Transform::identity(), None);
    }

    // Center fold crease
    let mut crease = PathBuilder::new();
    crease.move_to(cx - 1.4, cy + 1.8);
    crease.line_to(cx + 7.6, cy - 7.0);
    if let Some(line) = crease.finish() {
        let mut p = Paint::default();
        p.set_color(col);
        p.anti_alias = true;
        let st = Stroke {
            width: 1.3,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&line, &p, &st, Transform::identity(), None);
    }
}

/// Render the ultra-sleek floating Liquid Glass Prompt Bar matching `image_5.png`!
pub fn render_prompt_bar_frame(pixmap: &mut Pixmap, state: &PromptBarState) {
    pixmap.fill(Color::TRANSPARENT);

    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let pad = 2.0_f32;
    let pw = (w - pad * 2.0).max(40.0);
    let ph = (h - pad * 2.0).max(24.0);
    let radius = ph * 0.5;
    let [tr, tg, tb, ta] = state.adaptive_tint;

    let Some(pill) = rounded_rect_path(pad, pad, pw, ph, radius) else {
        return;
    };

    // 1. Soft outer purple-to-cyan luminous rim halo (image_5.png signature glow!)
    let mut halo_paint = Paint::default();
    if let Some(grad) = LinearGradient::new(
        Point::from_xy(pad, pad),
        Point::from_xy(pad + pw, pad + ph),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(192, 132, 252, 86)),
            GradientStop::new(0.5, Color::from_rgba8(99, 102, 241, 34)),
            GradientStop::new(1.0, Color::from_rgba8(56, 189, 248, 86)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        halo_paint.shader = grad;
    } else {
        halo_paint.set_color(Color::from_rgba8(139, 92, 246, 56));
    }
    halo_paint.anti_alias = true;
    let halo_stroke = Stroke {
        width: 3.4,
        ..Stroke::default()
    };
    pixmap.stroke_path(&pill, &halo_paint, &halo_stroke, Transform::identity(), None);

    // 2. Adaptive frosted translucent obsidian body
    let mut fill = Paint::default();
    if let Some(grad) = LinearGradient::new(
        Point::from_xy(0.0, pad),
        Point::from_xy(pw, pad + ph),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(tr.saturating_add(24), tg.saturating_add(8), tb.saturating_add(36), ta)),
            GradientStop::new(0.5, Color::from_rgba8(tr, tg, tb, ta.saturating_sub(8))),
            GradientStop::new(1.0, Color::from_rgba8(tr, tg.saturating_add(14), tb.saturating_add(36), ta)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        fill.shader = grad;
    } else {
        fill.set_color(Color::from_rgba8(tr, tg, tb, ta));
    }
    fill.anti_alias = true;
    pixmap.fill_path(&pill, &fill, FillRule::Winding, Transform::identity(), None);

    // Optional clipped diagonal thinking shimmer band sweeping smoothly across the bar
    if state.thinking_shimmer {
        draw_diagonal_shimmer_band(
            pixmap,
            pad,
            pad,
            pw,
            ph,
            state.thinking_shimmer_phase,
            0.85,
        );
    }

    // Top inner caustic highlight arc clipped inside the pill
    if let Some(mut mask) = Mask::new(pixmap.width(), pixmap.height()) {
        mask.fill_path(&pill, FillRule::Winding, true, Transform::identity());
        let mut top_pb = PathBuilder::new();
        top_pb.move_to(pad + radius * 0.65, pad + 1.4);
        top_pb.line_to(pad + pw - radius * 0.65, pad + 1.4);
        if let Some(sheen) = top_pb.finish() {
            let mut sp = Paint::default();
            sp.set_color(Color::from_rgba8(255, 255, 255, 68));
            let st = Stroke {
                width: 1.0,
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(&sheen, &sp, &st, Transform::identity(), Some(&mask));
        }
    }

    // 3. Razor-sharp luminous purple-to-cyan specular border rim
    let mut border = Paint::default();
    if let Some(grad) = LinearGradient::new(
        Point::from_xy(pad, pad),
        Point::from_xy(pad + pw, pad + ph),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(216, 180, 254, 240)),
            GradientStop::new(0.28, Color::from_rgba8(148, 163, 255, 130)),
            GradientStop::new(0.68, Color::from_rgba8(125, 211, 252, 138)),
            GradientStop::new(1.0, Color::from_rgba8(56, 189, 248, 244)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        border.shader = grad;
    } else {
        border.set_color(Color::from_rgba8(192, 132, 252, 220));
    }
    border.anti_alias = true;
    let border_stroke = Stroke {
        width: 1.45,
        ..Stroke::default()
    };
    pixmap.stroke_path(&pill, &border, &border_stroke, Transform::identity(), None);

    // 4. Left sparkle / AI emblem + subtle active mode dot
    let mode_rgb = mode_accent_rgb(state.mode);
    let sparkle_hovered = state.hovered_action == Some(PromptBarAction::CycleMode);
    let sparkle_col = if sparkle_hovered {
        Color::from_rgba8(255, 255, 255, 255)
    } else {
        Color::from_rgba8(226, 200, 255, 244)
    };
    draw_sparkle_icon(pixmap, 30.0, h * 0.5 - 1.0, sparkle_col, mode_rgb);
    fill_circle(
        pixmap,
        30.0,
        h - 11.0,
        2.3,
        Color::from_rgba8(mode_rgb[0], mode_rgb[1], mode_rgb[2], 235),
    );

    // Subtle vertical divider line matching image_5.png
    let mut div_pb = PathBuilder::new();
    div_pb.move_to(54.0, 15.0);
    div_pb.line_to(54.0, h - 15.0);
    if let Some(div) = div_pb.finish() {
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(255, 255, 255, 42));
        let st = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&div, &p, &st, Transform::identity(), None);
    }

    // 5. Right controls: Mic Orb + Send (or inline coral Stop pill)
    let show_stop = state.should_show_stop();
    let right_btn_w = if show_stop { 56.0 } else { 38.0 };
    let right_btn_x = w - 10.0 - right_btn_w;
    let mic_cx = right_btn_x - 24.0;
    let cy = h * 0.5;

    let is_listening = state.voice_state.is_listening();
    let eff_rms = state.effective_rms();
    draw_mic_icon(
        pixmap,
        mic_cx,
        cy,
        eff_rms,
        is_listening,
        state.hovered_action == Some(PromptBarAction::ToggleVoice),
    );

    if show_stop {
        let stop_y = cy - 13.0;
        let stop_h = 26.0;
        let stop_hovered = state.hovered_action == Some(PromptBarAction::Stop);
        if let Some(sp) = rounded_rect_path(right_btn_x, stop_y, right_btn_w, stop_h, stop_h * 0.5)
        {
            let mut sf = Paint::default();
            sf.set_color(if stop_hovered {
                Color::from_rgba8(251, 113, 133, 210)
            } else {
                Color::from_rgba8(251, 113, 133, 152)
            });
            sf.anti_alias = true;
            pixmap.fill_path(&sp, &sf, FillRule::Winding, Transform::identity(), None);

            let mut sr = Paint::default();
            sr.set_color(Color::from_rgba8(255, 200, 210, 220));
            sr.anti_alias = true;
            let st = Stroke {
                width: 1.0,
                ..Stroke::default()
            };
            pixmap.stroke_path(&sp, &sr, &st, Transform::identity(), None);
        }
        draw_text_centered(
            pixmap,
            right_btn_x + right_btn_w * 0.5,
            cy + 0.5,
            "Stop",
            0.96,
            Color::from_rgba8(255, 248, 250, 252),
        );
    } else {
        draw_paper_plane_icon(
            pixmap,
            right_btn_x + right_btn_w * 0.5,
            cy,
            state.hovered_action == Some(PromptBarAction::Submit),
        );
    }

    // 6. Center text input ("Ask anything..." or live partial transcript during VoiceState::Listening)
    let input_x = 68.0_f32;
    let max_text_w = (mic_cx - 22.0 - input_x).max(80.0);
    let text_scale = 1.18_f32;
    let (_, th) = measure_text("Ag", text_scale);
    let text_y = (h - th) * 0.5 + 0.5;

    let (display_str, text_col, show_caret) = if let Some(partial) = state.voice_state.partial_text()
    {
        (
            partial.to_string(),
            Color::from_rgba8(186, 230, 253, 248),
            true,
        )
    } else if matches!(state.voice_state, VoiceState::Transcribing) {
        (
            "Transcribing...".to_string(),
            Color::from_rgba8(192, 132, 252, 236),
            false,
        )
    } else if !state.text.is_empty() {
        (
            state.text.clone(),
            Color::from_rgba8(246, 249, 255, 252),
            state.focused && state.caret_visible,
        )
    } else {
        (
            state.placeholder(),
            Color::from_rgba8(198, 208, 228, 178),
            state.focused && state.caret_visible,
        )
    };

    let clipped = truncate_with_ellipsis(&display_str, max_text_w, text_scale);
    draw_text(pixmap, input_x, text_y, &clipped, text_scale, text_col);

    if show_caret {
        let caret_offset = if state.text.is_empty() && state.voice_state.partial_text().is_none() {
            0.0
        } else {
            measure_text(&clipped, text_scale).0 + 2.0
        };
        let cx = (input_x + caret_offset).min(input_x + max_text_w);
        let mut pb = PathBuilder::new();
        pb.move_to(cx, cy - 8.5);
        pb.line_to(cx, cy + 8.5);
        if let Some(caret) = pb.finish() {
            let mut cp = Paint::default();
            cp.set_color(Color::from_rgba8(56, 189, 248, 235));
            let st = Stroke {
                width: 1.5,
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(&caret, &cp, &st, Transform::identity(), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AetherConfig;

    fn count_nonzero_alpha(data: &[u8]) -> usize {
        data.chunks_exact(4).filter(|px| px[3] > 0).count()
    }

    #[test]
    fn prompt_bar_geometry_defaults_bottom_center_and_clamps_drag_coords() {
        let (dx, dy) = default_prompt_bar_pos(0, 0, 1920, 1080);
        assert_eq!(dx, (1920 - PROMPT_BAR_WIDTH as i32) / 2);
        assert_eq!(dy, 1080 - PROMPT_BAR_DEFAULT_BOTTOM_OFFSET);

        // Clamp far offscreen negative/positive drag releases safely inside work area
        let (cx0, cy0) = clamp_prompt_bar_pos(-500, -200, 0, 0, 1920, 1080);
        assert_eq!((cx0, cy0), (8, 8));
        let (cx1, cy1) = clamp_prompt_bar_pos(5000, 5000, 0, 0, 1920, 1080);
        assert_eq!(
            (cx1, cy1),
            (
                1920 - PROMPT_BAR_WIDTH as i32 - 8,
                1080 - PROMPT_BAR_HEIGHT as i32 - 8
            )
        );
    }

    #[test]
    fn prompt_bar_hit_testing_and_submit_request_lifecycle() {
        assert_eq!(hit_test_prompt_bar(28.0, 28.0, false), PromptBarAction::CycleMode);
        assert_eq!(hit_test_prompt_bar(200.0, 28.0, false), PromptBarAction::FocusInput);
        assert_eq!(hit_test_prompt_bar(450.0, 28.0, false), PromptBarAction::ToggleVoice);
        assert_eq!(hit_test_prompt_bar(492.0, 28.0, false), PromptBarAction::Submit);
        assert_eq!(hit_test_prompt_bar(492.0, 28.0, true), PromptBarAction::Stop);
        assert_eq!(hit_test_prompt_bar(2.0, 2.0, false), PromptBarAction::DragHandle);

        let cfg = ConfigStore::new_in_memory(AetherConfig::default());
        let mut st = PromptBarState::new_for_work_area(0, 0, 1920, 1080, Some(&cfg));
        assert_eq!(st.mode, OperatingMode::Skydive);
        assert_eq!(st.placeholder(), "Ask anything...");

        st.scope_quick_task("youtube", "YouTube");
        assert_eq!(st.placeholder(), "Search on YouTube...");
        for ch in "lofi beats".chars() {
            st.push_char(ch);
        }
        let req = st.take_submit_request().expect("submit request");
        assert_eq!(req.text, "lofi beats");
        assert_eq!(req.mode, Some(OperatingMode::Skydive));
        assert_eq!(req.quick_task_id.as_deref(), Some("youtube"));
        assert!(!req.from_voice);
        assert!(st.text.is_empty());
        assert!(st.scoped_quick_task.is_none());
    }

    #[test]
    fn prompt_bar_renders_premultiplied_glass_voice_rings_and_stop_pill() {
        let mut st = PromptBarState::new_for_work_area(0, 0, 1920, 1080, None);
        let mut idle_pm = Pixmap::new(PROMPT_BAR_WIDTH, PROMPT_BAR_HEIGHT).unwrap();
        render_prompt_bar_frame(&mut idle_pm, &st);
        assert!(count_nonzero_alpha(idle_pm.data()) > 15_000);

        for px in idle_pm.data().chunks_exact(4) {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }

        // Active voice partial transcript + RMS rings + Stop pill + thinking shimmer
        st.voice_state = VoiceState::Listening {
            rms: 0.8,
            partial_text: "Open GitHub".to_string(),
        };
        st.listening_rms = 0.8;
        st.thinking_shimmer = true;
        st.thinking_shimmer_phase = 0.5;
        st.has_active_motion = true;

        let mut active_pm = Pixmap::new(PROMPT_BAR_WIDTH, PROMPT_BAR_HEIGHT).unwrap();
        render_prompt_bar_frame(&mut active_pm, &st);
        assert_ne!(idle_pm.data(), active_pm.data());
    }
}
