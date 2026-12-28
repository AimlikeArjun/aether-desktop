//! Microsecond Win32 `SendInput` physical input arbiter and smart context-aware
//! single-window reuse controller (`WindowController::focus_or_open`) for Aether v3.0.
//!
//! - Every injected event carries `dwExtraInfo = AETHER_EXTRA_INFO` (`0xAE74_E801`) so
//!   `hooks.rs` distinguishes Aether's synthetic input from physical human input.
//! - Visual cursors glide concurrently in `PhysicsEngine` at 120fps, while each physical
//!   click/drag/keystroke briefly acquires `PhysicalInputArbiter`'s async mutex so
//!   concurrent `CursorLane`s never stomp each other's OS cursor coordinates.
//! - Compiles cleanly on both Windows (`#[cfg(windows)]` with `windows = 0.58`) and
//!   Linux/macOS (`#[cfg(not(windows))]`) with deterministic mock input logging.

use std::sync::Arc;
#[cfg(windows)]
use std::time::{Duration, Instant};

use tokio::sync::Mutex as AsyncMutex;

use crate::memory::{is_browser_app_key, normalize_app_key, SessionMemory};
use crate::platform::capture::{init_dpi_awareness, primary_screen_metrics};
pub use crate::platform::hooks::AETHER_EXTRA_INFO;
use crate::platform::hooks::KillSwitch;
use crate::platform::uia::DesktopObserver;
use crate::protocol::{FocusOrOpenRequest, FocusOrOpenResult, WindowInfo};

/// Mouse button for physical click synthesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Convert physical desktop pixel `(x, y)` into `0..=65535` absolute virtual-desktop coordinates
/// suitable for `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`.
#[inline]
pub fn px_to_virtual_abs(x: f32, y: f32, vleft: i32, vtop: i32, vw: i32, vh: i32) -> (i32, i32) {
    let denom_x = (vw.max(2) - 1) as f32;
    let denom_y = (vh.max(2) - 1) as f32;
    let ax = (((x - vleft as f32) / denom_x) * 65535.0)
        .round()
        .clamp(0.0, 65535.0) as i32;
    let ay = (((y - vtop as f32) / denom_y) * 65535.0)
        .round()
        .clamp(0.0, 65535.0) as i32;
    (ax, ay)
}

/// Complete cross-platform Win32 virtual-key (`VK_*`) lookup table.
///
/// Accepts case-insensitive key names (`"win"`, `"ctrl"`, `"alt"`, `"shift"`, `"enter"`,
/// `"esc"`, `"tab"`, `"backspace"`, `"space"`, `"up"`..`"right"`, `"f1"`..`"f24"`,
/// `"a"`..`"z"`, `"0"`..`"9"`, and common punctuation/media keys).
pub fn vk_from_name(name: &str) -> Option<u16> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == " " {
        return Some(0x20); // VK_SPACE
    }

    let lower = trimmed.to_ascii_lowercase();
    let vk = match lower.as_str() {
        // Modifiers
        "win" | "lwin" | "super" | "meta" | "cmd" | "command" | "windows" => 0x5B,
        "rwin" => 0x5C,
        "ctrl" | "control" | "lctrl" | "lcontrol" => 0x11,
        "rctrl" | "rcontrol" => 0xA3,
        "alt" | "menu" | "lalt" | "lmenu" | "option" => 0x12,
        "ralt" | "rmenu" => 0xA5,
        "shift" | "lshift" => 0x10,
        "rshift" => 0xA1,

        // Core editing & navigation
        "enter" | "return" | "ret" => 0x0D,
        "esc" | "escape" => 0x1B,
        "tab" => 0x09,
        "backspace" | "back" | "bs" => 0x08,
        "space" | "spacebar" => 0x20,
        "delete" | "del" => 0x2E,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" | "prior" | "page_up" => 0x21,
        "pagedown" | "pgdn" | "next" | "page_down" => 0x22,
        "left" | "arrowleft" | "arrow_left" => 0x25,
        "up" | "arrowup" | "arrow_up" => 0x26,
        "right" | "arrowright" | "arrow_right" => 0x27,
        "down" | "arrowdown" | "arrow_down" => 0x28,
        "capslock" | "caps" | "caps_lock" => 0x14,
        "numlock" | "num_lock" => 0x90,
        "scrolllock" | "scroll_lock" => 0x91,
        "printscreen" | "prtsc" | "snapshot" | "print_screen" => 0x2C,
        "pause" | "break" => 0x13,
        "apps" | "contextmenu" | "context_menu" => 0x5D,

        // Function keys F1..F24
        "f1" => 0x70,
        "f2" => 0x71,
        "f3" => 0x72,
        "f4" => 0x73,
        "f5" => 0x74,
        "f6" => 0x75,
        "f7" => 0x76,
        "f8" => 0x77,
        "f9" => 0x78,
        "f10" => 0x79,
        "f11" => 0x7A,
        "f12" => 0x7B,
        "f13" => 0x7C,
        "f14" => 0x7D,
        "f15" => 0x7E,
        "f16" => 0x7F,
        "f17" => 0x80,
        "f18" => 0x81,
        "f19" => 0x82,
        "f20" => 0x83,
        "f21" => 0x84,
        "f22" => 0x85,
        "f23" => 0x86,
        "f24" => 0x87,

        // Numpad
        "num0" | "numpad0" => 0x60,
        "num1" | "numpad1" => 0x61,
        "num2" | "numpad2" => 0x62,
        "num3" | "numpad3" => 0x63,
        "num4" | "numpad4" => 0x64,
        "num5" | "numpad5" => 0x65,
        "num6" | "numpad6" => 0x66,
        "num7" | "numpad7" => 0x67,
        "num8" | "numpad8" => 0x68,
        "num9" | "numpad9" => 0x69,
        "multiply" | "num*" => 0x6A,
        "add" | "num+" => 0x6B,
        "subtract" | "num-" => 0x6D,
        "decimal" | "num." => 0x6E,
        "divide" | "num/" => 0x6F,

        // Common OEM punctuation
        "+" | "=" | "plus" | "equal" | "equals" => 0xBB,
        "-" | "minus" | "dash" => 0xBD,
        "," | "comma" => 0xBC,
        "." | "period" | "dot" => 0xBE,
        "/" | "slash" => 0xBF,
        ";" | "semicolon" => 0xBA,
        "'" | "quote" | "apostrophe" => 0xDE,
        "[" | "lbracket" | "bracketleft" => 0xDB,
        "]" | "rbracket" | "bracketright" => 0xDD,
        "\\" | "backslash" => 0xDC,
        "`" | "grave" | "backtick" | "tilde" => 0xC0,

        // Media keys
        "mute" | "volumemute" | "volume_mute" => 0xAD,
        "volumedown" | "volume_down" => 0xAE,
        "volumeup" | "volume_up" => 0xAF,
        "medianext" | "nexttrack" => 0xB0,
        "mediaprev" | "prevtrack" => 0xB1,
        "mediastop" => 0xB2,
        "playpause" | "play_pause" => 0xB3,

        // Single ASCII letter or digit
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_lowercase() {
                (b - b'a' + 0x41) as u16
            } else if b.is_ascii_digit() {
                b as u16
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(vk)
}

/// Return `true` for virtual keys that require `KEYEVENTF_EXTENDEDKEY` in Win32 `SendInput`.
#[inline]
pub fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 // PageUp, PageDown, End, Home, Left, Up, Right, Down
            | 0x2C  // PrintScreen
            | 0x2D  // Insert
            | 0x2E  // Delete
            | 0x5B  // LWin
            | 0x5C  // RWin
            | 0x5D  // Apps
            | 0xA3  // RControl
            | 0xA5  // RMenu
    )
}

