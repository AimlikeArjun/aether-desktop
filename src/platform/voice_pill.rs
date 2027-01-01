//! OpenAI Skydive-grade floating translucent Liquid Glass Live Voice Call Pill.
//!
//! Replaces the legacy v4 text Prompt Bar completely:
//! - Starts **hidden** (`visible = false`) on launch until the user enables Live Voice in Main Menu.
//! - Floats at **top-center** by default (`404×68` layered surface with `GLASS_PAD = 8px` transparent
//!   margin around a `388×52` full-stadium `radius = 26px` liquid glass pill).
//! - Left 5-bar animated liquid waveform driven by live mic `rms` + animation phase.
//! - Center streaming speech hypothesis / instant action feedback caption.
//! - Right circular Mute/Unmute mic toggle, conditional red-tinted `Stop` pill (while acting or
//!   thinking), and always-reachable `×` End Call button.
//! - Draggable anywhere on the pill body with position persisted via `ConfigStore`.

use std::time::{Duration, Instant};

use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, PathBuilder, Pixmap,
    Point, SpreadMode, Stroke, Transform,
};

use crate::platform::overlay::{
    draw_diagonal_shimmer_band, draw_translucent_liquid_glass, fill_circle, rounded_rect_path,
    GLASS_PAD,
};
use crate::platform::text::{draw_text, measure_text, truncate_with_ellipsis};
use crate::protocol::VoiceState;

/// Total layered surface width including `GLASS_PAD` transparent margin on both sides.
pub const VOICE_PILL_WIDTH: u32 = 404;

/// Total layered surface height including `GLASS_PAD` transparent margin on top & bottom.
pub const VOICE_PILL_HEIGHT: u32 = 68;

/// Inner pill width inside the transparent `GLASS_PAD` margin.
pub const VOICE_PILL_INNER_W: f32 = (VOICE_PILL_WIDTH as f32) - GLASS_PAD * 2.0;

/// Inner pill height inside the transparent `GLASS_PAD` margin (full stadium radius = `26px`).
pub const VOICE_PILL_INNER_H: f32 = (VOICE_PILL_HEIGHT as f32) - GLASS_PAD * 2.0;

/// Top-center vertical clearance from the work area top edge (px).
pub const VOICE_PILL_TOP_MARGIN: i32 = 16;

/// How long an instant-action feedback caption persists on the Voice Pill before clearing back to "Listening".
const FEEDBACK_TTL: Duration = Duration::from_secs(4);

/// Interactive regions inside the Live Voice Call Pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoicePillAction {
    ToggleMute,
    StopAction,
    CloseCall,
    DragSurface,
}

/// Visual state rendered into the Live Voice Call Pill.
#[derive(Debug, Clone)]
pub struct VoicePillState {
    pub visible: bool,
    pub voice_state: VoiceState,
    pub has_active_motion: bool,
    pub thinking_shimmer: bool,
    pub shimmer_phase: f32,
    pub wave_phase: f32,
    pub adaptive_tint: [u8; 4],
    pub hovered_action: Option<VoicePillAction>,
    pub hover_pos: Option<(f32, f32)>,
    pub last_feedback: String,
    pub last_feedback_at: Option<Instant>,
    pub mode_badge: String,
}

impl Default for VoicePillState {
    fn default() -> Self {
        Self {
            visible: false, // Live Voice MUST start OFF on launch
            voice_state: VoiceState::Idle,
            has_active_motion: false,
            thinking_shimmer: false,
            shimmer_phase: 0.0,
            wave_phase: 0.0,
            adaptive_tint: [18, 22, 34, 118],
            hovered_action: None,
            hover_pos: None,
            last_feedback: String::new(),
            last_feedback_at: None,
            mode_badge: "Skydive".to_string(),
        }
    }
}

impl VoicePillState {
    /// True when the emergency/cancel `Stop` pill should be rendered inside the Voice Pill.
    #[inline]
    pub fn show_stop(&self) -> bool {
        self.has_active_motion || self.thinking_shimmer
    }

    /// Record transient action feedback with automatic TTL expiration.
    pub fn set_feedback(&mut self, text: impl Into<String>) {
        self.last_feedback = text.into();
        self.last_feedback_at = Some(Instant::now());
    }

    /// Clear transient action feedback immediately (e.g. call ended, muted, or new speech started).
    pub fn clear_feedback(&mut self) {
        self.last_feedback.clear();
        self.last_feedback_at = None;
    }

