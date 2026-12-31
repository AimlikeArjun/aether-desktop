//! Native Windows 11 platform layer (`capture`, `uia`, `input`, `hooks`, `text`, `overlay`, `dock`, `voice_pill`)
//! with deterministic cross-platform fallbacks so `cargo test` passes on both Linux and Windows CI.

pub mod capture;
pub mod dock;
pub mod hooks;
pub mod input;
pub mod overlay;
pub mod text;
pub mod uia;
pub mod voice_pill;

// Screen capture & DPI metrics
pub use capture::{
    capture_screen_frame, capture_screen_jpeg, encode_rgb_to_jpeg, init_dpi_awareness,
    primary_screen_metrics, screen_metrics, CapturedFrame, DEFAULT_JPEG_QUALITY, DEFAULT_MAX_WIDTH,
};

// Top-level window enumeration, COM UI Automation, and DesktopObserver
pub use uia::{
    inspect_foreground_uia, list_open_windows, DesktopObserver, DEFAULT_MAX_UIA_ELEMENTS,
};

// Microsecond SendInput arbiter and smart context-aware single-window WindowController
pub use input::{
    focus_or_open, is_extended_vk, px_to_virtual_abs, release_all_modifiers, vk_from_name,
    MouseButton, PhysicalInputArbiter, WindowController,
};

// Hardware-level <1ms WH_KEYBOARD_LL + WH_MOUSE_LL safety hooks & Esc×2 kill switch
pub use hooks::{
    KillSwitch, SafetyHooks, AETHER_EXTRA_INFO, DOUBLE_ESC_WINDOW_MS, PHYSICAL_MOUSE_YIELD_PX,
};

// 120fps Adaptive Liquid Glass renderer, overlay, right-side dock, drawer, voice pill & text
pub use dock::{
    render_dock_frame, render_drawer_frame, render_popover_frame, DockHandle, GlassEngineHandle,
    RightCursorDock, UiCommand, UiCommandCallback,
};
pub use overlay::{
    lerp_tint, render_overlay_frame, rgba_to_bgra_in_place, sample_background_tint,
    sample_screen_rect_glass, GlassRenderer, LiquidGlassStyle, MultiCursorOverlay, GLASS_PAD,
};
pub use text::{draw_text, measure_text};
pub use voice_pill::{
    clamp_voice_pill_pos, default_voice_pill_pos, hit_test_voice_pill, render_voice_pill_frame,
    VoicePillAction, VoicePillState, VOICE_PILL_HEIGHT, VOICE_PILL_WIDTH,
};