/// Immediately release all held keyboard modifier keys (`Ctrl`, `Shift`, `Alt`, `Win`)
/// in a single atomic Win32 `SendInput` batch.
pub fn release_all_modifiers() {
    #[cfg(windows)]
    {
        win_input_impl::release_all_modifiers_win32();
    }
}

/// Return `true` when `keys` represents a destructive or system-lock hotkey chord
/// (`Alt+F4`, `Ctrl+Q`, `Shift+Delete`, `Win+R`, `Win+L`).
pub fn is_destructive_hotkey(keys: &[String]) -> bool {
    if keys.len() < 2 {
        return false;
    }

    let mut has_ctrl = false;
    let mut has_alt = false;
    let mut has_shift = false;
    let mut has_win = false;
    let mut has_f4 = false;
    let mut has_q = false;
    let mut has_delete = false;
    let mut has_r = false;
    let mut has_l = false;

    for raw in keys {
        match vk_from_name(raw) {
            Some(0x11 | 0xA2 | 0xA3) => has_ctrl = true,
            Some(0x12 | 0xA4 | 0xA5) => has_alt = true,
            Some(0x10 | 0xA0 | 0xA1) => has_shift = true,
            Some(0x5B | 0x5C) => has_win = true,
            Some(0x73) => has_f4 = true,
            Some(0x51) => has_q = true,
            Some(0x2E) => has_delete = true,
            Some(0x52) => has_r = true,
            Some(0x4C) => has_l = true,
            _ => {}
        }
    }

    (has_alt && has_f4)
        || (has_ctrl && has_q)
        || (has_shift && has_delete)
        || (has_win && has_r)
        || (has_win && has_l)
}