    /// Expire aged `last_feedback` after `FEEDBACK_TTL` and return `true` if cleared.
    pub fn expire_feedback_if_needed(&mut self) -> bool {
        if let Some(ts) = self.last_feedback_at {
            if ts.elapsed() >= FEEDBACK_TTL {
                self.clear_feedback();
                return true;
            }
        }
        false
    }
}

/// Default top-center spawn position inside the monitor work area.
pub fn default_voice_pill_pos(work_left: i32, work_top: i32, work_w: i32, _work_h: i32) -> (i32, i32) {
    let x = work_left + ((work_w - VOICE_PILL_WIDTH as i32) / 2).max(0);
    let y = work_top + VOICE_PILL_TOP_MARGIN;
    (x, y)
}

/// Clamp a dragged Voice Pill position comfortably inside the monitor work area.
pub fn clamp_voice_pill_pos(
    x: i32,
    y: i32,
    work_left: i32,
    work_top: i32,
    work_w: i32,
    work_h: i32,
) -> (i32, i32) {
    let max_x = (work_left + work_w - VOICE_PILL_WIDTH as i32).max(work_left);
    let max_y = (work_top + work_h - VOICE_PILL_HEIGHT as i32).max(work_top);
    (x.clamp(work_left, max_x), y.clamp(work_top, max_y))
}

/// Exact hit-test coordinates shared between `render_voice_pill_frame` and `hit_test_voice_pill`.
#[derive(Debug, Clone, Copy)]
struct PillLayout {
    inner_x: f32,
    inner_y: f32,
    inner_w: f32,
    inner_h: f32,
    cy: f32,
    close_cx: f32,
    close_r: f32,
    mute_cx: f32,
    mute_r: f32,
    stop_x: f32,
    stop_y: f32,
    stop_w: f32,
    stop_h: f32,
}

fn pill_layout() -> PillLayout {
    let inner_x = GLASS_PAD;
    let inner_y = GLASS_PAD;
    let inner_w = VOICE_PILL_INNER_W;
    let inner_h = VOICE_PILL_INNER_H;
    let cy = inner_y + inner_h * 0.5;
    let close_r = 14.0;
    let close_cx = inner_x + inner_w - 24.0;
    let mute_r = 14.0;
    let mute_cx = close_cx - 34.0;
    let stop_w = 54.0;
    let stop_h = 26.0;
    let stop_x = mute_cx - mute_r - 8.0 - stop_w;
    let stop_y = cy - stop_h * 0.5;
    PillLayout {
        inner_x,
        inner_y,
        inner_w,
        inner_h,
        cy,
        close_cx,
        close_r,
        mute_cx,
        mute_r,
        stop_x,
        stop_y,
        stop_w,
        stop_h,
    }
}

/// Hit-test a local pointer `(px, py)` inside the `VOICE_PILL_WIDTH × VOICE_PILL_HEIGHT` surface.
pub fn hit_test_voice_pill(px: f32, py: f32, state: &VoicePillState) -> Option<VoicePillAction> {
    let l = pill_layout();
    if px < l.inner_x
        || py < l.inner_y
        || px > l.inner_x + l.inner_w
        || py > l.inner_y + l.inner_h
    {
        return None;
    }

    // Stadium capsule bounds check so corners outside the pill curve don't swallow clicks.
    let r = l.inner_h * 0.5;
    let clamped_x = px.clamp(l.inner_x + r, l.inner_x + l.inner_w - r);
    if (px - clamped_x).hypot(py - l.cy) > r + 1.0 {
        return None;
    }

    if (px - l.close_cx).hypot(py - l.cy) <= l.close_r + 2.0 {
        return Some(VoicePillAction::CloseCall);
    }
    if (px - l.mute_cx).hypot(py - l.cy) <= l.mute_r + 2.0 {
        return Some(VoicePillAction::ToggleMute);
    }
    if state.show_stop()
        && px >= l.stop_x
        && px <= l.stop_x + l.stop_w
        && py >= l.stop_y
        && py <= l.stop_y + l.stop_h
    {
        return Some(VoicePillAction::StopAction);
    }
    Some(VoicePillAction::DragSurface)
}

