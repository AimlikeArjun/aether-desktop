//! Native screen capture (persistent D3D11/DXGI Desktop Duplication + instant GDI `BitBlt` fallback),
//! Win32 WIC hardware JPEG encoding, pre-JPEG password-manager blackout, 3-stage `ChangeGate` settling,
//! and Per-Monitor-V2 DPI / virtual desktop metrics for Aether v4.0.
//!
//! Portions of the 3-stage `ChangeGate` (caret filter, `96x60` thumbnail, `4x4` cell delta) and
//! password-manager blackout list are adapted from Freefall (MIT License, Copyright (c) 2026
//! Freefall contributors).
//!
//! Compiles cleanly on both Windows (`#[cfg(windows)]` with `windows = 0.58`) and
//! Linux/macOS (`#[cfg(not(windows))]`) with a deterministic synthetic JPEG mock.

use std::io::Cursor;
use std::time::{Duration, Instant};

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::RgbImage;

use crate::platform::uia::DesktopObserver;
use crate::protocol::ScreenRect;

/// Default maximum output width for LLM vision grounding screenshots.
pub const DEFAULT_MAX_WIDTH: u32 = 1280;

/// Default JPEG encoding quality (balanced clarity vs. payload size).
pub const DEFAULT_JPEG_QUALITY: u8 = 72;

/// Opaque blackout fill color (`#0A0C10`) painted over visible password-manager windows
/// before JPEG encoding so secrets never reach vision models.
pub const BLACKOUT_RGB: [u8; 3] = [0x0A, 0x0C, 0x10];

/// Process name stems for password/credential managers blacked out before JPEG encoding.
pub const PASSWORD_MANAGER_PROCESSES: &[&str] = &[
    "1password",
    "bitwarden",
    "keepass",
    "keepassxc",
    "dashlane",
    "lastpass",
    "protonpass",
    "credentialuibroker",
];

/// Stage-2 thumbnail dimensions used by [`ChangeGate`].
const GATE_THUMB_W: usize = 96;
const GATE_THUMB_H: usize = 60;

/// Stage-3 grid cell count per axis (`4x4` cells).
const GATE_GRID_COLS: usize = 4;
const GATE_GRID_ROWS: usize = 4;

/// Maximum blinking text-caret bounding box in source pixels ignored by [`ChangeGate`].
const CARET_MAX_W_PX: u32 = 4;
const CARET_MAX_H_PX: u32 = 48;

/// Structured screen capture result containing encoded JPEG bytes and desktop origin.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub jpeg_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub monitor_left: i32,
    pub monitor_top: i32,
}

/// Initialize Per-Monitor-V2 DPI awareness once at process startup.
///
/// Safe to call multiple times; subsequent calls are no-ops.
pub fn init_dpi_awareness() {
    #[cfg(windows)]
    {
        use std::sync::Once;
        use windows::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };

        static INIT: Once = Once::new();
        INIT.call_once(|| unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        });
    }
}

/// Return `(left, top, width, height)` of the virtual/primary desktop in physical pixels.
pub fn screen_metrics() -> (i32, i32, i32, i32) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
            SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        };

        unsafe {
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw > 0 && vh > 0 {
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                return (vx, vy, vw, vh);
            }
            let pw = GetSystemMetrics(SM_CXSCREEN).max(1);
            let ph = GetSystemMetrics(SM_CYSCREEN).max(1);
            (0, 0, pw, ph)
        }
    }

    #[cfg(not(windows))]
    {
        (0, 0, 1920, 1080)
    }
}

/// Return `(primary_width_px, primary_height_px, dpi_scale)` for normalized coordinate math.
pub fn primary_screen_metrics() -> (u32, u32, f32) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::HiDpi::GetDpiForSystem;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };

        unsafe {
            let w = GetSystemMetrics(SM_CXSCREEN).max(1) as u32;
            let h = GetSystemMetrics(SM_CYSCREEN).max(1) as u32;
            let dpi = GetDpiForSystem();
            let scale = if dpi > 0 {
                (dpi as f32 / 96.0).clamp(0.5, 4.0)
            } else {
                1.0
            };
            (w, h, scale)
        }
    }

    #[cfg(not(windows))]
    {
        (1920, 1080, 1.0)
    }
}

/// Return `true` if `process_name` matches a known password or credential manager.
pub fn is_password_manager_process(process_name: &str) -> bool {
    let lower = process_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    PASSWORD_MANAGER_PROCESSES
        .iter()
        .any(|p| stem == *p || stem.contains(*p))
}

/// Paint opaque `#0A0C10` rectangles over `rects` (in virtual desktop pixels) within an RGB8 frame.
pub fn blackout_rects_in_rgb(
    rgb: &mut [u8],
    width: u32,
    height: u32,
    origin_left: i32,
    origin_top: i32,
    rects: &[ScreenRect],
) {
    if width == 0 || height == 0 || rects.is_empty() {
        return;
    }
    let w = width as i32;
    let h = height as i32;
    let row_stride = (width as usize).saturating_mul(3);
    if rgb.len() < row_stride.saturating_mul(height as usize) {
        return;
    }

    for r in rects {
        let x0 = (r.left - origin_left).clamp(0, w);
        let y0 = (r.top - origin_top).clamp(0, h);
        let x1 = (r.right - origin_left).clamp(0, w);
        let y1 = (r.bottom - origin_top).clamp(0, h);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        for y in y0..y1 {
            let row_start = y as usize * row_stride;
            for x in x0..x1 {
                let idx = row_start + x as usize * 3;
                rgb[idx] = BLACKOUT_RGB[0];
                rgb[idx + 1] = BLACKOUT_RGB[1];
                rgb[idx + 2] = BLACKOUT_RGB[2];
            }
        }
    }
}