/// Return `true` if the physical user is currently holding `Ctrl`, `Alt`, `Shift`, or `Win`
/// (checked via Win32 `GetAsyncKeyState`). Always returns `false` on non-Windows targets.
pub fn user_modifiers_held() -> bool {
    #[cfg(windows)]
    {
        win_input_impl::any_physical_modifier_held()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Wait up to `120ms` for physical user-held modifiers to clear before synthesizing input.
#[cfg(windows)]
async fn wait_for_modifiers_clear(kill_switch: &KillSwitch) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(120);
    while win_input_impl::any_physical_modifier_held() {
        if kill_switch.is_tripped() {
            return Err("Aborted by Esc×2 kill switch".to_string());
        }
        if Instant::now() >= deadline {
            return Err(
                "Aborted synthetic input: user is physically holding modifier keys (Ctrl/Alt/Shift/Win)"
                    .to_string(),
            );
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    Ok(())
}

/// Mutex-serialized physical Win32 `SendInput` arbiter.
///
/// Visual cursors glide concurrently in `PhysicsEngine` at 120fps, while each
/// physical click/drag/keystroke briefly locks `PhysicalInputArbiter` so
/// concurrent `CursorLane`s never stomp each other's OS cursor coordinates.
#[derive(Clone)]
pub struct PhysicalInputArbiter {
    lock: Arc<AsyncMutex<()>>,
    kill_switch: Arc<KillSwitch>,
    #[cfg(not(windows))]
    mock_log: Arc<std::sync::Mutex<Vec<String>>>,
}

impl PhysicalInputArbiter {
    /// Construct a new `PhysicalInputArbiter` wired to `kill_switch`.
    pub fn new(kill_switch: Arc<KillSwitch>) -> Self {
        Self {
            lock: Arc::new(AsyncMutex::new(())),
            kill_switch,
            #[cfg(not(windows))]
            mock_log: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    /// Initialize Per-Monitor-V2 DPI awareness once at daemon startup.
    pub fn init_dpi_awareness() {
        init_dpi_awareness();
    }

    /// Return `(primary_width_px, primary_height_px, dpi_scale)`.
    pub fn screen_metrics(&self) -> (u32, u32, f32) {
        primary_screen_metrics()
    }

    /// Borrow the underlying `KillSwitch`.
    pub fn kill_switch(&self) -> &Arc<KillSwitch> {
        &self.kill_switch
    }

    #[inline]
    fn check_not_killed(&self) -> Result<(), String> {
        if self.kill_switch.is_tripped() {
            self.release_all_modifiers_sync();
            return Err("Aborted by Esc×2 kill switch".to_string());
        }
        Ok(())
    }

    #[cfg(not(windows))]
    fn record_mock(&self, entry: String) {
        let mut guard = self.mock_log.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(entry);
    }

    /// Deterministic test helper (non-Windows): inspect recorded physical input events.
    #[cfg(not(windows))]
    pub fn mock_events(&self) -> Vec<String> {
        self.mock_log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Deterministic test helper (non-Windows): clear recorded mock input log.
    #[cfg(not(windows))]
    pub fn clear_mock_events(&self) {
        self.mock_log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Move the physical OS cursor to `(x, y)` in desktop pixels.
    pub async fn move_mouse_px(&self, x: f32, y: f32) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        self.check_not_killed()?;

        #[cfg(windows)]
        {
            win_input_impl::send_mouse_move(x, y)?;
        }
        #[cfg(not(windows))]
        {
            self.record_mock(format!("move({x:.1},{y:.1})"));
        }
        Ok(())
    }

    /// Move to `(x, y)` and press/release `button` with `hold_ms` hold duration.
    pub async fn click_px(
        &self,
        x: f32,
        y: f32,
        button: MouseButton,
        hold_ms: u64,
    ) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        self.check_not_killed()?;

        #[cfg(windows)]
        {
            win_input_impl::send_mouse_move(x, y)?;
            win_input_impl::send_mouse_button(x, y, button, true)?;
            if hold_ms > 0 {
                tokio::time::sleep(Duration::from_millis(hold_ms.min(250))).await;
            }
            win_input_impl::send_mouse_button(x, y, button, false)?;
        }
        #[cfg(not(windows))]
        {
            self.record_mock(format!("click({x:.1},{y:.1},{button:?},hold={hold_ms})"));
        }
        Ok(())
    }

    /// Perform a crisp left double-click at `(x, y)`.
    pub async fn double_click_px(&self, x: f32, y: f32, hold_ms: u64) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        self.check_not_killed()?;

        #[cfg(windows)]
        {
            let h = hold_ms.min(120);
            win_input_impl::send_mouse_move(x, y)?;
            for i in 0..2 {
                if i > 0 {
                    tokio::time::sleep(Duration::from_millis(28)).await;
                }
                self.check_not_killed()?;
                win_input_impl::send_mouse_button(x, y, MouseButton::Left, true)?;
                if h > 0 {
                    tokio::time::sleep(Duration::from_millis(h)).await;
                }
                win_input_impl::send_mouse_button(x, y, MouseButton::Left, false)?;
            }
        }
        #[cfg(not(windows))]
        {
            self.record_mock(format!("double_click({x:.1},{y:.1},hold={hold_ms})"));
        }
        Ok(())
    }

    /// Smoothly drag with the left mouse button from `(from_x, from_y)` to `(to_x, to_y)`.
    pub async fn drag_px(
        &self,
        from_x: f32,
        from_y: f32,
        to_x: f32,
        to_y: f32,
        duration_ms: u64,
    ) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        self.check_not_killed()?;

        #[cfg(windows)]
        {
            let dur = duration_ms.clamp(24, 3000);
            let steps = ((dur / 8) as usize).clamp(6, 48);
            let step_delay = Duration::from_millis((dur / steps as u64).max(2));

            win_input_impl::send_mouse_move(from_x, from_y)?;
            win_input_impl::send_mouse_button(from_x, from_y, MouseButton::Left, true)?;

            let mut cur_x = from_x;
            let mut cur_y = from_y;
            let mut aborted = false;

            for step in 1..=steps {
                if self.kill_switch.is_tripped() {
                    aborted = true;
                    break;
                }
                let t = step as f32 / steps as f32;
                // Smoothstep easing for natural drag velocity
                let ease = t * t * (3.0 - 2.0 * t);
                cur_x = from_x + (to_x - from_x) * ease;
                cur_y = from_y + (to_y - from_y) * ease;
                let _ = win_input_impl::send_mouse_move(cur_x, cur_y);
                tokio::time::sleep(step_delay).await;
            }

            // Always release left button so mouse is never left stuck down!
            let _ = win_input_impl::send_mouse_button(cur_x, cur_y, MouseButton::Left, false);

            if aborted {
                self.release_all_modifiers_sync();
                return Err("Drag aborted by Esc×2 kill switch".to_string());
            }
        }
        #[cfg(not(windows))]
        {
            self.record_mock(format!(
                "drag({from_x:.1},{from_y:.1}->{to_x:.1},{to_y:.1},dur={duration_ms})"
            ));
        }
        Ok(())
    }

    /// Type arbitrary Unicode text using batched `KEYEVENTF_UNICODE` `SendInput` syscalls
    /// (or safe `13ms`/char pacing when targeting Windows 11 Notepad `RichEditD2DPT` for `<=48` chars).
    pub async fn type_text_unicode(
        &self,
        text: &str,
        clear_first: bool,
        press_enter: bool,
    ) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        self.check_not_killed()?;

        #[cfg(windows)]
        {
            wait_for_modifiers_clear(&self.kill_switch).await?;
            if clear_first {
                win_input_impl::send_hotkey_vks(&[0x11, 0x41])?; // Ctrl+A
                tokio::time::sleep(Duration::from_millis(12)).await;
                win_input_impl::send_key_vk(0x08)?; // Backspace
                tokio::time::sleep(Duration::from_millis(8)).await;
            }
            self.check_not_killed()?;
            if !text.is_empty() {
                if win_input_impl::is_notepad_foreground() && text.chars().count() <= 48 {
                    win_input_impl::send_unicode_text_paced(text, 13, &self.kill_switch).await?;
                } else {
                    win_input_impl::send_unicode_text_batched(text)?;
                }
            }
            if press_enter {
                tokio::time::sleep(Duration::from_millis(8)).await;
                win_input_impl::send_key_vk(0x0D)?;
            }
        }
        #[cfg(not(windows))]
        {
            self.record_mock(format!(
                "type_text({text:?},clear={clear_first},enter={press_enter})"
            ));
        }
        Ok(())
    }

    /// Press a hotkey chord (e.g., `["ctrl", "t"]`, `["ctrl", "shift", "p"]`) atomically.
    ///
    /// Automatically blocks unconfirmed destructive/system-lock chords (`Alt+F4`, `Ctrl+Q`,
    /// `Shift+Delete`, `Win+R`, `Win+L`).
    pub async fn hotkey(&self, keys: &[String]) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        self.check_not_killed()?;

        if keys.is_empty() {
            return Ok(());
        }

        if is_destructive_hotkey(keys) {
            return Err(format!(
                "Blocked destructive/system hotkey chord: {}",
                keys.join("+")
            ));
        }

        let mut vks = Vec::with_capacity(keys.len());
        for k in keys {
            let vk = vk_from_name(k).ok_or_else(|| format!("Unknown virtual key name: '{k}'"))?;
            vks.push(vk);
        }

        #[cfg(windows)]
        {
            wait_for_modifiers_clear(&self.kill_switch).await?;
            win_input_impl::send_hotkey_vks(&vks)?;
        }
        #[cfg(not(windows))]
        {
            let _ = vks;
            self.record_mock(format!("hotkey({})", keys.join("+")));
        }
        Ok(())
    }

    /// Press a single key `repeat` times (clamped to `1..=64`).
    pub async fn key_press(&self, key: &str, repeat: u32) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        self.check_not_killed()?;

        let vk = vk_from_name(key).ok_or_else(|| format!("Unknown virtual key name: '{key}'"))?;
        let count = repeat.clamp(1, 64);

        #[cfg(windows)]
        {
            wait_for_modifiers_clear(&self.kill_switch).await?;
            for i in 0..count {
                self.check_not_killed()?;
                win_input_impl::send_key_vk(vk)?;
                if i + 1 < count {
                    tokio::time::sleep(Duration::from_millis(12)).await;
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = vk;
            self.record_mock(format!("key_press({key},repeat={count})"));
        }
        Ok(())
    }

    /// Scroll vertically (`delta_y` wheel notches) and/or horizontally (`delta_x`),
    /// optionally moving the cursor to `x` first.
    pub async fn scroll_px(
        &self,
        x: Option<(f32, f32)>,
        delta_y: i32,
        delta_x: i32,
    ) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        self.check_not_killed()?;

        #[cfg(windows)]
        {
            if let Some((px, py)) = x {
                win_input_impl::send_mouse_move(px, py)?;
            }
            win_input_impl::send_mouse_scroll(delta_y, delta_x)?;
        }
        #[cfg(not(windows))]
        {
            self.record_mock(format!("scroll(at={x:?},dy={delta_y},dx={delta_x})"));
        }
        Ok(())
    }

    /// Synchronously release all modifier keys (used on emergency stop / lane abort).
    pub fn release_all_modifiers_sync(&self) {
        release_all_modifiers();
        #[cfg(not(windows))]
        {
            self.record_mock("release_all_modifiers".to_string());
        }
    }
}

/// Smart single-instance window reuse controller (`aether_focus_or_open`).
pub struct WindowController;

impl WindowController {
    /// Focus an already-open matching window (reusing existing Chrome/Edge/FL Studio/VS Code
    /// instances instead of opening duplicates!) or launch it cleanly if not running.
    ///
    /// Default options: `new_tab = true` when navigating a browser URL, `timeout_ms = 2500`.
    pub async fn focus_or_open(
        req: &FocusOrOpenRequest,
        memory: &SessionMemory,
        observer: &DesktopObserver,
        arbiter: &PhysicalInputArbiter,
    ) -> Result<FocusOrOpenResult, String> {
        Self::focus_or_open_with_options(req, memory, observer, arbiter, true, 2500).await
    }

    /// Full-control variant allowing explicit `new_tab` (for browser URL navigation) and `timeout_ms`.
    pub async fn focus_or_open_with_options(
        req: &FocusOrOpenRequest,
        memory: &SessionMemory,
        observer: &DesktopObserver,
        arbiter: &PhysicalInputArbiter,
        new_tab: bool,
        timeout_ms: u64,
    ) -> Result<FocusOrOpenResult, String> {
        if arbiter.kill_switch().is_tripped() {
            return Err("Aborted by Esc×2 kill switch".to_string());
        }

        let app_key = normalize_app_key(&req.app);
        let is_browser = is_browser_app_key(&app_key);

        // 1. Inspect live open windows and reconcile SessionMemory FIRST.
        let live_windows = observer.enumerate_windows();
        memory.reconcile_open_windows(&live_windows);

        // 2. Reuse existing matching window if already open!
        if let Some(matched) =
            memory.find_matching_window(&req.app, req.title_hint.as_deref(), &live_windows)
        {
            let focused_win = bring_window_to_foreground(&matched)?;

            #[cfg(windows)]
            tokio::time::sleep(Duration::from_millis(80)).await;

            let mut navigated_url = None;
            if let Some(url) = req.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
                if is_browser {
                    navigate_existing_browser(arbiter, url, new_tab).await?;
                    navigated_url = Some(url.to_string());
                }
            }

            let res = FocusOrOpenResult {
                ok: true,
                reused_existing: true,
                spawned_new: false,
                navigated_url,
                window: Some(focused_win),
                error: None,
            };
            memory.record_focus_or_open(req, &res);
            return Ok(res);
        }

        // 3. App is not currently running.
        if !req.launch_if_missing {
            let res = FocusOrOpenResult {
                ok: false,
                reused_existing: false,
                spawned_new: false,
                navigated_url: None,
                window: None,
                error: Some(format!(
                    "Application '{}' is not running and launch_if_missing=false",
                    req.app
                )),
            };
            memory.record_focus_or_open(req, &res);
            return Ok(res);
        }

        // 4. Launch cleanly and wait up to `timeout_ms` for its window to appear.
        let url_trimmed = req
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(ToOwned::to_owned);

        let spawned_window = launch_and_wait_for_window(
            req,
            &app_key,
            is_browser,
            url_trimmed.as_deref(),
            memory,
            observer,
            arbiter,
            timeout_ms.clamp(250, 15_000),
        )
        .await?;

        let navigated_url = if is_browser { url_trimmed } else { None };

        let res = FocusOrOpenResult {
            ok: true,
            reused_existing: false,
            spawned_new: true,
            navigated_url,
            window: spawned_window,
            error: None,
        };
        memory.record_focus_or_open(req, &res);
        Ok(res)
    }
}