/// Draw a crisp microphone silhouette (with optional diagonal mute slash).
fn draw_mic_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, muted: bool, color: Color) {
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;

    // Capsule head
    if let Some(head) = rounded_rect_path(cx - 2.6, cy - 6.6, 5.2, 8.2, 2.6) {
        pixmap.fill_path(&head, &paint, FillRule::Winding, Transform::identity(), None);
    }

    // U-cradle arc + stand stem
    let stroke = Stroke {
        width: 1.4,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 4.8, cy - 1.2);
    pb.quad_to(cx - 4.8, cy + 4.2, cx, cy + 4.2);
    pb.quad_to(cx + 4.8, cy + 4.2, cx + 4.8, cy - 1.2);
    if let Some(arc) = pb.finish() {
        pixmap.stroke_path(&arc, &paint, &stroke, Transform::identity(), None);
    }
    let mut stem = PathBuilder::new();
    stem.move_to(cx, cy + 4.2);
    stem.line_to(cx, cy + 6.8);
    stem.move_to(cx - 2.8, cy + 6.8);
    stem.line_to(cx + 2.8, cy + 6.8);
    if let Some(sp) = stem.finish() {
        pixmap.stroke_path(&sp, &paint, &stroke, Transform::identity(), None);
    }

    if muted {
        let mut slash = PathBuilder::new();
        slash.move_to(cx - 6.0, cy - 5.5);
        slash.line_to(cx + 6.0, cy + 5.8);
        if let Some(sl) = slash.finish() {
            let mut sp = Paint::default();
            sp.set_color(Color::from_rgba8(248, 113, 113, 245));
            sp.anti_alias = true;
            pixmap.stroke_path(
                &sl,
                &sp,
                &Stroke {
                    width: 1.8,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                },
                Transform::identity(),
                None,
            );
        }
    }
}

/// Draw a crisp vector `×` close glyph centered at `(cx, cy)`.
fn draw_close_x(pixmap: &mut Pixmap, cx: f32, cy: f32, half: f32, color: Color) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - half, cy - half);
    pb.line_to(cx + half, cy + half);
    pb.move_to(cx + half, cy - half);
    pb.line_to(cx - half, cy + half);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pixmap.stroke_path(
            &path,
            &paint,
            &Stroke {
                width: 1.65,
                line_cap: LineCap::Round,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }
}