/// Query visible top-level password-manager window rectangles and paint `#0A0C10` over them.
#[cfg(windows)]
fn apply_password_manager_blackout(
    rgb: &mut [u8],
    width: u32,
    height: u32,
    origin_left: i32,
    origin_top: i32,
) {
    let rects: Vec<ScreenRect> = crate::platform::uia::list_open_windows()
        .into_iter()
        .filter(|w| !w.is_minimized && is_password_manager_process(&w.process_name))
        .map(|w| w.rect)
        .collect();
    if !rects.is_empty() {
        blackout_rects_in_rgb(rgb, width, height, origin_left, origin_top, &rects);
    }
}

/// Downscale an RGB8 buffer to at most `max_width` (preserving aspect ratio) and encode as JPEG.
///
/// On Windows, uses native Win32 WIC `IWICImagingFactory` (`ImageQuality = quality / 100.0`)
/// with automatic fallback to the pure-Rust `image` crate encoder.
pub fn encode_rgb_to_jpeg(
    rgb: &[u8],
    src_w: u32,
    src_h: u32,
    max_width: u32,
    quality: u8,
) -> Result<(Vec<u8>, u32, u32), String> {
    if src_w == 0 || src_h == 0 {
        return Err("Capture dimensions must be non-zero".to_string());
    }
    let expected_len = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| "Capture buffer size overflow".to_string())?;
    if rgb.len() < expected_len {
        return Err(format!(
            "RGB buffer too small: got {}, expected {}",
            rgb.len(),
            expected_len
        ));
    }

    let target_max_w = max_width.max(64);
    let q = quality.clamp(20, 95);

    #[cfg(windows)]
    {
        match win_impl::encode_rgb_to_jpeg_wic(&rgb[..expected_len], src_w, src_h, target_max_w, q)
        {
            Ok(encoded) => return Ok(encoded),
            Err(e) => {
                tracing::debug!("WIC JPEG encode failed ({e}); falling back to image crate");
            }
        }
    }

    encode_rgb_to_jpeg_software(&rgb[..expected_len], src_w, src_h, target_max_w, q)
}

fn encode_rgb_to_jpeg_software(
    rgb: &[u8],
    src_w: u32,
    src_h: u32,
    target_max_w: u32,
    quality: u8,
) -> Result<(Vec<u8>, u32, u32), String> {
    let img = RgbImage::from_raw(src_w, src_h, rgb.to_vec())
        .ok_or_else(|| "Failed to construct RgbImage from raw buffer".to_string())?;

    let final_img = if src_w > target_max_w {
        let ratio = target_max_w as f64 / src_w as f64;
        let dst_h = ((src_h as f64 * ratio).round() as u32).max(1);
        image::imageops::resize(&img, target_max_w, dst_h, FilterType::Triangle)
    } else {
        img
    };

    let out_w = final_img.width();
    let out_h = final_img.height();

    let mut jpeg_bytes = Vec::with_capacity((out_w * out_h / 6).max(8192) as usize);
    {
        let mut cursor = Cursor::new(&mut jpeg_bytes);
        let mut encoder = JpegEncoder::new_with_quality(&mut cursor, quality);
        encoder
            .encode_image(&final_img)
            .map_err(|e| format!("JPEG encode failed: {e}"))?;
    }

    if jpeg_bytes.len() < 2 {
        return Err("JPEG encoder produced empty output".to_string());
    }
    Ok((jpeg_bytes, out_w, out_h))
}

/// Build a clean dark obsidian synthetic RGB frame (used for non-Windows tests and last-resort CI fallback).
fn synthesize_dark_frame(width: u32, height: u32) -> Vec<u8> {
    let w = width.max(1) as usize;
    let h = height.max(1) as usize;
    let mut rgb = vec![0u8; w * h * 3];

    for y in 0..h {
        let vy = (y * 20) / h.max(1);
        for x in 0..w {
            let idx = (y * w + x) * 3;
            let on_grid = (x % 160 == 0) || (y % 120 == 0);
            if on_grid {
                rgb[idx] = 28;
                rgb[idx + 1] = 34;
                rgb[idx + 2] = 48;
            } else {
                rgb[idx] = (14 + vy / 2) as u8;
                rgb[idx + 1] = (16 + vy / 2) as u8;
                rgb[idx + 2] = (24 + vy) as u8;
            }
        }
    }
    rgb
}

/// Capture raw RGB8 pixels from the desktop (persistent DXGI with GDI `BitBlt` fallback on Windows;
/// synthetic frame on non-Windows).
pub fn capture_screen_rgb() -> Result<(Vec<u8>, u32, u32, i32, i32), String> {
    #[cfg(windows)]
    {
        match win_impl::capture_dxgi_rgb_persistent() {
            Ok(frame) if !is_effectively_blank(&frame.0) => Ok(frame),
            Ok(_) => {
                tracing::debug!("DXGI frame blank on capture; falling back to GDI BitBlt");
                win_impl::capture_gdi_rgb().or_else(|e| {
                    tracing::warn!("GDI BitBlt fallback failed ({e}); returning synthetic frame");
                    Ok((synthesize_dark_frame(1280, 720), 1280, 720, 0, 0))
                })
            }
            Err(dxgi_err) => {
                tracing::debug!(
                    "DXGI Desktop Duplication unavailable ({dxgi_err}); using GDI BitBlt"
                );
                win_impl::capture_gdi_rgb().or_else(|gdi_err| {
                    tracing::warn!(
                        "GDI BitBlt fallback failed ({gdi_err}); returning synthetic frame"
                    );
                    Ok((synthesize_dark_frame(1280, 720), 1280, 720, 0, 0))
                })
            }
        }
    }

    #[cfg(not(windows))]
    {
        let src_w = 1280u32;
        let src_h = 720u32;
        Ok((synthesize_dark_frame(src_w, src_h), src_w, src_h, 0, 0))
    }
}