/// Top-level convenience function matching `WindowController::focus_or_open`.
pub async fn focus_or_open(
    req: &FocusOrOpenRequest,
    memory: &SessionMemory,
    observer: &DesktopObserver,
    arbiter: &PhysicalInputArbiter,
) -> Result<FocusOrOpenResult, String> {
    WindowController::focus_or_open(req, memory, observer, arbiter).await
}

async fn navigate_existing_browser(
    arbiter: &PhysicalInputArbiter,
    url: &str,
    new_tab: bool,
) -> Result<(), String> {
    let chord = if new_tab {
        vec!["ctrl".to_string(), "t".to_string()]
    } else {
        vec!["ctrl".to_string(), "l".to_string()]
    };
    arbiter.hotkey(&chord).await?;
    #[cfg(windows)]
    tokio::time::sleep(Duration::from_millis(65)).await;
    arbiter.type_text_unicode(url, !new_tab, true).await?;
    Ok(())
}

fn bring_window_to_foreground(win: &WindowInfo) -> Result<WindowInfo, String> {
    #[cfg(windows)]
    {
        win_input_impl::focus_hwnd(win.hwnd)?;
        let mut updated = win.clone();
        updated.is_foreground = true;
        updated.is_minimized = false;
        Ok(updated)
    }

    #[cfg(not(windows))]
    {
        Ok(crate::platform::uia::mock_uia::focus_mock_window(win.hwnd).unwrap_or_else(|| {
            let mut updated = win.clone();
            updated.is_foreground = true;
            updated.is_minimized = false;
            updated
        }))
    }
}