/// Render the translucent Liquid Glass Live Voice Call Pill into `pixmap` (`404×68`).
pub fn render_voice_pill_frame(pixmap: &mut Pixmap, state: &VoicePillState) {
    pixmap.fill(Color::TRANSPARENT);
    let l = pill_layout();
    let radius = l.inner_h * 0.5; // Full stadium curve (26px)

    // 1. Translucent adaptive Liquid Glass body with transparent 8px outer perimeter
    draw_translucent_liquid_glass(pixmap, GLASS_PAD, radius, state.adaptive_tint, state.hover_pos);

    if state.thinking_shimmer || matches!(state.voice_state, VoiceState::Transcribing) {
        draw_diagonal_shimmer_band(
            pixmap,
            l.inner_x,
            l.inner_y,
            l.inner_w,
            l.inner_h,
            state.shimmer_phase,
            0.92,
        );
    }

    // 2. Left 5-bar animated liquid waveform driven by live mic RMS
    let muted = state.voice_state.is_muted();
    let rms = match &state.voice_state {
        VoiceState::Listening { rms, .. } => rms.clamp(0.0, 1.0),
        VoiceState::Transcribing => 0.35,
        VoiceState::SpeakingFeedback { .. } => 0.25,
        _ => 0.0,
    };
    let is_error = matches!(state.voice_state, VoiceState::Error(_));
    let bar_weights = [0.55_f32, 0.85, 1.0, 0.80, 0.50];
    let wave_start_x = l.inner_x + 17.0;
    let bar_spacing = 6.2_f32;
    let bar_w = 3.2_f32;

    for (i, w) in bar_weights.iter().enumerate() {
        let bx = wave_start_x + (i as f32) * bar_spacing;
        let h = if muted {
            4.0
        } else if is_error {
            6.0
        } else {
            let osc = ((state.wave_phase + (i as f32) * 0.92).sin() * 0.5 + 0.5) * 0.65 + 0.35;
            (5.0 + (rms * 19.0 + 3.0) * w * osc).clamp(4.5, 24.0)
        };
        let by = l.cy - h * 0.5;
        if let Some(bar_path) = rounded_rect_path(bx, by, bar_w, h, bar_w * 0.5) {
            let mut bp = Paint::default();
            if muted {
                bp.set_color(Color::from_rgba8(148, 163, 184, 130));
            } else if is_error {
                bp.set_color(Color::from_rgba8(248, 113, 113, 215));
            } else if let Some(grad) = LinearGradient::new(
                Point::from_xy(bx, by),
                Point::from_xy(bx, by + h),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(125, 211, 252, 245)),
                    GradientStop::new(1.0, Color::from_rgba8(52, 211, 153, 230)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                bp.shader = grad;
            } else {
                bp.set_color(Color::from_rgba8(56, 189, 248, 235));
            }
            bp.anti_alias = true;
            pixmap.fill_path(&bar_path, &bp, FillRule::Winding, Transform::identity(), None);
        }
    }

    // 3. Center streaming speech hypothesis / action feedback text
    let text_x = l.inner_x + 56.0;
    let show_stop = state.show_stop();
    let max_text_w = if show_stop {
        (l.stop_x - text_x - 8.0).max(80.0)
    } else {
        (l.mute_cx - l.mute_r - text_x - 10.0).max(120.0)
    };

    let primary_text = if let VoiceState::Error(ref err) = state.voice_state {
        let trimmed = err.trim();
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else {
            state.voice_state.status_caption().to_string()
        }
    } else if let Some(partial) = state.voice_state.partial_text() {
        partial.trim().to_string()
    } else if !state.last_feedback.trim().is_empty()
        && !muted
        && state
            .last_feedback_at
            .map(|ts| ts.elapsed() < FEEDBACK_TTL)
            .unwrap_or(true)
    {
        state.last_feedback.trim().to_string()
    } else {
        state.voice_state.status_caption().to_string()
    };
    let clipped = truncate_with_ellipsis(&primary_text, max_text_w, 1.04);
    let (_, th) = measure_text(&clipped, 1.04);

    let sub_caption = if is_error {
        "Tap mic or Settings → Privacy"
    } else if muted {
        "Tap mic to unmute"
    } else if show_stop {
        "Acting · Esc ×2 stop"
    } else {
        "Live voice · say a command"
    };
    let sub_clipped = truncate_with_ellipsis(sub_caption, max_text_w, 0.78);

    let text_color = if is_error {
        Color::from_rgba8(254, 202, 202, 245)
    } else if muted {
        Color::from_rgba8(203, 213, 225, 225)
    } else {
        Color::from_rgba8(248, 250, 252, 248)
    };
    draw_text(
        pixmap,
        text_x,
        l.cy - th * 0.5 - 6.0,
        &clipped,
        1.04,
        text_color,
    );
    draw_text(
        pixmap,
        text_x,
        l.cy + 6.0,
        &sub_clipped,
        0.78,
        Color::from_rgba8(186, 204, 228, 200),
    );

    // 4. Conditional Stop pill when acting / thinking
    if show_stop {
        let hovered = state.hovered_action == Some(VoicePillAction::StopAction);
        if let Some(sp) = rounded_rect_path(l.stop_x, l.stop_y, l.stop_w, l.stop_h, l.stop_h * 0.5)
        {
            let mut fill = Paint::default();
            fill.set_color(Color::from_rgba8(239, 68, 68, if hovered { 188 } else { 142 }));
            fill.anti_alias = true;
            pixmap.fill_path(&sp, &fill, FillRule::Winding, Transform::identity(), None);

            let mut rim = Paint::default();
            rim.set_color(Color::from_rgba8(254, 202, 202, if hovered { 210 } else { 145 }));
            rim.anti_alias = true;
            pixmap.stroke_path(
                &sp,
                &rim,
                &Stroke {
                    width: 1.0,
                    ..Stroke::default()
                },
                Transform::identity(),
                None,
            );
        }
        let (sw, sh) = measure_text("Stop", 0.92);
        draw_text(
            pixmap,
            l.stop_x + (l.stop_w - sw) * 0.5,
            l.stop_y + (l.stop_h - sh) * 0.5 + 0.5,
            "Stop",
            0.92,
            Color::from_rgba8(255, 255, 255, 248),
        );
    }

    // 5. Circular Mute / Unmute mic toggle button
    let mute_hovered = state.hovered_action == Some(VoicePillAction::ToggleMute);
    fill_circle(
        pixmap,
        l.mute_cx,
        l.cy,
        l.mute_r,
        if muted {
            Color::from_rgba8(239, 68, 68, if mute_hovered { 112 } else { 78 })
        } else {
            Color::from_rgba8(255, 255, 255, if mute_hovered { 56 } else { 32 })
        },
    );
    if let Some(mring) = PathBuilder::from_circle(l.mute_cx, l.cy, l.mute_r) {
        let mut rp = Paint::default();
        rp.set_color(if muted {
            Color::from_rgba8(248, 113, 113, 160)
        } else {
            Color::from_rgba8(255, 255, 255, 92)
        });
        rp.anti_alias = true;
        pixmap.stroke_path(
            &mring,
            &rp,
            &Stroke {
                width: 1.0,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }
    draw_mic_icon(
        pixmap,
        l.mute_cx,
        l.cy,
        muted,
        if muted {
            Color::from_rgba8(254, 226, 226, 240)
        } else {
            Color::from_rgba8(240, 249, 255, 245)
        },
    );

    // 6. Always-reachable circular × End Call button
    let close_hovered = state.hovered_action == Some(VoicePillAction::CloseCall);
    fill_circle(
        pixmap,
        l.close_cx,
        l.cy,
        l.close_r,
        if close_hovered {
            Color::from_rgba8(239, 68, 68, 148)
        } else {
            Color::from_rgba8(255, 255, 255, 26)
        },
    );
    if let Some(cring) = PathBuilder::from_circle(l.close_cx, l.cy, l.close_r) {
        let mut rp = Paint::default();
        rp.set_color(Color::from_rgba8(255, 255, 255, if close_hovered { 160 } else { 78 }));
        rp.anti_alias = true;
        pixmap.stroke_path(
            &cring,
            &rp,
            &Stroke {
                width: 1.0,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }
    draw_close_x(
        pixmap,
        l.close_cx,
        l.cy,
        4.2,
        Color::from_rgba8(248, 250, 252, 242),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel_alpha(pm: &Pixmap, x: u32, y: u32) -> u8 {
        pm.pixel(x, y).map(|p| p.alpha()).unwrap_or(0)
    }

    #[test]
    fn voice_pill_defaults_hidden_top_center_and_super_curved_corners_are_transparent() {
        let state = VoicePillState::default();
        assert!(!state.visible);
        assert_eq!(default_voice_pill_pos(0, 0, 1920, 1080), ((1920 - 404) / 2, 16));
        assert_eq!(clamp_voice_pill_pos(-50, 5000, 0, 0, 1920, 1080), (0, 1080 - 68));

        let mut pm = Pixmap::new(VOICE_PILL_WIDTH, VOICE_PILL_HEIGHT).unwrap();
        render_voice_pill_frame(&mut pm, &state);
        // All 4 outer surface corners MUST stay strictly transparent (alpha == 0)
        assert_eq!(pixel_alpha(&pm, 0, 0), 0);
        assert_eq!(pixel_alpha(&pm, VOICE_PILL_WIDTH - 1, 0), 0);
        assert_eq!(pixel_alpha(&pm, 0, VOICE_PILL_HEIGHT - 1), 0);
        assert_eq!(pixel_alpha(&pm, VOICE_PILL_WIDTH - 1, VOICE_PILL_HEIGHT - 1), 0);
        // Center body should be genuinely translucent (neither 0 nor opaque 255)
        let mid_a = pixel_alpha(&pm, VOICE_PILL_WIDTH / 2, VOICE_PILL_HEIGHT / 2);
        assert!(mid_a >= 75 && mid_a <= 190, "expected translucent pill body, got alpha={mid_a}");
    }

    #[test]
    fn voice_pill_hit_tests_mute_stop_close_and_drag_match_geometry() {
        let mut state = VoicePillState::default();
        let l = pill_layout();

        assert_eq!(hit_test_voice_pill(l.close_cx, l.cy, &state), Some(VoicePillAction::CloseCall));
        assert_eq!(hit_test_voice_pill(l.mute_cx, l.cy, &state), Some(VoicePillAction::ToggleMute));
        assert_eq!(hit_test_voice_pill(140.0, l.cy, &state), Some(VoicePillAction::DragSurface));
        // Transparent outer margin must not capture hits
        assert_eq!(hit_test_voice_pill(1.0, 1.0, &state), None);
        // Stop hidden while idle
        assert_eq!(
            hit_test_voice_pill(l.stop_x + l.stop_w * 0.5, l.cy, &state),
            Some(VoicePillAction::DragSurface)
        );

        state.has_active_motion = true;
        assert_eq!(
            hit_test_voice_pill(l.stop_x + l.stop_w * 0.5, l.cy, &state),
            Some(VoicePillAction::StopAction)
        );
    }

    #[test]
    fn voice_pill_renders_distinct_listening_muted_and_feedback_frames() {
        let mut listening = VoicePillState {
            visible: true,
            voice_state: VoiceState::Listening {
                rms: 0.72,
                partial_text: "Open YouTube and scroll down".to_string(),
            },
            wave_phase: 0.8,
            ..VoicePillState::default()
        };
        let mut pm_listen = Pixmap::new(VOICE_PILL_WIDTH, VOICE_PILL_HEIGHT).unwrap();
        render_voice_pill_frame(&mut pm_listen, &listening);

        listening.voice_state = VoiceState::Muted;
        let mut pm_muted = Pixmap::new(VOICE_PILL_WIDTH, VOICE_PILL_HEIGHT).unwrap();
        render_voice_pill_frame(&mut pm_muted, &listening);
        assert_ne!(pm_listen.data(), pm_muted.data());
    }
}