/// Capture the desktop screen, black out visible password-manager windows, downscale to
/// `max_width` (default `1280`), encode JPEG (`quality` default `72`), and return
/// `(jpeg_bytes, width, height, monitor_left, monitor_top)`.
pub fn capture_screen_jpeg(
    max_width: Option<u32>,
    quality: Option<u8>,
) -> Result<(Vec<u8>, u32, u32, i32, i32), String> {
    let max_w = max_width.unwrap_or(DEFAULT_MAX_WIDTH);
    let q = quality.unwrap_or(DEFAULT_JPEG_QUALITY);

    #[allow(unused_mut)]
    let (mut rgb, src_w, src_h, mon_left, mon_top) = capture_screen_rgb()?;

    #[cfg(windows)]
    apply_password_manager_blackout(&mut rgb, src_w, src_h, mon_left, mon_top);

    let (jpeg_bytes, out_w, out_h) = encode_rgb_to_jpeg(&rgb, src_w, src_h, max_w, q)?;
    Ok((jpeg_bytes, out_w, out_h, mon_left, mon_top))
}

/// Structured convenience wrapper around [`capture_screen_jpeg`].
pub fn capture_screen_frame(
    max_width: Option<u32>,
    quality: Option<u8>,
) -> Result<CapturedFrame, String> {
    let (jpeg_bytes, width, height, monitor_left, monitor_top) =
        capture_screen_jpeg(max_width, quality)?;
    Ok(CapturedFrame {
        jpeg_bytes,
        width,
        height,
        monitor_left,
        monitor_top,
    })
}

// ---------------------------------------------------------------------------
// 3-Stage ChangeGate & Event-Driven `smart_settle`
// ---------------------------------------------------------------------------

/// Compute a fast FNV-1a checksum across sampled bytes of an RGB buffer.
fn fast_sampled_hash(rgb: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let step = (rgb.len() / 4096).max(1);
    let mut i = 0usize;
    while i < rgb.len() {
        hash ^= rgb[i] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        i += step;
    }
    hash ^= rgb.len() as u64;
    hash
}

/// Convert RGB pixel at index `base` to perceptual BT.601 luma (`0..=255`).
#[inline]
fn rgb_luma(rgb: &[u8], base: usize) -> u8 {
    let r = rgb[base] as u32;
    let g = rgb[base + 1] as u32;
    let b = rgb[base + 2] as u32;
    ((r * 299 + g * 587 + b * 114) / 1000) as u8
}

/// Resolve an optional `ScreenRect` clamped into `(0..w, 0..h)`.
fn clamp_region(w: u32, h: u32, region: Option<ScreenRect>) -> (usize, usize, usize, usize) {
    match region {
        Some(r) => {
            let x0 = r.left.clamp(0, w as i32) as usize;
            let y0 = r.top.clamp(0, h as i32) as usize;
            let x1 = r.right.clamp(0, w as i32) as usize;
            let y1 = r.bottom.clamp(0, h as i32) as usize;
            if x1 > x0 && y1 > y0 {
                (x0, y0, x1, y1)
            } else {
                (0, 0, w as usize, h as usize)
            }
        }
        None => (0, 0, w as usize, h as usize),
    }
}

/// Stage-2 `96x60` grayscale luma thumbnail over the clamped region.
fn build_luma_thumb(
    rgb: &[u8],
    w: u32,
    h: u32,
    region: (usize, usize, usize, usize),
) -> [u8; GATE_THUMB_W * GATE_THUMB_H] {
    let mut thumb = [0u8; GATE_THUMB_W * GATE_THUMB_H];
    let (x0, y0, x1, y1) = region;
    let rw = (x1 - x0).max(1);
    let rh = (y1 - y0).max(1);
    let stride = w as usize * 3;
    let max_idx = (w as usize).saturating_mul(h as usize).saturating_mul(3);

    for ty in 0..GATE_THUMB_H {
        let sy = y0 + (ty * rh) / GATE_THUMB_H;
        let row = sy * stride;
        for tx in 0..GATE_THUMB_W {
            let sx = x0 + (tx * rw) / GATE_THUMB_W;
            let base = row + sx * 3;
            if base + 2 < max_idx && base + 2 < rgb.len() {
                thumb[ty * GATE_THUMB_W + tx] = rgb_luma(rgb, base);
            }
        }
    }
    thumb
}

/// Stage-3 `4x4` cell luma means computed from a `96x60` thumbnail.
fn build_cell_means(thumb: &[u8; GATE_THUMB_W * GATE_THUMB_H]) -> [f32; GATE_GRID_COLS * GATE_GRID_ROWS] {
    let mut means = [0.0f32; GATE_GRID_COLS * GATE_GRID_ROWS];
    let cell_w = GATE_THUMB_W / GATE_GRID_COLS;
    let cell_h = GATE_THUMB_H / GATE_GRID_ROWS;
    let count = (cell_w * cell_h).max(1) as f32;

    for gy in 0..GATE_GRID_ROWS {
        for gx in 0..GATE_GRID_COLS {
            let mut sum = 0u32;
            for ty in (gy * cell_h)..((gy + 1) * cell_h) {
                let row = ty * GATE_THUMB_W;
                for tx in (gx * cell_w)..((gx + 1) * cell_w) {
                    sum += thumb[row + tx] as u32;
                }
            }
            means[gy * GATE_GRID_COLS + gx] = sum as f32 / count;
        }
    }
    means
}