#[allow(clippy::too_many_arguments)]
async fn launch_and_wait_for_window(
    req: &FocusOrOpenRequest,
    app_key: &str,
    is_browser: bool,
    url: Option<&str>,
    memory: &SessionMemory,
    observer: &DesktopObserver,
    arbiter: &PhysicalInputArbiter,
    timeout_ms: u64,
) -> Result<Option<WindowInfo>, String> {
    #[cfg(windows)]
    {
        let mut launch_args = req.args.clone();
        if is_browser {
            if let Some(u) = url {
                launch_args.push(u.to_string());
            }
        }
        win_input_impl::launch_app_win32(&req.app, app_key, &launch_args)?;

        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        while Instant::now() < deadline {
            if arbiter.kill_switch().is_tripped() {
                return Err("Aborted by Esc×2 kill switch".to_string());
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
            let live = observer.enumerate_windows();
            if let Some(found) =
                memory.find_matching_window(&req.app, req.title_hint.as_deref(), &live)
            {
                let _ = win_input_impl::focus_hwnd(found.hwnd);
                let mut focused = found;
                focused.is_foreground = true;
                focused.is_minimized = false;
                return Ok(Some(focused));
            }
        }
        Ok(None)
    }

    #[cfg(not(windows))]
    {
        let _ = (observer, arbiter, timeout_ms, memory);
        let proc_name = if app_key.is_empty() {
            format!("{}.exe", req.app.trim())
        } else {
            format!("{app_key}.exe")
        };
        let title = if is_browser {
            if let Some(u) = url {
                format!("{u} - {}", req.app.trim())
            } else {
                format!("New Tab - {}", req.app.trim())
            }
        } else {
            req.title_hint
                .clone()
                .unwrap_or_else(|| req.app.trim().to_string())
        };
        let win = crate::platform::uia::mock_uia::spawn_mock_window(proc_name, title);
        Ok(Some(win))
    }
}

#[cfg(windows)]
mod win_input_impl {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::path::Path;
    use std::process::Command;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{BOOL, HWND};
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
        KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
        MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
        MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
    };
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, BringWindowToTop, GetClassNameW, GetForegroundWindow,
        GetWindowThreadProcessId, IsIconic, IsWindow, SetForegroundWindow, ShowWindow, ASFW_ANY,
        SW_RESTORE, SW_SHOW, WHEEL_DELTA,
    };

    use crate::platform::capture::screen_metrics;
    use crate::platform::hooks::{KillSwitch, AETHER_EXTRA_INFO};
    use crate::platform::input::{is_extended_vk, px_to_virtual_abs, MouseButton};

    /// Return `true` if any physical modifier key (`Ctrl`, `Alt`, `Shift`, `Win`) is currently held.
    pub fn any_physical_modifier_held() -> bool {
        const CHECK_VKS: [i32; 6] = [
            0x11, // VK_CONTROL
            0x12, // VK_MENU (Alt)
            0x10, // VK_SHIFT
            0x5B, // VK_LWIN
            0x5C, // VK_RWIN
            0xA5, // VK_RMENU
        ];
        unsafe { CHECK_VKS.iter().any(|&vk| (GetAsyncKeyState(vk) as u16 & 0x8000) != 0) }
    }

    /// Return `true` when the foreground window is Windows 11 Notepad (`RichEditD2DPT` / `Notepad`).
    pub fn is_notepad_foreground() -> bool {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_invalid() {
                return false;
            }
            let mut buf = [0u16; 128];
            let len = GetClassNameW(fg, &mut buf);
            if len <= 0 {
                return false;
            }
            let cls = String::from_utf16_lossy(&buf[..len as usize]);
            cls.eq_ignore_ascii_case("RichEditD2DPT") || cls.eq_ignore_ascii_case("Notepad")
        }
    }

    fn send_inputs(inputs: &[INPUT]) -> Result<(), String> {
        if inputs.is_empty() {
            return Ok(());
        }
        unsafe {
            let sent = SendInput(inputs, size_of::<INPUT>() as i32);
            if sent == 0 {
                return Err("Win32 SendInput returned 0 events sent (UIPI or session lock)".into());
            }
        }
        Ok(())
    }

    fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: AETHER_EXTRA_INFO,
                },
            },
        }
    }

    fn key_vk_input(vk: u16, key_up: bool) -> INPUT {
        let mut flags = KEYBD_EVENT_FLAGS(0);
        if is_extended_vk(vk) {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if key_up {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: AETHER_EXTRA_INFO,
                },
            },
        }
    }

    fn key_unicode_input(code_unit: u16, key_up: bool) -> INPUT {
        let mut flags = KEYEVENTF_UNICODE;
        if key_up {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code_unit,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: AETHER_EXTRA_INFO,
                },
            },
        }
    }

    pub fn send_mouse_move(x: f32, y: f32) -> Result<(), String> {
        let (vl, vt, vw, vh) = screen_metrics();
        let (ax, ay) = px_to_virtual_abs(x, y, vl, vt, vw, vh);
        let input = mouse_input(
            ax,
            ay,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        );
        send_inputs(&[input])
    }

    pub fn send_mouse_button(x: f32, y: f32, button: MouseButton, down: bool) -> Result<(), String> {
        let (vl, vt, vw, vh) = screen_metrics();
        let (ax, ay) = px_to_virtual_abs(x, y, vl, vt, vw, vh);
        let btn_flag = match (button, down) {
            (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
            (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
            (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
            (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
            (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
            (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
        };
        let input = mouse_input(
            ax,
            ay,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | btn_flag,
        );
        send_inputs(&[input])
    }

    pub fn send_mouse_scroll(delta_y: i32, delta_x: i32) -> Result<(), String> {
        let mut batch = Vec::with_capacity(2);
        if delta_y != 0 {
            let wheel_units = delta_y.saturating_mul(WHEEL_DELTA as i32) as u32;
            batch.push(mouse_input(0, 0, wheel_units, MOUSEEVENTF_WHEEL));
        }
        if delta_x != 0 {
            let wheel_units = delta_x.saturating_mul(WHEEL_DELTA as i32) as u32;
            batch.push(mouse_input(0, 0, wheel_units, MOUSEEVENTF_HWHEEL));
        }
        send_inputs(&batch)
    }

    pub fn send_key_vk(vk: u16) -> Result<(), String> {
        let batch = [key_vk_input(vk, false), key_vk_input(vk, true)];
        send_inputs(&batch)
    }

    pub fn send_hotkey_vks(vks: &[u16]) -> Result<(), String> {
        let mut batch = Vec::with_capacity(vks.len() * 2);
        for &vk in vks {
            batch.push(key_vk_input(vk, false));
        }
        for &vk in vks.iter().rev() {
            batch.push(key_vk_input(vk, true));
        }
        send_inputs(&batch)
    }

    pub fn send_unicode_text_batched(text: &str) -> Result<(), String> {
        let normalized = text.replace("\r\n", "\n");
        let mut batch: Vec<INPUT> = Vec::with_capacity(normalized.len() * 2);

        for ch in normalized.chars() {
            match ch {
                '\n' | '\r' => {
                    batch.push(key_vk_input(0x0D, false));
                    batch.push(key_vk_input(0x0D, true));
                }
                '\t' => {
                    batch.push(key_vk_input(0x09, false));
                    batch.push(key_vk_input(0x09, true));
                }
                _ => {
                    let mut utf16 = [0u16; 2];
                    for &unit in ch.encode_utf16(&mut utf16).iter() {
                        batch.push(key_unicode_input(unit, false));
                        batch.push(key_unicode_input(unit, true));
                    }
                }
            }
        }

        // Dispatch in chunks of up to 512 INPUT events (single syscall for all normal strings).
        for chunk in batch.chunks(512) {
            send_inputs(chunk)?;
        }
        Ok(())
    }

    /// Pace `KEYEVENTF_UNICODE` 1 char per `SendInput` with `gap_ms` (12–15ms) so
    /// Windows 11 Notepad (`RichEditD2DPT`) never drops or repeats characters.
    pub async fn send_unicode_text_paced(
        text: &str,
        gap_ms: u64,
        kill_switch: &KillSwitch,
    ) -> Result<(), String> {
        let normalized = text.replace("\r\n", "\n");
        let gap = std::time::Duration::from_millis(gap_ms.clamp(12, 15));

        for ch in normalized.chars() {
            if kill_switch.is_tripped() {
                return Err("Typing aborted by Esc×2 kill switch".to_string());
            }
            match ch {
                '\n' | '\r' => send_key_vk(0x0D)?,
                '\t' => send_key_vk(0x09)?,
                _ => {
                    let mut utf16 = [0u16; 2];
                    for &unit in ch.encode_utf16(&mut utf16).iter() {
                        send_inputs(&[key_unicode_input(unit, false), key_unicode_input(unit, true)])?;
                    }
                }
            }
            tokio::time::sleep(gap).await;
        }
        Ok(())
    }

    pub fn release_all_modifiers_win32() {
        const MODIFIER_VKS: [u16; 11] = [
            0xA2, // VK_LCONTROL
            0xA3, // VK_RCONTROL
            0x11, // VK_CONTROL
            0xA0, // VK_LSHIFT
            0xA1, // VK_RSHIFT
            0x10, // VK_SHIFT
            0xA4, // VK_LMENU
            0xA5, // VK_RMENU
            0x12, // VK_MENU
            0x5B, // VK_LWIN
            0x5C, // VK_RWIN
        ];
        let mut batch = Vec::with_capacity(MODIFIER_VKS.len());
        for vk in MODIFIER_VKS {
            batch.push(key_vk_input(vk, true));
        }
        let _ = send_inputs(&batch);
    }

    pub fn focus_hwnd(hwnd_u64: u64) -> Result<(), String> {
        let hwnd = HWND(hwnd_u64 as usize as *mut c_void);
        unsafe {
            if hwnd.is_invalid() || !IsWindow(hwnd).as_bool() {
                return Err(format!("Window handle 0x{hwnd_u64:x} is no longer valid"));
            }

            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }

            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = BringWindowToTop(hwnd);
            if SetForegroundWindow(hwnd).as_bool() {
                return Ok(());
            }

            // Fallback: attach to foreground thread briefly to bypass Windows foreground lock.
            let fg_hwnd = GetForegroundWindow();
            let fg_tid = if !fg_hwnd.is_invalid() {
                GetWindowThreadProcessId(fg_hwnd, None)
            } else {
                0
            };
            let target_tid = GetWindowThreadProcessId(hwnd, None);
            let our_tid = GetCurrentThreadId();

            let attached_fg = fg_tid != 0
                && fg_tid != our_tid
                && AttachThreadInput(our_tid, fg_tid, BOOL(1)).as_bool();
            let attached_target = target_tid != 0
                && target_tid != our_tid
                && target_tid != fg_tid
                && AttachThreadInput(our_tid, target_tid, BOOL(1)).as_bool();

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);

            if attached_target {
                let _ = AttachThreadInput(our_tid, target_tid, BOOL(0));
            }
            if attached_fg {
                let _ = AttachThreadInput(our_tid, fg_tid, BOOL(0));
            }
        }
        Ok(())
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn resolve_launch_target(raw_app: &str, app_key: &str) -> String {
        let raw_trimmed = raw_app.trim();
        if Path::new(raw_trimmed).exists() {
            return raw_trimmed.to_string();
        }

        let program_files = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
        let program_files_x86 =
            std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
        let local_app_data = std::env::var("LOCALAPPDATA").unwrap_or_default();

        let candidates: Vec<String> = match app_key {
            "chrome" => vec![
                format!(r"{program_files}\Google\Chrome\Application\chrome.exe"),
                format!(r"{program_files_x86}\Google\Chrome\Application\chrome.exe"),
                format!(r"{local_app_data}\Google\Chrome\Application\chrome.exe"),
                "chrome.exe".to_string(),
            ],
            "msedge" => vec![
                format!(r"{program_files_x86}\Microsoft\Edge\Application\msedge.exe"),
                format!(r"{program_files}\Microsoft\Edge\Application\msedge.exe"),
                "msedge.exe".to_string(),
            ],
            "brave" => vec![
                format!(r"{program_files}\BraveSoftware\Brave-Browser\Application\brave.exe"),
                format!(r"{local_app_data}\BraveSoftware\Brave-Browser\Application\brave.exe"),
                "brave.exe".to_string(),
            ],
            "firefox" => vec![
                format!(r"{program_files}\Mozilla Firefox\firefox.exe"),
                "firefox.exe".to_string(),
            ],
            "fl64" => vec![
                format!(r"{program_files}\Image-Line\FL Studio 2025\FL64.exe"),
                format!(r"{program_files}\Image-Line\FL Studio 2024\FL64.exe"),
                format!(r"{program_files}\Image-Line\FL Studio 21\FL64.exe"),
                format!(r"{program_files}\Image-Line\FL Studio 20\FL64.exe"),
                "FL64.exe".to_string(),
            ],
            "code" => vec![
                format!(r"{local_app_data}\Programs\Microsoft VS Code\Code.exe"),
                format!(r"{program_files}\Microsoft VS Code\Code.exe"),
                "code".to_string(),
            ],
            "explorer" => vec!["explorer.exe".to_string()],
            "windowsterminal" => vec!["wt.exe".to_string()],
            "notepad" => vec!["notepad.exe".to_string()],
            "powershell" => vec!["powershell.exe".to_string()],
            "spotify" => vec![
                format!(r"{local_app_data}\Microsoft\WindowsApps\Spotify.exe"),
                "spotify:".to_string(),
            ],
            _ => vec![raw_trimmed.to_string()],
        };

        for c in &candidates {
            if (c.contains('\\') || c.contains('/')) && Path::new(c).exists() {
                return c.clone();
            }
        }
        candidates
            .into_iter()
            .last()
            .unwrap_or_else(|| raw_trimmed.to_string())
    }

    pub fn launch_app_win32(raw_app: &str, app_key: &str, args: &[String]) -> Result<(), String> {
        let target = resolve_launch_target(raw_app, app_key);
        let op_w = to_wide_null("open");
        let file_w = to_wide_null(&target);
        let params_joined = args
            .iter()
            .map(|a| {
                if a.contains(' ') && !a.starts_with('"') {
                    format!("\"{a}\"")
                } else {
                    a.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let params_w = if params_joined.is_empty() {
            None
        } else {
            Some(to_wide_null(&params_joined))
        };

        let hinst = unsafe {
            ShellExecuteW(
                HWND::default(),
                PCWSTR(op_w.as_ptr()),
                PCWSTR(file_w.as_ptr()),
                params_w
                    .as_ref()
                    .map(|v| PCWSTR(v.as_ptr()))
                    .unwrap_or(PCWSTR::null()),
                PCWSTR::null(),
                SW_SHOW,
            )
        };

        if (hinst.0 as isize) > 32 {
            return Ok(());
        }

        // Fallback via Windows shell `cmd /C start "" <target> <args...>`
        let mut cmd = Command::new("cmd");
        cmd.arg("/C").arg("start").arg("").arg(&target);
        for a in args {
            cmd.arg(a);
        }
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to launch '{raw_app}' (target '{target}'): {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vk_table_covers_modifiers_navigation_functions_and_alphanumerics() {
        assert_eq!(vk_from_name("win"), Some(0x5B));
        assert_eq!(vk_from_name("ctrl"), Some(0x11));
        assert_eq!(vk_from_name("alt"), Some(0x12));
        assert_eq!(vk_from_name("shift"), Some(0x10));
        assert_eq!(vk_from_name("enter"), Some(0x0D));
        assert_eq!(vk_from_name("esc"), Some(0x1B));
        assert_eq!(vk_from_name("tab"), Some(0x09));
        assert_eq!(vk_from_name("backspace"), Some(0x08));
        assert_eq!(vk_from_name("space"), Some(0x20));
        assert_eq!(vk_from_name("up"), Some(0x26));
        assert_eq!(vk_from_name("down"), Some(0x28));
        assert_eq!(vk_from_name("left"), Some(0x25));
        assert_eq!(vk_from_name("right"), Some(0x27));
        assert_eq!(vk_from_name("F1"), Some(0x70));
        assert_eq!(vk_from_name("f12"), Some(0x7B));
        assert_eq!(vk_from_name("a"), Some(0x41));
        assert_eq!(vk_from_name("Z"), Some(0x5A));
        assert_eq!(vk_from_name("0"), Some(0x30));
        assert_eq!(vk_from_name("9"), Some(0x39));
        assert!(is_extended_vk(0x25));
        assert!(is_extended_vk(0x5B));
        assert!(!is_extended_vk(0x41));
    }

    #[test]
    fn virtual_desktop_abs_handles_primary_and_negative_monitor_origins() {
        assert_eq!(px_to_virtual_abs(0.0, 0.0, 0, 0, 1920, 1080), (0, 0));
        assert_eq!(
            px_to_virtual_abs(1919.0, 1079.0, 0, 0, 1920, 1080),
            (65535, 65535)
        );
        // Secondary monitor to the left (-1920..0) in a 3840x1080 virtual desktop
        assert_eq!(px_to_virtual_abs(-1920.0, 0.0, -1920, 0, 3840, 1080), (0, 0));
        assert_eq!(
            px_to_virtual_abs(1919.0, 1079.0, -1920, 0, 3840, 1080),
            (65535, 65535)
        );
    }

    #[tokio::test]
    async fn arbiter_logs_actions_and_aborts_immediately_when_kill_switch_tripped() {
        let ks = KillSwitch::new();
        let arbiter = PhysicalInputArbiter::new(Arc::clone(&ks));

        arbiter.move_mouse_px(320.0, 240.0).await.unwrap();
        arbiter
            .click_px(320.0, 240.0, MouseButton::Left, 10)
            .await
            .unwrap();
        arbiter
            .type_text_unicode("hello aether", false, true)
            .await
            .unwrap();
        arbiter
            .hotkey(&["ctrl".to_string(), "l".to_string()])
            .await
            .unwrap();
        arbiter.scroll_px(Some((400.0, 300.0)), -3, 0).await.unwrap();

        #[cfg(not(windows))]
        assert_eq!(arbiter.mock_events().len(), 5);

        ks.simulate_double_esc();
        let err = arbiter
            .click_px(100.0, 100.0, MouseButton::Left, 5)
            .await
            .unwrap_err();
        assert!(err.contains("kill switch"));
    }

    #[tokio::test]
    async fn focus_or_open_reuses_existing_chrome_and_opens_tab_instead_of_duplicate() {
        let ks = KillSwitch::new();
        let arbiter = PhysicalInputArbiter::new(ks);
        let observer = DesktopObserver::new();
        let memory = SessionMemory::new();

        #[cfg(not(windows))]
        {
            // Chrome is already present in mock windows -> must reuse existing window, NOT spawn new!
            let req = FocusOrOpenRequest {
                app: "Google Chrome".to_string(),
                title_hint: None,
                url: Some("https://github.com".to_string()),
                args: Vec::new(),
                launch_if_missing: true,
            };
            let res = WindowController::focus_or_open(&req, &memory, &observer, &arbiter)
                .await
                .unwrap();
            assert!(res.ok);
            assert!(res.reused_existing);
            assert!(!res.spawned_new);
            assert_eq!(res.navigated_url.as_deref(), Some("https://github.com"));

            let events = arbiter.mock_events();
            assert!(events.iter().any(|e| e == "hotkey(ctrl+t)"));
            assert!(events.iter().any(|e| e.contains("https://github.com")));

            // Launching a missing app spawns it once, and a second call reuses it!
            let notepad_req = FocusOrOpenRequest {
                app: "notepad".to_string(),
                title_hint: None,
                url: None,
                args: Vec::new(),
                launch_if_missing: true,
            };
            let r1 = WindowController::focus_or_open(&notepad_req, &memory, &observer, &arbiter)
                .await
                .unwrap();
            assert!(r1.ok && r1.spawned_new && !r1.reused_existing);

            let r2 = WindowController::focus_or_open(&notepad_req, &memory, &observer, &arbiter)
                .await
                .unwrap();
            assert!(r2.ok && r2.reused_existing && !r2.spawned_new);
        }

        #[cfg(windows)]
        {
            // On headless Windows CI, verify focus_or_open respects launch_if_missing=false
            // without spawning external GUI apps on the runner.
            let missing_req = FocusOrOpenRequest {
                app: "aether_nonexistent_test_app_9999".to_string(),
                title_hint: None,
                url: None,
                args: Vec::new(),
                launch_if_missing: false,
            };
            let res = WindowController::focus_or_open(&missing_req, &memory, &observer, &arbiter)
                .await
                .unwrap();
            assert!(!res.ok);
            assert!(!res.reused_existing);
            assert!(!res.spawned_new);
        }
    }

    #[tokio::test]
    async fn destructive_hotkey_detection_and_blocking() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();

        assert!(is_destructive_hotkey(&s(&["Alt", "F4"])));
        assert!(is_destructive_hotkey(&s(&["lalt", "f4"])));
        assert!(is_destructive_hotkey(&s(&["Ctrl", "Q"])));
        assert!(is_destructive_hotkey(&s(&["control", "q"])));
        assert!(is_destructive_hotkey(&s(&["Shift", "Delete"])));
        assert!(is_destructive_hotkey(&s(&["lshift", "del"])));
        assert!(is_destructive_hotkey(&s(&["Win", "R"])));
        assert!(is_destructive_hotkey(&s(&["super", "r"])));
        assert!(is_destructive_hotkey(&s(&["Win", "L"])));
        assert!(is_destructive_hotkey(&s(&["rwin", "l"])));

        assert!(!is_destructive_hotkey(&s(&["Ctrl", "C"])));
        assert!(!is_destructive_hotkey(&s(&["Ctrl", "T"])));
        assert!(!is_destructive_hotkey(&s(&["Ctrl", "L"])));
        assert!(!is_destructive_hotkey(&s(&["Alt", "Tab"])));
        assert!(!is_destructive_hotkey(&s(&["F4"])));

        let ks = KillSwitch::new();
        let arbiter = PhysicalInputArbiter::new(ks);
        let err = arbiter.hotkey(&s(&["Alt", "F4"])).await.unwrap_err();
        assert!(err.contains("destructive"));
        let err = arbiter.hotkey(&s(&["Win", "L"])).await.unwrap_err();
        assert!(err.contains("destructive"));
    }
}
