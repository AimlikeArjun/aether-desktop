//! 120fps Higgsfield Liquid Glass Click-Through Multi-Cursor Overlay.
//!
//! Renders tapered glowing cursor motion trails, minimal velocity-tilted vector cursors,
//! monochrome frosted obsidian status pills, dual-ring liquid click shockwaves, Coach Mode
//! annotations, and a subtle top-center active pill onto a premultiplied `tiny_skia::Pixmap`.
//!
//! ## Windows 11 Click-Through & Zero Idle CPU Guarantees
//! - Window styles: `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`.
//! - Presented via `UpdateLayeredWindow` (`ULW_ALPHA`, `AC_SRC_OVER`, `AC_SRC_ALPHA`, BGRA DIBSection).
//! - Best-effort `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` so screen capture
//!   never sees Aether's own cursors or pills.
//! - **CRITICAL AUTO-HIDE**: Starts `SW_HIDE`, reveals (`SW_SHOWNOACTIVATE`) ONLY when
//!   `frame.has_active_motion` is `true`, and IMMEDIATELY calls `ShowWindow(hwnd, SW_HIDE)` the
//!   instant all cursors return to dock or `Esc ×2` / Stop is pressed -> 0.0% idle CPU and 100%
//!   physically impossible to block a click or scroll wheel event!

use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder,
    Pixmap, Point, SpreadMode, Stroke, Transform,
};

use crate::physics::{OverlayFrame, SharedPhysics};
use crate::platform::dock::{render_dock_frame, DOCK_HEIGHT, DOCK_WIDTH};
use crate::platform::text::{draw_text, measure_text, truncate_with_ellipsis};
use crate::protocol::{
    norm_to_px, parse_hex_rgba, AnnotationKind, AnnotationMark, CursorVisual, RippleVisual,
};

/// Swizzle premultiplied RGBA (`[R, G, B, A]`) to premultiplied BGRA (`[B, G, R, A]`) in-place
/// for Win32 32-bpp DIBSections passed to `UpdateLayeredWindow`.
#[inline]
pub fn rgba_to_bgra_in_place(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

/// Copy premultiplied RGBA pixels into a premultiplied BGRA destination slice (`R <-> B`).
#[inline]
pub fn copy_rgba_to_bgra(src_rgba: &[u8], dst_bgra: &mut [u8]) {
    let n = src_rgba.len().min(dst_bgra.len()) & !3;
    let src = &src_rgba[..n];
    let dst = &mut dst_bgra[..n];
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
}

/// Build a smooth rounded rectangle `tiny_skia::Path` using cubic Bézier quarter-circles.
pub(crate) fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
    // Kappa approximation for a circular 90° Bézier arc: 4 * (sqrt(2) - 1) / 3
    let k = r * 0.552_284_8;
    let x1 = x + w;
    let y1 = y + h;

    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x1 - r, y);
    if r > 0.0 {
        pb.cubic_to(x1 - r + k, y, x1, y + r - k, x1, y + r);
    }
    pb.line_to(x1, y1 - r);
    if r > 0.0 {
        pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    }
    pb.line_to(x + r, y1);
    if r > 0.0 {
        pb.cubic_to(x + r - k, y1, x, y1 - r + k, x, y1 - r);
    }
    pb.line_to(x, y + r);
    if r > 0.0 {
        pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    }
    pb.close();
    pb.finish()
}

/// Build Aether's sleek minimal vector pointer arrow path with tip anchored at `(0, 0)`.
pub(crate) fn build_pointer_path(scale: f32) -> Option<Path> {
    let s = scale.max(0.2);
    let mut pb = PathBuilder::new();
    // Crisp, balanced modern asymmetric pointer silhouette (tip at origin 0,0)
    pb.move_to(0.0, 0.0);
    pb.line_to(0.0, 17.4 * s);
    pb.line_to(4.4 * s, 13.5 * s);
    pb.line_to(7.5 * s, 19.6 * s);
    pb.line_to(10.1 * s, 18.3 * s);
    pb.line_to(7.1 * s, 12.2 * s);
    pb.line_to(13.2 * s, 12.0 * s);
    pb.close();
    pb.finish()
}