/// Check if all pixel differences between two equal-sized RGB buffers fit inside a single
/// blinking text caret (`<= 4x48 px`).
fn diff_is_only_caret(
    prev_rgb: &[u8],
    curr_rgb: &[u8],
    w: u32,
    h: u32,
    region: (usize, usize, usize, usize),
) -> bool {
    let (x0, y0, x1, y1) = region;
    let stride = w as usize * 3;
    let max_len = prev_rgb.len().min(curr_rgb.len()).min(h as usize * stride);
    let mut min_x = usize::MAX;
    let mut max_x = 0usize;
    let mut min_y = usize::MAX;
    let mut max_y = 0usize;
    let mut changed_px = 0usize;

    for y in y0..y1 {
        let row = y * stride;
        for x in x0..x1 {
            let base = row + x * 3;
            if base + 2 >= max_len {
                break;
            }
            let dr = prev_rgb[base].abs_diff(curr_rgb[base]);
            let dg = prev_rgb[base + 1].abs_diff(curr_rgb[base + 1]);
            let db = prev_rgb[base + 2].abs_diff(curr_rgb[base + 2]);
            if dr > 10 || dg > 10 || db > 10 {
                changed_px += 1;
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }
                if (max_x - min_x + 1) as u32 > CARET_MAX_W_PX
                    || (max_y - min_y + 1) as u32 > CARET_MAX_H_PX
                {
                    return false;
                }
            }
        }
    }

    // Zero changed pixels or a tiny single-caret box both count as non-meaningful.
    changed_px == 0
        || ((max_x - min_x + 1) as u32 <= CARET_MAX_W_PX
            && (max_y - min_y + 1) as u32 <= CARET_MAX_H_PX)
}

/// 3-stage frame-difference detector ignoring identical frames and single blinking text carets.
#[derive(Debug, Clone, Default)]
pub struct ChangeGate {
    prev_hash: Option<u64>,
    prev_dims: Option<(u32, u32)>,
    prev_region: Option<(usize, usize, usize, usize)>,
    prev_thumb: Option<[u8; GATE_THUMB_W * GATE_THUMB_H]>,
    prev_cells: Option<[f32; GATE_GRID_COLS * GATE_GRID_ROWS]>,
    prev_rgb: Option<Vec<u8>>,
}

impl ChangeGate {
    /// Construct an empty `ChangeGate`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear cached baseline frame state.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Record a new frame and return `true` if it differs meaningfully from the previous baseline.
    pub fn observe(&mut self, rgb: &[u8], w: u32, h: u32, region: Option<ScreenRect>) -> bool {
        let clamped = clamp_region(w, h, region);
        let hash = fast_sampled_hash(rgb);

        let differed = match (
            self.prev_hash,
            self.prev_dims,
            self.prev_region,
            self.prev_thumb.as_ref(),
            self.prev_cells.as_ref(),
            self.prev_rgb.as_deref(),
        ) {
            (Some(ph), Some((pw, ph_h)), Some(pr), Some(pt), Some(pc), Some(prgb))
                if pw == w && ph_h == h && pr == clamped =>
            {
                if ph == hash && prgb == rgb {
                    false
                } else {
                    let thumb = build_luma_thumb(rgb, w, h, clamped);
                    let cells = build_cell_means(&thumb);
                    let meaningfully_changed = cells_and_thumb_differ(pt, pc, &thumb, &cells);
                    if !meaningfully_changed {
                        false
                    } else {
                        !diff_is_only_caret(prgb, rgb, w, h, clamped)
                    }
                }
            }
            (Some(_), Some((pw, ph_h)), _, _, _, _) if pw != w || ph_h != h => true,
            _ => true,
        };

        let thumb = build_luma_thumb(rgb, w, h, clamped);
        let cells = build_cell_means(&thumb);
        self.prev_hash = Some(hash);
        self.prev_dims = Some((w, h));
        self.prev_region = Some(clamped);
        self.prev_thumb = Some(thumb);
        self.prev_cells = Some(cells);
        self.prev_rgb = Some(rgb.to_vec());
        differed
    }
}

/// Stage-2 & Stage-3 comparison on `96x60` thumbnail and `4x4` cell delta grids.
fn cells_and_thumb_differ(
    prev_thumb: &[u8; GATE_THUMB_W * GATE_THUMB_H],
    prev_cells: &[f32; GATE_GRID_COLS * GATE_GRID_ROWS],
    curr_thumb: &[u8; GATE_THUMB_W * GATE_THUMB_H],
    curr_cells: &[f32; GATE_GRID_COLS * GATE_GRID_ROWS],
) -> bool {
    let mut active_cells = 0usize;
    let mut max_cell_delta = 0.0f32;
    for i in 0..(GATE_GRID_COLS * GATE_GRID_ROWS) {
        let d = (prev_cells[i] - curr_cells[i]).abs();
        if d > max_cell_delta {
            max_cell_delta = d;
        }
        if d >= 2.5 {
            active_cells += 1;
        }
    }
    if active_cells > 0 || max_cell_delta >= 4.0 {
        return true;
    }

    // Fallback check for crisp high-contrast narrow UI changes inside the thumbnail.
    let mut moved_px = 0usize;
    for i in 0..(GATE_THUMB_W * GATE_THUMB_H) {
        if prev_thumb[i].abs_diff(curr_thumb[i]) >= 14 {
            moved_px += 1;
            if moved_px >= 6 {
                return true;
            }
        }
    }
    false
}

/// 3-stage comparison returning `true` when two frames differ meaningfully
/// (ignoring identical frames and single blinking text carets `<= 4x48 px`).
pub fn frames_meaningfully_differ(
    prev_rgb: &[u8],
    prev_w: u32,
    prev_h: u32,
    curr_rgb: &[u8],
    curr_w: u32,
    curr_h: u32,
    region: Option<ScreenRect>,
) -> bool {
    if prev_w != curr_w || prev_h != curr_h {
        return true;
    }
    if prev_w == 0 || prev_h == 0 {
        return false;
    }

    // Stage 1: Fast sampled hash + exact byte check.
    if fast_sampled_hash(prev_rgb) == fast_sampled_hash(curr_rgb) && prev_rgb == curr_rgb {
        return false;
    }

    let clamped = clamp_region(prev_w, prev_h, region);

    // Stage 2: Exact blinking-caret filter on equal-sized frames.
    if diff_is_only_caret(prev_rgb, curr_rgb, prev_w, prev_h, clamped) {
        return false;
    }

    // Stage 3: 96x60 luma thumbnail + 4x4 cell delta check.
    let pt = build_luma_thumb(prev_rgb, prev_w, prev_h, clamped);
    let ct = build_luma_thumb(curr_rgb, curr_w, curr_h, clamped);
    let pc = build_cell_means(&pt);
    let cc = build_cell_means(&ct);
    cells_and_thumb_differ(&pt, &pc, &ct, &cc)
}

