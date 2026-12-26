//! Native Windows 11 platform layer (`capture`, `uia`, `input`, `hooks`, `text`, `overlay`, `dock`)
//! with deterministic cross-platform fallbacks so `cargo test` passes on both Linux and Windows CI.

pub mod capture;
pub mod dock;
pub mod hooks;
pub mod input;
pub mod overlay;
pub mod text;
pub mod uia;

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

// 120fps Liquid Glass renderer, overlay, right-side dock, and bitmap/vector text (`v3-win-glass`)
pub use dock::{render_dock_frame, DockHandle, GlassEngineHandle, RightCursorDock};
pub use overlay::{
    render_overlay_frame, rgba_to_bgra_in_place, GlassRenderer, MultiCursorOverlay,
};
pub use text::{draw_text, measure_text};