/// Draw a stroked circle at `(cx, cy)` with radius `r`.
pub(crate) fn stroke_circle(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    r: f32,
    width: f32,
    color: Color,
) {
    if r <= 0.25 || width <= 0.05 || color.alpha() <= 0.002 {
        return;
    }
    let Some(path) = PathBuilder::from_circle(cx, cy, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// Draw a filled circle at `(cx, cy)` with radius `r`.
pub(crate) fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: Color) {
    if r <= 0.25 || color.alpha() <= 0.002 {
        return;
    }
    let Some(path) = PathBuilder::from_circle(cx, cy, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

/// Helper to build a `tiny_skia::Color` from `[R, G, B, _]` and float alpha in `0..=1`.
#[inline]
fn rgba_alpha(rgb: [u8; 4], alpha: f32) -> Color {
    Color::from_rgba8(rgb[0], rgb[1], rgb[2], (alpha.clamp(0.0, 1.0) * 255.0) as u8)
}

/// Sample a raw RGBA pixel buffer to compute a lightweight adaptive Liquid Glass tint `[r, g, b, a]`.
///
/// Smoothly shifts frosting opacity and subtle hue bias so panels stay legible and luminous
/// over both dark wallpapers and bright daytime windows.
pub fn sample_background_tint(rgba_px: &[u8]) -> [u8; 4] {
    if rgba_px.len() < 4 {
        return [14, 16, 28, 214];
    }

    let pixel_count = rgba_px.len() / 4;
    let stride = (pixel_count / 256).max(1);
    let mut sum_r = 0.0_f32;
    let mut sum_g = 0.0_f32;
    let mut sum_b = 0.0_f32;
    let mut count = 0.0_f32;

    let mut i = 0usize;
    while i < pixel_count {
        let off = i * 4;
        sum_r += rgba_px[off] as f32;
        sum_g += rgba_px[off + 1] as f32;
        sum_b += rgba_px[off + 2] as f32;
        count += 1.0;
        i += stride;
    }

    let avg_r = sum_r / count;
    let avg_g = sum_g / count;
    let avg_b = sum_b / count;
    // Perceptual relative luminance in 0.0..=1.0
    let luma = (0.2126 * avg_r + 0.7152 * avg_g + 0.0722 * avg_b) / 255.0;

    // Anchor on deep obsidian glass (#0E101C), blending a gentle 14% environmental hue bounce.
    // Over bright backgrounds, slightly increase frosting alpha so white typography stays razor crisp.
    let base_r = 12.0 + 18.0 * luma;
    let base_g = 14.0 + 18.0 * luma;
    let base_b = 26.0 + 20.0 * luma;

    let r = (base_r * 0.86 + avg_r * 0.14).round().clamp(8.0, 64.0) as u8;
    let g = (base_g * 0.86 + avg_g * 0.14).round().clamp(10.0, 68.0) as u8;
    let b = (base_b * 0.86 + avg_b * 0.14).round().clamp(18.0, 84.0) as u8;
    let a = (204.0 + 30.0 * luma).round().clamp(198.0, 236.0) as u8;

    [r, g, b, a]
}

/// Draw a sleek diagonal specular glass shimmer band sweeping across a rounded rectangle.
pub(crate) fn draw_diagonal_shimmer_band(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    phase: f32,
    alpha_mul: f32,
) {
    let a = alpha_mul.clamp(0.0, 1.0);
    if w <= 4.0 || h <= 4.0 || a <= 0.01 {
        return;
    }
    let p = phase.clamp(0.0, 1.0);
    // Smoothly sweep band center from just left of the pill to just right of it
    let band_w = (w * 0.34).clamp(18.0, 110.0);
    let slant = h * 0.65;
    let cx = (x - band_w) + p * (w + band_w * 2.0);
    let peak_alpha = ((p * std::f32::consts::PI).sin().max(0.0)) * 0.42 * a;
    if peak_alpha <= 0.005 {
        return;
    }

    let mut pb = PathBuilder::new();
    pb.move_to(cx - band_w * 0.5 + slant, y);
    pb.line_to(cx + band_w * 0.5 + slant, y);
    pb.line_to(cx + band_w * 0.5 - slant, y + h);
    pb.line_to(cx - band_w * 0.5 - slant, y + h);
    pb.close();

    if let Some(band) = pb.finish() {
        let mut paint = Paint::default();
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(cx - band_w * 0.5, y),
            Point::from_xy(cx + band_w * 0.5, y),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(192, 132, 252, 0)),
                GradientStop::new(0.45, Color::from_rgba8(224, 242, 254, (peak_alpha * 255.0) as u8)),
                GradientStop::new(0.60, Color::from_rgba8(56, 189, 248, (peak_alpha * 0.85 * 255.0) as u8)),
                GradientStop::new(1.0, Color::from_rgba8(56, 189, 248, 0)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            paint.shader = grad;
        } else {
            paint.set_color(Color::from_rgba8(220, 240, 255, (peak_alpha * 255.0) as u8));
        }
        paint.anti_alias = true;
        // Softly clip inside pill vertical bounds via destination intersection using a mask
        if let Some(clip_path) = rounded_rect_path(x, y, w, h, (h * 0.5).min(16.0)) {
            if let Some(mut mask) = tiny_skia::Mask::new(pixmap.width(), pixmap.height()) {
                mask.fill_path(&clip_path, FillRule::Winding, true, Transform::identity());
                pixmap.fill_path(&band, &paint, FillRule::Winding, Transform::identity(), Some(&mask));
                return;
            }
        }
        pixmap.fill_path(&band, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

/// Draw a sleek dark obsidian frosted liquid-glass pill with `1px` specular rim + top caustic sheen.
fn draw_obsidian_glass_pill(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, alpha_mul: f32) {
    let radius = (h * 0.5).min(12.0);
    let a = alpha_mul.clamp(0.0, 1.0);
    if a <= 0.01 {
        return;
    }

    // Soft ambient shadow under pill
    if let Some(shadow_path) = rounded_rect_path(x, y + 2.0, w, h, radius) {
        let mut sp = Paint::default();
        sp.set_color(Color::from_rgba8(0, 0, 0, (92.0 * a) as u8));
        sp.anti_alias = true;
        pixmap.fill_path(&shadow_path, &sp, FillRule::Winding, Transform::identity(), None);
    }

    // Frosted dark obsidian capsule body: rgba(14, 16, 22, 215)
    if let Some(body_path) = rounded_rect_path(x, y, w, h, radius) {
        let mut fill = Paint::default();
        if let Some(grad) = LinearGradient::new(
            Point::from_xy(x, y),
            Point::from_xy(x, y + h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(20, 24, 34, (224.0 * a) as u8)),
                GradientStop::new(1.0, Color::from_rgba8(14, 16, 22, (215.0 * a) as u8)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            fill.shader = grad;
        } else {
            fill.set_color(Color::from_rgba8(14, 16, 22, (215.0 * a) as u8));
        }
        fill.anti_alias = true;
        pixmap.fill_path(&body_path, &fill, FillRule::Winding, Transform::identity(), None);

        // Razor-thin 1px white liquid-glass rim: rgba(255, 255, 255, 48)
        let mut rim_paint = Paint::default();
        rim_paint.set_color(Color::from_rgba8(255, 255, 255, (48.0 * a) as u8));
        rim_paint.anti_alias = true;
        let rim_stroke = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &body_path,
            &rim_paint,
            &rim_stroke,
            Transform::identity(),
            None,
        );
    }

    // Subtle specular top caustic highlight line
    if w > radius * 2.0 + 4.0 {
        let mut pb = PathBuilder::new();
        pb.move_to(x + radius, y + 1.0);
        pb.line_to(x + w - radius, y + 1.0);
        if let Some(top_sheen) = pb.finish() {
            let mut sheen_paint = Paint::default();
            sheen_paint.set_color(Color::from_rgba8(255, 255, 255, (30.0 * a) as u8));
            sheen_paint.anti_alias = true;
            let sheen_stroke = Stroke {
                width: 0.9,
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(
                &top_sheen,
                &sheen_paint,
                &sheen_stroke,
                Transform::identity(),
                None,
            );
        }
    }
}

/// Render a cursor's 14-point Higgsfield tapered glowing motion trail.
fn render_cursor_trail(pixmap: &mut Pixmap, cursor: &CursorVisual) {
    if cursor.trail.len() < 2 || cursor.opacity <= 0.01 {
        return;
    }

    let n = cursor.trail.len();
    let mut paint = Paint::default();
    paint.anti_alias = true;

    // Pass 1: Soft luminous aura along quadratic midpoint-smoothed segments
    for i in 0..(n - 1) {
        let p0 = cursor.trail[i];
        let p1 = cursor.trail[i + 1];
        let seg_alpha = ((p0.alpha + p1.alpha) * 0.5) * cursor.opacity;
        let seg_width = (p0.width + p1.width) * 0.5;
        if seg_alpha <= 0.008 {
            continue;
        }

        let mut pb = PathBuilder::new();
        if i > 0 && i + 1 < n {
            let prev = cursor.trail[i - 1];
            let mid0 = ((prev.x + p0.x) * 0.5, (prev.y + p0.y) * 0.5);
            let mid1 = ((p0.x + p1.x) * 0.5, (p0.y + p1.y) * 0.5);
            pb.move_to(mid0.0, mid0.1);
            pb.quad_to(p0.x, p0.y, mid1.0, mid1.1);
        } else {
            pb.move_to(p0.x, p0.y);
            pb.line_to(p1.x, p1.y);
        }

        if let Some(seg) = pb.finish() {
            // Soft outer glow halo
            paint.set_color(rgba_alpha(cursor.rgba, seg_alpha * 0.24));
            let glow_stroke = Stroke {
                width: seg_width * 2.35,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(&seg, &paint, &glow_stroke, Transform::identity(), None);

            // Crisp glowing ribbon core
            paint.set_color(rgba_alpha(cursor.rgba, seg_alpha * 0.84));
            let core_stroke = Stroke {
                width: seg_width.max(0.75),
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(&seg, &paint, &core_stroke, Transform::identity(), None);

            // Specular white inner filament near the leading head
            if i + 4 >= n {
                paint.set_color(Color::from_rgba8(
                    255,
                    255,
                    255,
                    (seg_alpha * 0.42 * 255.0) as u8,
                ));
                let fil_stroke = Stroke {
                    width: (seg_width * 0.36).max(0.6),
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&seg, &paint, &fil_stroke, Transform::identity(), None);
            }
        }
    }

    // Smoothly connect the newest trail point into the live cursor tip
    if let Some(head) = cursor.trail.last() {
        let dist = (cursor.x - head.x).hypot(cursor.y - head.y);
        if dist > 0.5 && dist < 240.0 {
            let mut pb = PathBuilder::new();
            pb.move_to(head.x, head.y);
            pb.line_to(cursor.x, cursor.y);
            if let Some(seg) = pb.finish() {
                let a = head.alpha * cursor.opacity;
                paint.set_color(rgba_alpha(cursor.rgba, a * 0.85));
                let st = Stroke {
                    width: head.width.max(1.0),
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&seg, &paint, &st, Transform::identity(), None);
            }
        }
    }
}

/// Render the sleek minimal liquid-glass vector cursor pointer + monochrome frosted status pill.
fn render_cursor_and_pill(pixmap: &mut Pixmap, cursor: &CursorVisual) {
    if !cursor.visible_on_overlay || cursor.opacity <= 0.01 {
        return;
    }

    let a = cursor.opacity.clamp(0.0, 1.0);
    let pointer_scale = cursor.scale.clamp(0.75, 1.25);
    let Some(pointer) = build_pointer_path(pointer_scale) else {
        return;
    };

    // Velocity-driven banking transform anchored at the cursor tip (cursor.x, cursor.y)
    let xform = Transform::from_rotate(cursor.tilt_deg)
        .post_translate(cursor.x, cursor.y);

    // 1. Live Voice listening_rms concentric translucent rings around active cursor tip
    if cursor.listening_rms > 0.01 {
        let rms = cursor.listening_rms.clamp(0.0, 1.0);
        let outer_r = 18.0 + rms * 26.0;
        let inner_r = 11.0 + rms * 16.0;
        stroke_circle(
            pixmap,
            cursor.x,
            cursor.y,
            outer_r,
            2.2,
            Color::from_rgba8(56, 189, 248, ((0.20 + 0.36 * rms) * a * 255.0) as u8),
        );
        stroke_circle(
            pixmap,
            cursor.x,
            cursor.y,
            inner_r,
            1.6,
            Color::from_rgba8(52, 211, 153, ((0.28 + 0.42 * rms) * a * 255.0) as u8),
        );
        fill_circle(
            pixmap,
            cursor.x,
            cursor.y,
            inner_r * 0.72,
            Color::from_rgba8(56, 189, 248, ((0.08 + 0.14 * rms) * a * 255.0) as u8),
        );
    }

    // 2. Soft multi-stage drop shadow (crisp readability over bright & dark windows)
    let shadow_xform = Transform::from_rotate(cursor.tilt_deg)
        .post_translate(cursor.x + 1.4, cursor.y + 2.4);
    let mut shadow_paint = Paint::default();
    shadow_paint.set_color(Color::from_rgba8(0, 0, 0, (110.0 * a) as u8));
    shadow_paint.anti_alias = true;
    pixmap.fill_path(&pointer, &shadow_paint, FillRule::Winding, shadow_xform, None);

    // Subtle colored ambient aura right behind the pointer tip
    fill_circle(
        pixmap,
        cursor.x + 4.0,
        cursor.y + 7.0,
        11.0 * pointer_scale,
        rgba_alpha(cursor.rgba, 0.14 * a),
    );

    // 2. Liquid-glass body fill (luminous accent-to-deep obsidian gradient)
    let mut body_paint = Paint::default();
    let [r, g, b, _] = cursor.rgba;
    // Blend toward bright crystal at top tip and deeper tone at tail
    let top_r = ((r as f32) * 0.78 + 255.0 * 0.22).min(255.0) as u8;
    let top_g = ((g as f32) * 0.78 + 255.0 * 0.22).min(255.0) as u8;
    let top_b = ((b as f32) * 0.78 + 255.0 * 0.22).min(255.0) as u8;
    let bot_r = ((r as f32) * 0.65) as u8;
    let bot_g = ((g as f32) * 0.65) as u8;
    let bot_b = ((b as f32) * 0.65) as u8;

    if let Some(grad) = LinearGradient::new(
        Point::from_xy(0.0, 0.0),
        Point::from_xy(12.0 * pointer_scale, 18.0 * pointer_scale),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(top_r, top_g, top_b, (244.0 * a) as u8)),
            GradientStop::new(1.0, Color::from_rgba8(bot_r, bot_g, bot_b, (238.0 * a) as u8)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        body_paint.shader = grad;
    } else {
        body_paint.set_color(rgba_alpha(cursor.rgba, 0.95 * a));
    }
    body_paint.anti_alias = true;
    pixmap.fill_path(&pointer, &body_paint, FillRule::Winding, xform, None);

    // 3. Crisp liquid-glass white border
    let mut border_paint = Paint::default();
    border_paint.set_color(Color::from_rgba8(255, 255, 255, (238.0 * a) as u8));
    border_paint.anti_alias = true;
    let border_stroke = Stroke {
        width: 1.35,
        line_join: LineJoin::Round,
        line_cap: LineCap::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&pointer, &border_paint, &border_stroke, xform, None);

    // 4. Inner specular highlight along the leading spine
    let mut spine_pb = PathBuilder::new();
    spine_pb.move_to(1.2 * pointer_scale, 2.4 * pointer_scale);
    spine_pb.line_to(1.2 * pointer_scale, 13.0 * pointer_scale);
    if let Some(spine) = spine_pb.finish() {
        let mut spec_paint = Paint::default();
        spec_paint.set_color(Color::from_rgba8(255, 255, 255, (110.0 * a) as u8));
        spec_paint.anti_alias = true;
        let spec_stroke = Stroke {
            width: 0.9,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&spine, &spec_paint, &spec_stroke, xform, None);
    }

    // 5. Ultra-Clean Monochrome Frosted Name / Status Pill
    let text_scale = 0.96_f32;
    let name_str = if cursor.name.trim().is_empty() {
        "Aether"
    } else {
        cursor.name.trim()
    };
    let short_label = if cursor.label.trim().is_empty() {
        String::new()
    } else {
        truncate_with_ellipsis(cursor.label.trim(), 132.0, text_scale)
    };

    let (name_w, text_h) = measure_text(name_str, text_scale);
    let sep = " · ";
    let (sep_w, _) = if short_label.is_empty() {
        (0.0, 0.0)
    } else {
        measure_text(sep, text_scale)
    };
    let (lbl_w, _) = if short_label.is_empty() {
        (0.0, 0.0)
    } else {
        measure_text(&short_label, text_scale)
    };

    let dot_space = 13.0_f32;
    let pad_x = 9.0_f32;
    let pill_w = pad_x + dot_space + name_w + sep_w + lbl_w + pad_x;
    let pill_h = (text_h + 9.0).max(21.0);

    let pw = pixmap.width() as f32;
    let ph = pixmap.height() as f32;

    // Default offset cleanly down-right of pointer; flip gracefully near edges
    let mut px = cursor.x + 15.0;
    let mut py = cursor.y + 16.0;
    if px + pill_w > pw - 10.0 {
        px = (cursor.x - pill_w - 10.0).max(8.0);
    }
    if py + pill_h > ph - 10.0 {
        py = (cursor.y - pill_h - 10.0).max(8.0);
    }

    draw_obsidian_glass_pill(pixmap, px, py, pill_w, pill_h, a);
    if cursor.thinking_shimmer {
        draw_diagonal_shimmer_band(
            pixmap,
            px,
            py,
            pill_w,
            pill_h,
            cursor.thinking_shimmer_phase,
            a,
        );
    }

    // Glowing colored status dot inside pill
    let dot_cx = px + pad_x + 3.5;
    let dot_cy = py + pill_h * 0.5;
    fill_circle(pixmap, dot_cx, dot_cy, 5.2, rgba_alpha(cursor.rgba, 0.24 * a));
    fill_circle(pixmap, dot_cx, dot_cy, 3.0, rgba_alpha(cursor.rgba, 0.96 * a));
    fill_circle(
        pixmap,
        dot_cx - 0.7,
        dot_cy - 0.7,
        1.1,
        Color::from_rgba8(255, 255, 255, (185.0 * a) as u8),
    );

    // Crisp pill text: Name + optional " · action"
    let tx = px + pad_x + dot_space;
    let ty = py + (pill_h - text_h) * 0.5 + 0.5;
    draw_text(
        pixmap,
        tx,
        ty,
        name_str,
        text_scale,
        Color::from_rgba8(244, 247, 255, (245.0 * a) as u8),
    );
    if !short_label.is_empty() {
        draw_text(
            pixmap,
            tx + name_w,
            ty,
            sep,
            text_scale,
            Color::from_rgba8(148, 163, 184, (195.0 * a) as u8),
        );
        draw_text(
            pixmap,
            tx + name_w + sep_w,
            ty,
            &short_label,
            text_scale,
            Color::from_rgba8(198, 210, 228, (224.0 * a) as u8),
        );
    }
}

/// Render a crisp `180ms` dual-ring liquid click shockwave.
fn render_ripple(pixmap: &mut Pixmap, ripple: &RippleVisual) {
    // Soft outer liquid halo
    if ripple.outer_alpha > 0.01 {
        stroke_circle(
            pixmap,
            ripple.x,
            ripple.y,
            ripple.outer_radius,
            ripple.stroke_width * 2.4,
            rgba_alpha(ripple.rgba, ripple.outer_alpha * 0.22),
        );
        stroke_circle(
            pixmap,
            ripple.x,
            ripple.y,
            ripple.outer_radius,
            ripple.stroke_width.max(1.0),
            rgba_alpha(ripple.rgba, ripple.outer_alpha),
        );
    }

    // Crisp phase-shifted inner specular ring
    if ripple.inner_alpha > 0.01 {
        stroke_circle(
            pixmap,
            ripple.x,
            ripple.y,
            ripple.inner_radius,
            (ripple.stroke_width * 0.85).max(0.9),
            Color::from_rgba8(255, 255, 255, (ripple.inner_alpha * 0.88 * 255.0) as u8),
        );
    }
}

/// Resolve an `AnnotationMark`'s pixel `(x, y, w, h)` from normalized or raw pixel coordinates.
fn resolve_annotation_rect(mark: &AnnotationMark, screen_w: u32, screen_h: u32) -> (f32, f32, f32, f32) {
    if mark.raw_px {
        (mark.x, mark.y, mark.w.max(0.0), mark.h.max(0.0))
    } else {
        let (px, py) = norm_to_px(mark.x, mark.y, screen_w, screen_h);
        let (pw, ph) = norm_to_px(mark.w, mark.h, screen_w, screen_h);
        (px, py, pw, ph)
    }
}

/// Render Coach Mode highlight boxes, rings, callouts, and arrows.
fn render_annotation(pixmap: &mut Pixmap, mark: &AnnotationMark) {
    let sw = pixmap.width();
    let sh = pixmap.height();
    let (x, y, w, h) = resolve_annotation_rect(mark, sw, sh);
    let rgba = parse_hex_rgba(&mark.color_hex, 255);

    match mark.kind {
        AnnotationKind::Box => {
            let bw = w.max(28.0);
            let bh = h.max(22.0);
            let r = 8.0_f32.min(bw * 0.25).min(bh * 0.25);
            if let Some(path) = rounded_rect_path(x, y, bw, bh, r) {
                // Subtle translucent accent fill tint
                let mut fill = Paint::default();
                fill.set_color(rgba_alpha(rgba, 0.11));
                fill.anti_alias = true;
                pixmap.fill_path(&path, &fill, FillRule::Winding, Transform::identity(), None);

                // Soft outer glow rim
                let mut glow = Paint::default();
                glow.set_color(rgba_alpha(rgba, 0.26));
                glow.anti_alias = true;
                let glow_stroke = Stroke {
                    width: 4.5,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&path, &glow, &glow_stroke, Transform::identity(), None);

                // Crisp inner accent outline
                let mut rim = Paint::default();
                rim.set_color(rgba_alpha(rgba, 0.92));
                rim.anti_alias = true;
                let rim_stroke = Stroke {
                    width: 1.6,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&path, &rim, &rim_stroke, Transform::identity(), None);
            }
            if !mark.text.trim().is_empty() {
                draw_annotation_label(pixmap, x, (y - 28.0).max(8.0), &mark.text, rgba);
            }
        }
        AnnotationKind::Ring => {
            let radius = ((w.max(h)) * 0.5).clamp(14.0, 140.0);
            stroke_circle(pixmap, x, y, radius, 5.0, rgba_alpha(rgba, 0.24));
            stroke_circle(pixmap, x, y, radius, 1.8, rgba_alpha(rgba, 0.95));
            stroke_circle(
                pixmap,
                x,
                y,
                (radius - 3.5).max(4.0),
                0.9,
                Color::from_rgba8(255, 255, 255, 110),
            );
            if !mark.text.trim().is_empty() {
                draw_annotation_label(
                    pixmap,
                    x + radius + 8.0,
                    (y - 11.0).max(8.0),
                    &mark.text,
                    rgba,
                );
            }
        }
        AnnotationKind::Arrow => {
            let tx = if w.abs() > 1.0 || h.abs() > 1.0 { x + w } else { x + 48.0 };
            let ty = if w.abs() > 1.0 || h.abs() > 1.0 { y + h } else { y - 32.0 };
            let mut pb = PathBuilder::new();
            pb.move_to(x, y);
            pb.line_to(tx, ty);
            if let Some(line) = pb.finish() {
                let mut p = Paint::default();
                p.anti_alias = true;
                p.set_color(rgba_alpha(rgba, 0.28));
                let gs = Stroke {
                    width: 5.5,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&line, &p, &gs, Transform::identity(), None);

                p.set_color(rgba_alpha(rgba, 0.96));
                let cs = Stroke {
                    width: 2.0,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&line, &p, &cs, Transform::identity(), None);
            }
            // Arrowhead triangle at (tx, ty)
            let dx = tx - x;
            let dy = ty - y;
            let len = dx.hypot(dy).max(1.0);
            let ux = dx / len;
            let uy = dy / len;
            let head_len = 10.0_f32;
            let head_w = 5.2_f32;
            let mut ah = PathBuilder::new();
            ah.move_to(tx, ty);
            ah.line_to(tx - ux * head_len - uy * head_w, ty - uy * head_len + ux * head_w);
            ah.line_to(tx - ux * head_len + uy * head_w, ty - uy * head_len - ux * head_w);
            ah.close();
            if let Some(head_path) = ah.finish() {
                let mut p = Paint::default();
                p.set_color(rgba_alpha(rgba, 0.96));
                p.anti_alias = true;
                pixmap.fill_path(&head_path, &p, FillRule::Winding, Transform::identity(), None);
            }
            if !mark.text.trim().is_empty() {
                draw_annotation_label(pixmap, x, (y - 26.0).max(8.0), &mark.text, rgba);
            }
        }
        AnnotationKind::Callout => {
            // Luminous anchor dot + frosted callout pill
            fill_circle(pixmap, x, y, 7.0, rgba_alpha(rgba, 0.25));
            fill_circle(pixmap, x, y, 3.6, rgba_alpha(rgba, 0.96));
            fill_circle(pixmap, x, y, 1.4, Color::WHITE);
            let label = if mark.text.trim().is_empty() {
                "Focus"
            } else {
                mark.text.trim()
            };
            draw_annotation_label(pixmap, x + 12.0, (y - 12.0).max(8.0), label, rgba);
        }
    }
}

/// Render a clean dark frosted annotation label pill clamped inside the screen bounds.
fn draw_annotation_label(pixmap: &mut Pixmap, x: f32, y: f32, text: &str, rgba: [u8; 4]) {
    let scale = 1.0_f32;
    let clipped = truncate_with_ellipsis(text.trim(), 260.0, scale);
    let (tw, th) = measure_text(&clipped, scale);
    let pad_x = 10.0_f32;
    let dot_space = 11.0_f32;
    let pw = pad_x + dot_space + tw + pad_x;
    let ph = (th + 10.0).max(22.0);

    let max_x = (pixmap.width() as f32 - pw - 8.0).max(8.0);
    let max_y = (pixmap.height() as f32 - ph - 8.0).max(8.0);
    let px = x.clamp(8.0, max_x);
    let py = y.clamp(8.0, max_y);

    draw_obsidian_glass_pill(pixmap, px, py, pw, ph, 1.0);
    fill_circle(pixmap, px + pad_x + 3.0, py + ph * 0.5, 2.8, rgba_alpha(rgba, 0.96));
    draw_text(
        pixmap,
        px + pad_x + dot_space,
        py + (ph - th) * 0.5 + 0.5,
        &clipped,
        scale,
        Color::from_rgba8(242, 246, 255, 245),
    );
}

/// Render the subtle top-center status pill (`N active · Esc ×2 stop`) ONLY when cursors are active.
fn render_top_center_pill(pixmap: &mut Pixmap, active_count: usize, accent_rgba: [u8; 4]) {
    if active_count == 0 {
        return;
    }
    let scale = 0.96_f32;
    let lead = format!("{active_count} active");
    let tail = " · Esc ×2 stop";
    let (lead_w, th) = measure_text(&lead, scale);
    let (tail_w, _) = measure_text(tail, scale);

    let pad_x = 11.0_f32;
    let dot_space = 13.0_f32;
    let pw = pad_x + dot_space + lead_w + tail_w + pad_x;
    let ph = (th + 10.0).max(23.0);

    let px = ((pixmap.width() as f32) - pw) * 0.5;
    let py = 14.0_f32;

    draw_obsidian_glass_pill(pixmap, px, py, pw, ph, 0.96);

    let dot_cx = px + pad_x + 3.5;
    let dot_cy = py + ph * 0.5;
    fill_circle(pixmap, dot_cx, dot_cy, 5.0, rgba_alpha(accent_rgba, 0.25));
    fill_circle(pixmap, dot_cx, dot_cy, 2.8, rgba_alpha(accent_rgba, 0.95));

    let tx = px + pad_x + dot_space;
    let ty = py + (ph - th) * 0.5 + 0.5;
    draw_text(
        pixmap,
        tx,
        ty,
        &lead,
        scale,
        Color::from_rgba8(244, 247, 255, 242),
    );
    draw_text(
        pixmap,
        tx + lead_w,
        ty,
        tail,
        scale,
        Color::from_rgba8(168, 180, 200, 210),
    );
}

/// Pure-Rust cross-platform 120fps Liquid Glass overlay frame renderer.
///
/// Clears `pixmap` to transparent RGBA and paints all active Coach annotations, click shockwaves,
/// tapered Higgsfield cursor trails, vector cursors + frosted status pills, and the subtle
/// top-center pill (`N active · Esc ×2 stop`). When `!frame.has_active_motion`, leaves the
/// pixmap 100% transparent.
pub fn render_overlay_frame(pixmap: &mut Pixmap, frame: &OverlayFrame) {
    pixmap.fill(Color::TRANSPARENT);
    if !frame.has_active_motion {
        return;
    }

    // 1. Coach Mode annotations
    for mark in &frame.annotations {
        render_annotation(pixmap, mark);
    }

    // 2. Dual-ring liquid click shockwaves
    for ripple in &frame.ripples {
        render_ripple(pixmap, ripple);
    }

    // 3. Tapered glowing motion trails (underneath all cursor tips for crisp layering)
    let mut active_count = 0usize;
    let mut lead_accent = [0x38, 0xBD, 0xF8, 0xFF];
    for cursor in &frame.cursors {
        if cursor.visible_on_overlay {
            if active_count == 0 {
                lead_accent = cursor.rgba;
            }
            active_count += 1;
            render_cursor_trail(pixmap, cursor);
        }
    }

    // 4. Sleek vector cursors + frosted obsidian status pills
    for cursor in &frame.cursors {
        if cursor.visible_on_overlay {
            render_cursor_and_pill(pixmap, cursor);
        }
    }

    // 5. Subtle top-center pill (ONLY while at least 1 cursor is active)
    if active_count > 0 {
        render_top_center_pill(pixmap, active_count, lead_accent);
    }
}

/// Snapshot `SharedPhysics` and render the overlay frame into `pixmap`.
pub fn render_overlay_from_physics(pixmap: &mut Pixmap, physics: &SharedPhysics) -> OverlayFrame {
    let frame = {
        let guard = physics.lock().expect("physics mutex poisoned");
        guard.snapshot_frame()
    };
    render_overlay_frame(pixmap, &frame);
    frame
}

// ---------------------------------------------------------------------------
// Cross-Platform Reusable GlassRenderer (V3_RUST_ARCHITECTURE.md §3.2)
// ---------------------------------------------------------------------------

/// Cross-platform pure `tiny-skia` Liquid Glass renderer with reusable overlay & dock buffers.
pub struct GlassRenderer {
    overlay_pixmap: Pixmap,
    dock_pixmap: Pixmap,
}

impl GlassRenderer {
    /// Allocate reusable `Pixmap` buffers for the fullscreen overlay and right-side dock capsule.
    pub fn new(overlay_w: u32, overlay_h: u32) -> Self {
        let w = overlay_w.max(1);
        let h = overlay_h.max(1);
        let overlay_pixmap =
            Pixmap::new(w, h).unwrap_or_else(|| Pixmap::new(1, 1).expect("1x1 pixmap"));
        let dock_pixmap = Pixmap::new(DOCK_WIDTH, DOCK_HEIGHT)
            .unwrap_or_else(|| Pixmap::new(50, 260).expect("dock pixmap"));
        Self {
            overlay_pixmap,
            dock_pixmap,
        }
    }

    /// Resize the fullscreen overlay pixmap when monitor resolution changes.
    pub fn resize_overlay(&mut self, w: u32, h: u32) {
        let nw = w.max(1);
        let nh = h.max(1);
        if self.overlay_pixmap.width() != nw || self.overlay_pixmap.height() != nh {
            if let Some(pm) = Pixmap::new(nw, nh) {
                self.overlay_pixmap = pm;
            }
        }
    }

    /// Render active cursors, 14-pt tapered glowing trails, `180ms` dual-ring click shockwaves,
    /// and `AnnotationMark`s onto a premultiplied RGBA `tiny_skia::Pixmap`.
    pub fn render_overlay_rgba(&mut self, frame: &OverlayFrame) -> &[u8] {
        render_overlay_frame(&mut self.overlay_pixmap, frame);
        self.overlay_pixmap.data()
    }

    /// Render the monochrome Obsidian (`#0E1016` @ ~82% alpha, `1px` specular white border)
    /// right-side capsule dock with 6 cursor slots, idle breathing, and `240ms` landing shimmers.
    pub fn render_dock_rgba(&mut self, frame: &OverlayFrame) -> (u32, u32, &[u8]) {
        render_dock_frame(&mut self.dock_pixmap, frame, None);
        (
            self.dock_pixmap.width(),
            self.dock_pixmap.height(),
            self.dock_pixmap.data(),
        )
    }

    /// Swizzle premultiplied RGBA -> premultiplied BGRA in-place for Win32 `UpdateLayeredWindow`.
    #[inline]
    pub fn rgba_to_bgra_in_place(buf: &mut [u8]) {
        rgba_to_bgra_in_place(buf);
    }

    /// Read-only access to the underlying overlay `Pixmap`.
    pub fn overlay_pixmap(&self) -> &Pixmap {
        &self.overlay_pixmap
    }

    /// Read-only access to the underlying dock `Pixmap`.
    pub fn dock_pixmap(&self) -> &Pixmap {
        &self.dock_pixmap
    }
}

// ---------------------------------------------------------------------------
// Win32 Native UpdateLayeredWindow Click-Through MultiCursorOverlay
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win32_overlay {
    use std::ffi::c_void;
    use std::mem::size_of;

    use tiny_skia::Pixmap;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics, RegisterClassExW,
        SetWindowDisplayAffinity, SetWindowPos, ShowWindow, UpdateLayeredWindow, CS_HREDRAW,
        CS_VREDRAW, HMENU, HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA,
        WDA_EXCLUDEFROMCAPTURE, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    use super::{copy_rgba_to_bgra, render_overlay_frame};
    use crate::physics::OverlayFrame;

    fn wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Reusable 32-bpp premultiplied BGRA top-down DIBSection for zero-alloc `UpdateLayeredWindow`.
    pub(crate) struct LayeredSurface {
        pub(crate) mem_dc: HDC,
        hbmp: HBITMAP,
        old_obj: HGDIOBJ,
        bits: *mut u8,
        pub(crate) width: u32,
        pub(crate) height: u32,
    }

    impl LayeredSurface {
        pub(crate) fn new(width: u32, height: u32) -> Result<Self, String> {
            let w = width.max(1);
            let h = height.max(1);
            unsafe {
                let screen_dc = GetDC(HWND::default());
                let mem_dc = CreateCompatibleDC(screen_dc);
                if mem_dc.is_invalid() {
                    if !screen_dc.is_invalid() {
                        ReleaseDC(HWND::default(), screen_dc);
                    }
                    return Err("CreateCompatibleDC failed".to_string());
                }

                let mut bmi = BITMAPINFO::default();
                bmi.bmiHeader = BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // Top-down DIB matching tiny-skia row order
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: (w * h * 4),
                    ..Default::default()
                };

                let mut bits_ptr: *mut c_void = std::ptr::null_mut();
                let hbmp = CreateDIBSection(
                    mem_dc,
                    &bmi,
                    DIB_RGB_COLORS,
                    &mut bits_ptr,
                    HANDLE::default(),
                    0,
                )
                .map_err(|e| {
                    let _ = DeleteDC(mem_dc);
                    if !screen_dc.is_invalid() {
                        ReleaseDC(HWND::default(), screen_dc);
                    }
                    format!("CreateDIBSection failed: {e}")
                })?;

                if !screen_dc.is_invalid() {
                    ReleaseDC(HWND::default(), screen_dc);
                }

                if bits_ptr.is_null() {
                    let _ = DeleteObject(hbmp);
                    let _ = DeleteDC(mem_dc);
                    return Err("CreateDIBSection returned null pixel pointer".to_string());
                }

                let old_obj = SelectObject(mem_dc, hbmp);
                Ok(Self {
                    mem_dc,
                    hbmp,
                    old_obj,
                    bits: bits_ptr as *mut u8,
                    width: w,
                    height: h,
                })
            }
        }

        #[inline]
        pub(crate) fn bgra_slice_mut(&mut self) -> &mut [u8] {
            let len = (self.width as usize) * (self.height as usize) * 4;
            unsafe { std::slice::from_raw_parts_mut(self.bits, len) }
        }

        /// Copy premultiplied RGBA pixmap into this BGRA DIBSection and call `UpdateLayeredWindow`.
        pub(crate) fn present_to_hwnd(
            &mut self,
            hwnd: HWND,
            pixmap: &Pixmap,
            dst_x: i32,
            dst_y: i32,
        ) {
            if pixmap.width() != self.width || pixmap.height() != self.height {
                return;
            }
            copy_rgba_to_bgra(pixmap.data(), self.bgra_slice_mut());

            let pt_dst = POINT { x: dst_x, y: dst_y };
            let size = SIZE {
                cx: self.width as i32,
                cy: self.height as i32,
            };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            unsafe {
                let _ = UpdateLayeredWindow(
                    hwnd,
                    HDC::default(),
                    Some(&pt_dst),
                    Some(&size),
                    self.mem_dc,
                    Some(&pt_src),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
            }
        }
    }

    impl Drop for LayeredSurface {
        fn drop(&mut self) {
            unsafe {
                if !self.mem_dc.is_invalid() {
                    if !self.old_obj.is_invalid() {
                        let _ = SelectObject(self.mem_dc, self.old_obj);
                    }
                    if !self.hbmp.is_invalid() {
                        let _ = DeleteObject(self.hbmp);
                    }
                    let _ = DeleteDC(self.mem_dc);
                }
            }
        }
    }

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    /// Native Windows 11 120fps `UpdateLayeredWindow` click-through fullscreen cursor overlay.
    pub struct MultiCursorOverlay {
        hwnd: HWND,
        left: i32,
        top: i32,
        width: u32,
        height: u32,
        pixmap: Pixmap,
        surface: LayeredSurface,
        visible: bool,
    }

    impl MultiCursorOverlay {
        /// Create the hidden (`SW_HIDE`) fullscreen click-through Win32 overlay window.
        pub fn new(width: u32, height: u32) -> Result<Self, String> {
            unsafe {
                let w = if width > 0 {
                    width
                } else {
                    GetSystemMetrics(SM_CXSCREEN).max(320) as u32
                };
                let h = if height > 0 {
                    height
                } else {
                    GetSystemMetrics(SM_CYSCREEN).max(240) as u32
                };

                let hmodule = GetModuleHandleW(PCWSTR::null())
                    .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
                let hinstance = HINSTANCE(hmodule.0);

                let class_name = wide_null("AetherLiquidOverlayClass");
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(overlay_wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                // RegisterClassExW returns 0 if already registered — safe to proceed
                let _ = RegisterClassExW(&wc);

                let ex_style = WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE;

                let title = wide_null("Aether Liquid Overlay");
                let hwnd = CreateWindowExW(
                    ex_style,
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    WS_POPUP,
                    0,
                    0,
                    w as i32,
                    h as i32,
                    HWND::default(),
                    HMENU::default(),
                    hinstance,
                    None,
                )
                .map_err(|e| format!("CreateWindowExW(overlay) failed: {e}"))?;

                // Best-effort capture exclusion so screenshots never see our own cursors
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

                // CRITICAL: Always start hidden (SW_HIDE) -> 0% idle CPU & zero click blocking
                let _ = ShowWindow(hwnd, SW_HIDE);

                let pixmap = Pixmap::new(w, h)
                    .ok_or_else(|| format!("Failed to allocate overlay pixmap {w}x{h}"))?;
                let surface = LayeredSurface::new(w, h)?;

                Ok(Self {
                    hwnd,
                    left: 0,
                    top: 0,
                    width: w,
                    height: h,
                    pixmap,
                    surface,
                    visible: false,
                })
            }
        }

        /// Present `frame` to the layered window, auto-showing on active motion and
        /// **IMMEDIATELY** calling `ShowWindow(hwnd, SW_HIDE)` the moment motion ends.
        pub fn present_frame(&mut self, frame: &OverlayFrame) {
            if !frame.has_active_motion {
                self.hide_immediately();
                return;
            }

            render_overlay_frame(&mut self.pixmap, frame);
            self.surface
                .present_to_hwnd(self.hwnd, &self.pixmap, self.left, self.top);

            if !self.visible {
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                    let _ = SetWindowPos(
                        self.hwnd,
                        HWND_TOPMOST,
                        self.left,
                        self.top,
                        self.width as i32,
                        self.height as i32,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                }
                self.visible = true;
            }
        }

        /// Immediately hide the overlay window (`SW_HIDE`) — called on idle & `Esc ×2` stop.
        pub fn hide_immediately(&mut self) {
            if self.visible {
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
                self.visible = false;
            }
        }

        /// Resize the overlay surface if monitor geometry changes.
        pub fn resize(&mut self, width: u32, height: u32) {
            let nw = width.max(1);
            let nh = height.max(1);
            if nw == self.width && nh == self.height {
                return;
            }
            if let (Some(pm), Ok(surf)) = (Pixmap::new(nw, nh), LayeredSurface::new(nw, nh)) {
                self.pixmap = pm;
                self.surface = surf;
                self.width = nw;
                self.height = nh;
            }
        }

        #[inline]
        pub fn is_visible(&self) -> bool {
            self.visible
        }

        #[inline]
        pub fn hwnd(&self) -> HWND {
            self.hwnd
        }

        #[inline]
        pub fn pixmap(&self) -> &Pixmap {
            &self.pixmap
        }

        #[inline]
        pub fn rgba_bytes(&self) -> &[u8] {
            self.pixmap.data()
        }
    }

    impl Drop for MultiCursorOverlay {
        fn drop(&mut self) {
            self.hide_immediately();
            unsafe {
                if !self.hwnd.is_invalid() {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
        }
    }
}

#[cfg(windows)]
pub(crate) use win32_overlay::LayeredSurface;
#[cfg(windows)]
pub use win32_overlay::MultiCursorOverlay;

// ---------------------------------------------------------------------------
// Headless Cross-Platform MultiCursorOverlay (Linux / Tests)
// ---------------------------------------------------------------------------

#[cfg(not(windows))]
pub struct MultiCursorOverlay {
    width: u32,
    height: u32,
    pixmap: Pixmap,
    visible: bool,
}

#[cfg(not(windows))]
impl MultiCursorOverlay {
    /// Create a headless `MultiCursorOverlay` starting hidden (`visible = false`).
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
        let w = width.max(1);
        let h = height.max(1);
        let pixmap = Pixmap::new(w, h)
            .ok_or_else(|| format!("Failed to allocate headless overlay pixmap {w}x{h}"))?;
        Ok(Self {
            width: w,
            height: h,
            pixmap,
            visible: false,
        })
    }

    /// Render `frame` onto the internal `Pixmap` and mirror Win32 auto-show / auto-hide rules.
    pub fn present_frame(&mut self, frame: &OverlayFrame) {
        if !frame.has_active_motion {
            self.hide_immediately();
            return;
        }
        render_overlay_frame(&mut self.pixmap, frame);
        self.visible = true;
    }

    /// Immediately hide the overlay and clear pixels.
    pub fn hide_immediately(&mut self) {
        if self.visible {
            self.pixmap.fill(Color::TRANSPARENT);
            self.visible = false;
        }
    }

    /// Resize the headless overlay buffer.
    pub fn resize(&mut self, width: u32, height: u32) {
        let nw = width.max(1);
        let nh = height.max(1);
        if nw != self.width || nh != self.height {
            if let Some(pm) = Pixmap::new(nw, nh) {
                self.pixmap = pm;
                self.width = nw;
                self.height = nh;
            }
        }
    }

    #[inline]
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    #[inline]
    pub fn pixmap(&self) -> &Pixmap {
        &self.pixmap
    }

    #[inline]
    pub fn rgba_bytes(&self) -> &[u8] {
        self.pixmap.data()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::{PhysicsEngine, FRAME_DT_120HZ};
    use crate::protocol::{AnnotationKind, AnnotationMark, CursorRole, PaceMode};

    fn count_nonzero_alpha(data: &[u8]) -> usize {
        data.chunks_exact(4).filter(|px| px[3] > 0).count()
    }

    #[test]
    fn rgba_to_bgra_swizzle_preserves_ice_cyan_for_win32_dib() {
        // Ice Cyan #38BDF8 premultiplied RGBA -> BGRA must be [0xF8, 0xBD, 0x38, 0xFF]
        let mut buf = [0x38u8, 0xBD, 0xF8, 0xFF, 0xAA, 0x22, 0x11, 0x80];
        rgba_to_bgra_in_place(&mut buf);
        assert_eq!(buf, [0xF8, 0xBD, 0x38, 0xFF, 0x11, 0x22, 0xAA, 0x80]);

        let src = [0x38u8, 0xBD, 0xF8, 0xFF];
        let mut dst = [0u8; 4];
        copy_rgba_to_bgra(&src, &mut dst);
        assert_eq!(dst, [0xF8, 0xBD, 0x38, 0xFF]);
    }

    #[test]
    fn overlay_starts_hidden_renders_active_higgsfield_motion_and_autohides_on_dock() {
        let mut engine = PhysicsEngine::new(1280, 720, PaceMode::Fast);
        let mut overlay = MultiCursorOverlay::new(1280, 720).expect("overlay");

        // Starts SW_HIDE
        assert!(!overlay.is_visible());

        // Idle frame keeps overlay hidden with 0 non-transparent pixels
        let idle = engine.snapshot_frame();
        overlay.present_frame(&idle);
        assert!(!overlay.is_visible());
        assert_eq!(count_nonzero_alpha(overlay.rgba_bytes()), 0);

        // Launch 2 cursors with labels and click shockwave + Coach annotation
        engine.launch_cursor(
            0,
            420.0,
            260.0,
            CursorRole::Navigator,
            Some("Drums"),
            Some("#38BDF8"),
            Some("writing hats"),
        );
        engine.launch_cursor(
            1,
            780.0,
            440.0,
            CursorRole::Worker,
            Some("Bass"),
            Some("#A78BFA"),
            Some("808 glide"),
        );
        engine.add_annotation(AnnotationMark {
            id: "coach-1".to_string(),
            kind: AnnotationKind::Box,
            x: 300.0,
            y: 200.0,
            w: 180.0,
            h: 90.0,
            text: "Channel Rack".to_string(),
            color_hex: "#34D399".to_string(),
            ttl_ms: 2000,
            raw_px: false,
        });

        // Step several 120fps frames so trails populate & click triggers
        let mut frame = engine.snapshot_frame();
        for i in 0..10 {
            frame = engine.tick(FRAME_DT_120HZ);
            if i == 6 {
                engine.trigger_click(0, Some((420.0, 260.0)), Some("hit"));
            }
        }
        assert!(frame.has_active_motion);
        overlay.present_frame(&frame);
        assert!(overlay.is_visible());

        let active_pixels = count_nonzero_alpha(overlay.rgba_bytes());
        assert!(
            active_pixels > 2000,
            "Expected trails, cursors, pills, shockwave, and annotation pixels; got {active_pixels}"
        );

        // Recall all cursors to dock -> after 0.12s return arc, overlay MUST immediately auto-hide!
        engine.recall_all_to_dock();
        for _ in 0..24 {
            frame = engine.tick(FRAME_DT_120HZ);
            overlay.present_frame(&frame);
        }
        assert!(!frame.has_active_motion);
        assert!(
            !overlay.is_visible(),
            "Overlay MUST call SW_HIDE immediately once all cursors return to dock"
        );
        assert_eq!(count_nonzero_alpha(overlay.rgba_bytes()), 0);
    }

    #[test]
    fn glass_renderer_renders_both_overlay_and_dock_buffers() {
        let mut renderer = GlassRenderer::new(800, 600);
        let mut engine = PhysicsEngine::new(800, 600, PaceMode::Insane);
        engine.launch_cursor(0, 240.0, 300.0, CursorRole::Navigator, Some("Nav"), None, Some("go"));
        let frame = engine.tick(0.05);

        let overlay_rgba = renderer.render_overlay_rgba(&frame);
        assert_eq!(overlay_rgba.len(), 800 * 600 * 4);
        assert!(count_nonzero_alpha(overlay_rgba) > 500);

        let (dw, dh, dock_rgba) = renderer.render_dock_rgba(&frame);
        assert_eq!(dw, DOCK_WIDTH);
        assert_eq!(dh, DOCK_HEIGHT);
        assert_eq!(dock_rgba.len(), (dw * dh * 4) as usize);
        assert!(count_nonzero_alpha(dock_rgba) > 1000);
    }

    #[test]
    fn sample_background_tint_adapts_between_dark_and_bright_surfaces() {
        let dark_bg = vec![10u8, 12, 24, 255].repeat(64);
        let bright_bg = vec![240u8, 244, 250, 255].repeat(64);

        let dark_tint = sample_background_tint(&dark_bg);
        let bright_tint = sample_background_tint(&bright_bg);

        assert!(
            bright_tint[3] > dark_tint[3],
            "Bright backgrounds should increase frosting alpha for readability ({bright_tint:?} vs {dark_tint:?})"
        );
        assert!(bright_tint[0] > dark_tint[0]);
        assert!(bright_tint[2] > dark_tint[2]);

        // Empty slice falls back safely without panicking
        let fallback = sample_background_tint(&[]);
        assert_eq!(fallback.len(), 4);
    }

    #[test]
    fn overlay_renders_listening_rms_rings_and_thinking_shimmer() {
        let mut engine = PhysicsEngine::new_with_mode(640, 480, crate::protocol::OperatingMode::Skydive);
        engine.launch_cursor(0, 320.0, 240.0, CursorRole::Navigator, Some("Aether"), None, Some("listening"));
        let base_frame = engine.tick(0.05);

        let mut base_pm = Pixmap::new(640, 480).unwrap();
        render_overlay_frame(&mut base_pm, &base_frame);

        let mut cue_frame = base_frame.clone();
        cue_frame.listening_rms = 0.75;
        cue_frame.thinking_shimmer = true;
        cue_frame.thinking_shimmer_phase = 0.5;
        if let Some(c) = cue_frame.cursors.get_mut(0) {
            c.listening_rms = 0.75;
            c.thinking_shimmer = true;
            c.thinking_shimmer_phase = 0.5;
        }

        let mut cue_pm = Pixmap::new(640, 480).unwrap();
        render_overlay_frame(&mut cue_pm, &cue_frame);

        let base_lit = count_nonzero_alpha(base_pm.data());
        let cue_lit = count_nonzero_alpha(cue_pm.data());
        assert!(
            cue_lit > base_lit + 200,
            "Expected listening_rms voice rings to add visible halo pixels ({cue_lit} vs {base_lit})"
        );
        assert_ne!(base_pm.data(), cue_pm.data());
    }
}