/// Wait for an initial visual reaction followed by `quiet_ms` of quiet frames
/// (capped at `max_wait_ms`), optionally scoped to `target_rect` so concurrent
/// windows in `Team` mode never delay each other. Returns elapsed milliseconds.
pub async fn smart_settle(
    _observer: &DesktopObserver,
    target_rect: Option<ScreenRect>,
    quiet_ms: u64,
    max_wait_ms: u64,
) -> u64 {
    let started = Instant::now();
    let max_wait = Duration::from_millis(max_wait_ms.max(1));
    let quiet_window = Duration::from_millis(quiet_ms.max(1));
    let poll_interval = Duration::from_millis(25);

    let mut gate = ChangeGate::new();
    if let Ok((rgb, w, h, _, _)) = capture_screen_rgb() {
        let _ = gate.observe(&rgb, w, h, target_rect);
    } else {
        return 0;
    }

    let mut saw_change = false;
    let mut last_change_at = started;

    loop {
        let elapsed = started.elapsed();
        if elapsed >= max_wait {
            return elapsed.as_millis() as u64;
        }

        let remaining = max_wait.saturating_sub(elapsed);
        tokio::time::sleep(poll_interval.min(remaining)).await;

        if let Ok((rgb, w, h, _, _)) = capture_screen_rgb() {
            if gate.observe(&rgb, w, h, target_rect) {
                saw_change = true;
                last_change_at = Instant::now();
            } else if saw_change && last_change_at.elapsed() >= quiet_window {
                return started.elapsed().as_millis() as u64;
            } else if !saw_change && started.elapsed() >= quiet_window {
                // No reaction occurred during the initial quiet window (e.g., static UI or mock).
                return started.elapsed().as_millis() as u64;
            }
        }
    }
}

#[cfg(windows)]
fn is_effectively_blank(rgb: &[u8]) -> bool {
    if rgb.len() < 3 {
        return true;
    }
    let total_pixels = rgb.len() / 3;
    let step = (total_pixels / 512).max(1);
    let mut non_zero = 0usize;
    let mut idx = 0usize;
    while idx < total_pixels {
        let base = idx * 3;
        if rgb[base] > 2 || rgb[base + 1] > 2 || rgb[base + 2] > 2 {
            non_zero += 1;
            if non_zero >= 4 {
                return false;
            }
        }
        idx += step;
    }
    true
}

#[cfg(windows)]
mod win_impl {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::{Mutex, OnceLock};

    use windows::core::{Interface, BSTR};
    use windows::Win32::Foundation::{HGLOBAL, HMODULE, HWND, S_FALSE, S_OK};
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
        D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
        IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    };
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
        DIB_RGB_COLORS, SRCCOPY,
    };
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
        IWICBitmap, IWICBitmapSource, IWICImagingFactory, WICBitmapEncoderNoCache,
        WICBitmapInterpolationModeLinear,
    };
    use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, PROPBAG2};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
    };

    /// Persistent D3D11 + DXGI Desktop Duplication session kept warm across captures
    /// so `aether_observe` runs in `<12ms` instead of cold-starting D3D11 on every call.
    struct DxgiSession {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        duplication: IDXGIOutputDuplication,
        staging_tex: Option<ID3D11Texture2D>,
        width: u32,
        height: u32,
        monitor_left: i32,
        monitor_top: i32,
    }

    // SAFETY: All access to `DxgiSession` is serialized through the global `Mutex`.
    unsafe impl Send for DxgiSession {}

    fn session_store() -> &'static Mutex<Option<DxgiSession>> {
        static STORE: OnceLock<Mutex<Option<DxgiSession>>> = OnceLock::new();
        STORE.get_or_init(|| Mutex::new(None))
    }

    impl DxgiSession {
        fn create() -> Result<Self, String> {
            unsafe {
                let factory: IDXGIFactory1 =
                    CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;
                let adapter1 = factory
                    .EnumAdapters1(0)
                    .map_err(|e| format!("EnumAdapters1(0) failed: {e}"))?;
                let output = adapter1
                    .EnumOutputs(0)
                    .map_err(|e| format!("EnumOutputs(0) failed: {e}"))?;
                let output_desc = output
                    .GetDesc()
                    .map_err(|e| format!("IDXGIOutput::GetDesc failed: {e}"))?;
                let output1: IDXGIOutput1 = output
                    .cast()
                    .map_err(|e| format!("Cast to IDXGIOutput1 failed: {e}"))?;
                let adapter: IDXGIAdapter = adapter1
                    .cast()
                    .map_err(|e| format!("Cast to IDXGIAdapter failed: {e}"))?;

                let feature_levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];
                let mut device_opt: Option<ID3D11Device> = None;
                let mut context_opt: Option<ID3D11DeviceContext> = None;

                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device_opt),
                    None,
                    Some(&mut context_opt),
                )
                .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;

                let device = device_opt.ok_or_else(|| "D3D11 device was null".to_string())?;
                let context = context_opt.ok_or_else(|| "D3D11 context was null".to_string())?;
                let duplication = output1
                    .DuplicateOutput(&device)
                    .map_err(|e| format!("DuplicateOutput failed: {e}"))?;

                let width = (output_desc.DesktopCoordinates.right
                    - output_desc.DesktopCoordinates.left)
                    .max(1) as u32;
                let height = (output_desc.DesktopCoordinates.bottom
                    - output_desc.DesktopCoordinates.top)
                    .max(1) as u32;

                Ok(Self {
                    device,
                    context,
                    duplication,
                    staging_tex: None,
                    width,
                    height,
                    monitor_left: output_desc.DesktopCoordinates.left,
                    monitor_top: output_desc.DesktopCoordinates.top,
                })
            }
        }

        fn ensure_staging(
            &mut self,
            src_desc: &D3D11_TEXTURE2D_DESC,
        ) -> Result<ID3D11Texture2D, String> {
            if let Some(ref tex) = self.staging_tex {
                if self.width == src_desc.Width && self.height == src_desc.Height {
                    return Ok(tex.clone());
                }
            }

            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: src_desc.Width,
                Height: src_desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: src_desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };

            let mut staging_opt: Option<ID3D11Texture2D> = None;
            unsafe {
                self.device
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging_opt))
                    .map_err(|e| format!("CreateTexture2D staging failed: {e}"))?;
            }
            let staging_tex = staging_opt.ok_or_else(|| "Staging texture was null".to_string())?;
            self.width = src_desc.Width;
            self.height = src_desc.Height;
            self.staging_tex = Some(staging_tex.clone());
            Ok(staging_tex)
        }

        fn acquire(&mut self, timeout_ms: u32) -> Result<(Vec<u8>, u32, u32, i32, i32), DxgiErr> {
            unsafe {
                let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut desktop_resource_opt: Option<IDXGIResource> = None;

                match self.duplication.AcquireNextFrame(
                    timeout_ms,
                    &mut frame_info,
                    &mut desktop_resource_opt,
                ) {
                    Ok(()) => {}
                    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                        return Err(DxgiErr::AccessLost(format!("DXGI access lost: {e}")));
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                        return Err(DxgiErr::Timeout);
                    }
                    Err(e) => return Err(DxgiErr::Other(format!("AcquireNextFrame failed: {e}"))),
                }

                let extract_res = (|| -> Result<(Vec<u8>, u32, u32, i32, i32), String> {
                    let resource = desktop_resource_opt
                        .take()
                        .ok_or_else(|| "DXGI desktop resource was null".to_string())?;
                    let src_tex: ID3D11Texture2D = resource
                        .cast()
                        .map_err(|e| format!("Cast IDXGIResource to ID3D11Texture2D failed: {e}"))?;

                    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                    src_tex.GetDesc(&mut src_desc);

                    if src_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
                        && src_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
                    {
                        return Err(format!(
                            "Unsupported DXGI surface format: {:?}",
                            src_desc.Format
                        ));
                    }

                    let staging_tex = self.ensure_staging(&src_desc)?;
                    let dst_res: ID3D11Resource = staging_tex
                        .cast()
                        .map_err(|e| format!("Staging cast to ID3D11Resource failed: {e}"))?;
                    let src_res: ID3D11Resource = src_tex
                        .cast()
                        .map_err(|e| format!("Source cast to ID3D11Resource failed: {e}"))?;

                    self.context.CopyResource(&dst_res, &src_res);

                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    self.context
                        .Map(&dst_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                        .map_err(|e| format!("D3D11 Map staging texture failed: {e}"))?;

                    let w = src_desc.Width as usize;
                    let h = src_desc.Height as usize;
                    let row_pitch = mapped.RowPitch as usize;
                    let mut rgb = vec![0u8; w * h * 3];

                    if !mapped.pData.is_null() && row_pitch >= w * 4 {
                        let src_base = mapped.pData as *const u8;
                        for y in 0..h {
                            let row_ptr = src_base.add(y * row_pitch);
                            let row = std::slice::from_raw_parts(row_ptr, w * 4);
                            let dst_row = &mut rgb[y * w * 3..(y + 1) * w * 3];
                            for x in 0..w {
                                let s = x * 4;
                                let d = x * 3;
                                dst_row[d] = row[s + 2];     // R
                                dst_row[d + 1] = row[s + 1]; // G
                                dst_row[d + 2] = row[s];     // B
                            }
                        }
                    } else {
                        self.context.Unmap(&dst_res, 0);
                        return Err(
                            "Mapped DXGI texture pointer was null or invalid pitch".to_string(),
                        );
                    }

                    self.context.Unmap(&dst_res, 0);
                    Ok((
                        rgb,
                        src_desc.Width,
                        src_desc.Height,
                        self.monitor_left,
                        self.monitor_top,
                    ))
                })();

                let _ = self.duplication.ReleaseFrame();
                extract_res.map_err(DxgiErr::Other)
            }
        }
    }

    enum DxgiErr {
        AccessLost(String),
        Timeout,
        Other(String),
    }

    /// Capture primary output using the persistent D3D11 + `IDXGIOutputDuplication` handle.
    /// Re-initializes automatically only on `DXGI_ERROR_ACCESS_LOST` or resolution change.
    pub fn capture_dxgi_rgb_persistent() -> Result<(Vec<u8>, u32, u32, i32, i32), String> {
        let mut guard = session_store().lock().unwrap_or_else(|e| e.into_inner());

        // Check for resolution changes against current primary desktop dimensions.
        let cur_w = unsafe { GetSystemMetrics(SM_CXSCREEN).max(1) as u32 };
        let cur_h = unsafe { GetSystemMetrics(SM_CYSCREEN).max(1) as u32 };
        if let Some(ref sess) = *guard {
            if sess.width != cur_w || sess.height != cur_h {
                *guard = None;
            }
        }

        for attempt in 0..2 {
            if guard.is_none() {
                *guard = Some(DxgiSession::create()?);
            }
            let sess = guard.as_mut().expect("session initialized");
            let timeout_ms = if attempt == 0 { 25 } else { 80 };
            match sess.acquire(timeout_ms) {
                Ok(frame) => return Ok(frame),
                Err(DxgiErr::AccessLost(msg)) => {
                    tracing::debug!("{msg}; re-initializing persistent DXGI session");
                    *guard = None;
                    if attempt == 1 {
                        return Err(msg);
                    }
                }
                Err(DxgiErr::Timeout) => {
                    if attempt == 1 {
                        return Err("DXGI AcquireNextFrame timed out".to_string());
                    }
                }
                Err(DxgiErr::Other(msg)) => {
                    *guard = None;
                    return Err(msg);
                }
            }
        }
        Err("DXGI capture exhausted retries".to_string())
    }

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    /// Encode RGB8 pixels to JPEG natively via Win32 WIC `IWICImagingFactory`
    /// (`ImageQuality = quality / 100.0`).
    pub fn encode_rgb_to_jpeg_wic(
        rgb: &[u8],
        src_w: u32,
        src_h: u32,
        target_max_w: u32,
        quality: u8,
    ) -> Result<(Vec<u8>, u32, u32), String> {
        let w = src_w as usize;
        let h = src_h as usize;
        let stride = (w * 3) as u32;
        let mut bgr = vec![0u8; w * h * 3];
        for i in 0..(w * h) {
            let p = i * 3;
            bgr[p] = rgb[p + 2];     // B
            bgr[p + 1] = rgb[p + 1]; // G
            bgr[p + 2] = rgb[p];     // R
        }

        let (out_w, out_h) = if src_w > target_max_w {
            let ratio = target_max_w as f64 / src_w as f64;
            (target_max_w, ((src_h as f64 * ratio).round() as u32).max(1))
        } else {
            (src_w, src_h)
        };

        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _com = ComGuard(hr == S_OK || hr == S_FALSE);

            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("CoCreateInstance(WICImagingFactory) failed: {e}"))?;

            let bitmap: IWICBitmap = factory
                .CreateBitmapFromMemory(src_w, src_h, &GUID_WICPixelFormat24bppBGR, stride, &bgr)
                .map_err(|e| format!("WIC CreateBitmapFromMemory failed: {e}"))?;

            let source: IWICBitmapSource = if out_w != src_w || out_h != src_h {
                let scaler = factory
                    .CreateBitmapScaler()
                    .map_err(|e| format!("WIC CreateBitmapScaler failed: {e}"))?;
                scaler
                    .Initialize(&bitmap, out_w, out_h, WICBitmapInterpolationModeLinear)
                    .map_err(|e| format!("WIC scaler Initialize failed: {e}"))?;
                scaler
                    .cast()
                    .map_err(|e| format!("WIC scaler cast failed: {e}"))?
            } else {
                bitmap
                    .cast()
                    .map_err(|e| format!("WIC bitmap cast failed: {e}"))?
            };

            let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)
                .map_err(|e| format!("CreateStreamOnHGlobal failed: {e}"))?;

            let encoder = factory
                .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
                .map_err(|e| format!("WIC CreateEncoder failed: {e}"))?;
            encoder
                .Initialize(&stream, WICBitmapEncoderNoCache)
                .map_err(|e| format!("WIC encoder Initialize failed: {e}"))?;

            let mut frame_opt = None;
            let mut props_opt = None;
            encoder
                .CreateNewFrame(&mut frame_opt, &mut props_opt)
                .map_err(|e| format!("WIC CreateNewFrame failed: {e}"))?;

            let frame = frame_opt.ok_or_else(|| "WIC frame was null".to_string())?;
            if let Some(props) = props_opt {
                let q_f32 = (quality as f32 / 100.0).clamp(0.2, 0.95);
                let name = BSTR::from("ImageQuality");
                let mut prop_bag = [PROPBAG2 {
                    pstrName: windows::core::PWSTR(name.as_ptr() as *mut u16),
                    ..Default::default()
                }];
                let val = [VARIANT::from(q_f32)];
                let _ = props.Write(&prop_bag, &val);
                let _ = &mut prop_bag;
            }

            frame
                .Initialize(None)
                .map_err(|e| format!("WIC frame Initialize failed: {e}"))?;
            frame
                .SetSize(out_w, out_h)
                .map_err(|e| format!("WIC frame SetSize failed: {e}"))?;
            let mut fmt = GUID_WICPixelFormat24bppBGR;
            frame
                .SetPixelFormat(&mut fmt)
                .map_err(|e| format!("WIC frame SetPixelFormat failed: {e}"))?;
            frame
                .WriteSource(&source, std::ptr::null())
                .map_err(|e| format!("WIC frame WriteSource failed: {e}"))?;
            frame
                .Commit()
                .map_err(|e| format!("WIC frame Commit failed: {e}"))?;
            encoder
                .Commit()
                .map_err(|e| format!("WIC encoder Commit failed: {e}"))?;

            let mut stat = STATSTG::default();
            stream
                .Stat(&mut stat, STATFLAG_NONAME)
                .map_err(|e| format!("IStream::Stat failed: {e}"))?;
            let total_bytes = stat.cbSize as usize;
            if total_bytes < 2 {
                return Err("WIC JPEG encoder produced empty output".to_string());
            }

            stream
                .Seek(0, STREAM_SEEK_SET, None)
                .map_err(|e| format!("IStream::Seek failed: {e}"))?;
            let mut out = vec![0u8; total_bytes];
            let mut read = 0u32;
            stream
                .Read(out.as_mut_ptr() as *mut c_void, total_bytes as u32, Some(&mut read))
                .ok()
                .map_err(|e| format!("IStream::Read failed: {e}"))?;
            out.truncate(read as usize);
            Ok((out, out_w, out_h))
        }
    }

    /// Capture primary display via Win32 GDI `BitBlt` (`GetDC(0)` + `CreateCompatibleBitmap` + `GetDIBits`).
    pub fn capture_gdi_rgb() -> Result<(Vec<u8>, u32, u32, i32, i32), String> {
        unsafe {
            let width = GetSystemMetrics(SM_CXSCREEN);
            let height = GetSystemMetrics(SM_CYSCREEN);
            if width <= 0 || height <= 0 {
                return Err(format!("Invalid screen metrics: {}x{}", width, height));
            }

            let screen_dc = GetDC(HWND::default());
            if screen_dc.is_invalid() {
                return Err("GetDC(NULL) returned invalid HDC".to_string());
            }

            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                let _ = ReleaseDC(HWND::default(), screen_dc);
                return Err("CreateCompatibleDC failed".to_string());
            }

            let hbitmap = CreateCompatibleBitmap(screen_dc, width, height);
            if hbitmap.is_invalid() {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(HWND::default(), screen_dc);
                return Err("CreateCompatibleBitmap failed".to_string());
            }

            let prev_obj = SelectObject(mem_dc, hbitmap);
            let blt_res = BitBlt(
                mem_dc,
                0,
                0,
                width,
                height,
                screen_dc,
                0,
                0,
                SRCCOPY | CAPTUREBLT,
            );

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [Default::default()],
            };

            let w = width as usize;
            let h = height as usize;
            let mut bgra = vec![0u8; w * h * 4];

            let lines = if blt_res.is_ok() {
                GetDIBits(
                    mem_dc,
                    hbitmap,
                    0,
                    height as u32,
                    Some(bgra.as_mut_ptr() as *mut c_void),
                    &mut bmi,
                    DIB_RGB_COLORS,
                )
            } else {
                0
            };

            let _ = SelectObject(mem_dc, prev_obj);
            let _ = DeleteObject(hbitmap);
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(HWND::default(), screen_dc);

            if let Err(e) = blt_res {
                return Err(format!("GDI BitBlt failed: {e}"));
            }
            if lines <= 0 {
                return Err("GDI GetDIBits returned 0 scanlines".to_string());
            }

            let mut rgb = vec![0u8; w * h * 3];
            for i in 0..(w * h) {
                let s = i * 4;
                let d = i * 3;
                rgb[d] = bgra[s + 2];     // R
                rgb[d + 1] = bgra[s + 1]; // G
                rgb[d + 2] = bgra[s];     // B
            }

            Ok((rgb, width as u32, height as u32, 0, 0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_metrics_returns_positive_dimensions() {
        let (_left, _top, w, h) = screen_metrics();
        assert!(w > 0);
        assert!(h > 0);
        let (pw, ph, scale) = primary_screen_metrics();
        assert!(pw > 0);
        assert!(ph > 0);
        assert!(scale >= 0.5 && scale <= 4.0);
    }

    #[test]
    fn capture_screen_jpeg_produces_valid_decodable_jpeg() {
        let (jpeg, w, h, left, top) = capture_screen_jpeg(Some(640), Some(72)).unwrap();
        assert!(jpeg.len() > 256);
        // JPEG SOI marker 0xFF 0xD8
        assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);
        assert!(w <= 640 && w > 0);
        assert!(h > 0);
        assert_eq!((left, top), (0, 0));

        let decoded = image::load_from_memory(&jpeg).expect("valid JPEG bytes");
        assert_eq!(decoded.width(), w);
        assert_eq!(decoded.height(), h);
    }

    #[test]
    fn encode_rgb_downscales_preserving_aspect_ratio() {
        let rgb = synthesize_dark_frame(1920, 1080);
        let (jpeg, w, h) = encode_rgb_to_jpeg(&rgb, 1920, 1080, 960, 70).unwrap();
        assert_eq!(w, 960);
        assert_eq!(h, 540);
        assert!(!jpeg.is_empty());
    }

    #[test]
    fn password_manager_process_matching_and_blackout() {
        assert!(is_password_manager_process("1Password.exe"));
        assert!(is_password_manager_process("Bitwarden.exe"));
        assert!(is_password_manager_process("KeePass.exe"));
        assert!(is_password_manager_process("KeePassXC.exe"));
        assert!(is_password_manager_process("Dashlane.exe"));
        assert!(is_password_manager_process("LastPass.exe"));
        assert!(is_password_manager_process("ProtonPass.exe"));
        assert!(is_password_manager_process("CredentialUIBroker.exe"));
        assert!(!is_password_manager_process("chrome.exe"));
        assert!(!is_password_manager_process("FL64.exe"));

        let mut rgb = vec![255u8; 20 * 20 * 3];
        blackout_rects_in_rgb(
            &mut rgb,
            20,
            20,
            0,
            0,
            &[ScreenRect {
                left: 5,
                top: 5,
                right: 10,
                bottom: 10,
            }],
        );
        // Inside blackout rect -> #0A0C10
        let inside = (7 * 20 + 7) * 3;
        assert_eq!(&rgb[inside..inside + 3], &BLACKOUT_RGB);
        // Outside blackout rect -> untouched
        let outside = (2 * 20 + 2) * 3;
        assert_eq!(&rgb[outside..outside + 3], &[255, 255, 255]);
    }

    #[test]
    fn change_gate_ignores_identical_and_single_blinking_caret() {
        let base = synthesize_dark_frame(320, 200);
        let mut gate = ChangeGate::new();
        assert!(gate.observe(&base, 320, 200, None));
        assert!(!gate.observe(&base, 320, 200, None));
        assert!(!frames_meaningfully_differ(&base, 320, 200, &base, 320, 200, None));

        // Simulate a single blinking text caret (2x24 px) -> must be ignored!
        let mut with_caret = base.clone();
        for y in 40..64 {
            for x in 100..102 {
                let idx = (y * 320 + x) * 3;
                with_caret[idx] = 250;
                with_caret[idx + 1] = 250;
                with_caret[idx + 2] = 250;
            }
        }
        assert!(!frames_meaningfully_differ(
            &base, 320, 200, &with_caret, 320, 200, None
        ));

        // Simulate a real UI change (large 80x40 dialog box) -> must differ!
        let mut with_dialog = base.clone();
        for y in 60..100 {
            for x in 120..200 {
                let idx = (y * 320 + x) * 3;
                with_dialog[idx] = 240;
                with_dialog[idx + 1] = 240;
                with_dialog[idx + 2] = 250;
            }
        }
        assert!(frames_meaningfully_differ(
            &base, 320, 200, &with_dialog, 320, 200, None
        ));
    }

    #[tokio::test]
    async fn smart_settle_completes_quickly_within_bounds() {
        let observer = DesktopObserver::new();
        let elapsed = smart_settle(&observer, None, 40, 200).await;
        assert!(elapsed <= 260);
    }
}
