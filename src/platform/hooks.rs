//! Hardware-level `<1ms` safety hooks (`WH_KEYBOARD_LL` + `WH_MOUSE_LL`) for Aether v4.0.
//!
//! Guarantees:
//! - Double-`Esc` (`Esc × 2` within `450ms`) trips an atomic kill flag in `<1ms` and fires
//!   registered emergency-stop callbacks.
//! - Push-to-Talk hotkey chord detection (default `"Ctrl+Space"`, dynamically updatable via
//!   `set_ptt_hotkey`) with lock-free press/release transition callbacks (`register_on_ptt`).
//! - Physical mouse movement (`>24px`) or physical clicks while `agents_active` is `true`
//!   set the user-yield flag so Aether yields control immediately.
//! - Hook-loss fail-safe watchdog: if Windows drops `WH_KEYBOARD_LL` while `agents_active` is
//!   `true`, `hooks_lost` trips `KillSwitch` and releases all modifiers immediately.
//! - **NEVER swallows or blocks a single input event**: unconditionally calls
//!   `CallNextHookEx(None, n_code, w_param, l_param)` on every keyboard & mouse event.
//! - Ignores Aether-injected events (`LLKHF_INJECTED`, `LLMHF_INJECTED`, and
//!   `dwExtraInfo == AETHER_EXTRA_INFO`).

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

/// Magic `dwExtraInfo` tag attached to every Win32 `SendInput` event emitted by Aether
/// so the low-level safety hooks instantly recognize and ignore Aether's own synthetic input.
pub const AETHER_EXTRA_INFO: usize = 0xAE74_E801;

/// Default Push-to-Talk hotkey chord.
pub const DEFAULT_PTT_HOTKEY: &str = "Ctrl+Space";

/// Maximum interval between two physical `Esc` presses to trip the hardware kill switch.
pub const DOUBLE_ESC_WINDOW_MS: u64 = 450;

/// Physical mouse displacement threshold (in pixels) while agents are active to signal user yield.
pub const PHYSICAL_MOUSE_YIELD_PX: i32 = 24;

// Modifier bitmask bits for lock-free PTT chord tracking inside `KillSwitch`.
const MOD_CTRL: u32 = 1 << 0;
const MOD_ALT: u32 = 1 << 1;
const MOD_SHIFT: u32 = 1 << 2;
const MOD_WIN: u32 = 1 << 3;

type Callback = Box<dyn Fn() + Send + Sync + 'static>;

/// Parsed Push-to-Talk chord stored atomically for zero-lock hook-proc evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedChord {
    required_mods: u32,
    trigger_vk: u32,
}

impl Default for ParsedChord {
    fn default() -> Self {
        Self {
            required_mods: MOD_CTRL,
            trigger_vk: 0x20, // VK_SPACE
        }
    }
}

fn parse_ptt_chord(chord: &str) -> ParsedChord {
    let mut required_mods = 0u32;
    let mut trigger_vk = 0u32;

    for raw in chord.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "lctrl" | "rctrl" | "lcontrol" | "rcontrol" => {
                required_mods |= MOD_CTRL;
            }
            "alt" | "menu" | "lalt" | "ralt" | "lmenu" | "rmenu" | "option" => {
                required_mods |= MOD_ALT;
            }
            "shift" | "lshift" | "rshift" => {
                required_mods |= MOD_SHIFT;
            }
            "win" | "lwin" | "rwin" | "super" | "meta" | "cmd" | "command" | "windows" => {
                required_mods |= MOD_WIN;
            }
            other => {
                if let Some(vk) = crate::platform::input::vk_from_name(other) {
                    trigger_vk = vk as u32;
                }
            }
        }
    }

    if trigger_vk == 0 {
        ParsedChord::default()
    } else {
        ParsedChord {
            required_mods,
            trigger_vk,
        }
    }
}

#[inline]
fn modifier_bit_for_vk(vk: u32) -> u32 {
    match vk {
        0x11 | 0xA2 | 0xA3 => MOD_CTRL,
        0x12 | 0xA4 | 0xA5 => MOD_ALT,
        0x10 | 0xA0 | 0xA1 => MOD_SHIFT,
        0x5B | 0x5C => MOD_WIN,
        _ => 0,
    }
}

/// Hardware-level `<1ms` double-Escape kill switch, Push-to-Talk chord detector,
/// physical-user-yield monitor, and hook-loss fail-safe watchdog.
pub struct KillSwitch {
    tripped: AtomicBool,
    trigger_count: AtomicU64,
    user_yielded: AtomicBool,
    agents_active: AtomicBool,
    hooks_lost: AtomicBool,
    kb_hook_installed: AtomicBool,
    last_esc_ms: AtomicU64,
    epoch: Instant,
    mouse_anchor_set: AtomicBool,
    mouse_anchor_x: AtomicI32,
    mouse_anchor_y: AtomicI32,

    // Lock-free Push-to-Talk state
    ptt_label: Mutex<String>,
    ptt_required_mods: AtomicU32,
    ptt_trigger_vk: AtomicU32,
    held_mods: AtomicU32,
    ptt_trigger_held: AtomicBool,
    ptt_active: AtomicBool,

    on_trip: Mutex<Vec<Callback>>,
    on_yield: Mutex<Vec<Callback>>,
    on_ptt_press: Mutex<Vec<Callback>>,
    on_ptt_release: Mutex<Vec<Callback>>,
    running: AtomicBool,
    #[cfg(windows)]
    hook_thread_id: AtomicU32,
    hook_thread: Mutex<Option<JoinHandle<()>>>,
    #[cfg(windows)]
    notify_tx: Mutex<Option<std::sync::mpsc::Sender<HookSignal>>>,
    #[cfg(windows)]
    notify_thread: Mutex<Option<JoinHandle<()>>>,
}

/// Alias for callers referring to `KillSwitch` as `SafetyHooks`.
pub type SafetyHooks = KillSwitch;

#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
enum HookSignal {
    Trip,
    Yield,
    PttPress,
    PttRelease,
}

/// Outcome of a lock-free PTT key-transition check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PttTransition {
    None,
    Pressed,
    Released,
}

impl std::fmt::Debug for KillSwitch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KillSwitch")
            .field("tripped", &self.is_tripped())
            .field("trigger_count", &self.trigger_count())
            .field("user_yielded", &self.is_user_yielded())
            .field("agents_active", &self.agents_active())
            .field("hooks_lost", &self.hooks_lost())
            .field("ptt_hotkey", &self.ptt_hotkey())
            .field("ptt_active", &self.is_ptt_active())
            .field("running", &self.running.load(Ordering::Acquire))
            .finish()
    }
}

impl KillSwitch {
    /// Construct a new `KillSwitch` wrapped in an `Arc`.
    pub fn new() -> Arc<Self> {
        let default_chord = parse_ptt_chord(DEFAULT_PTT_HOTKEY);
        Arc::new(Self {
            tripped: AtomicBool::new(false),
            trigger_count: AtomicU64::new(0),
            user_yielded: AtomicBool::new(false),
            agents_active: AtomicBool::new(false),
            hooks_lost: AtomicBool::new(false),
            kb_hook_installed: AtomicBool::new(false),
            last_esc_ms: AtomicU64::new(0),
            epoch: Instant::now(),
            mouse_anchor_set: AtomicBool::new(false),
            mouse_anchor_x: AtomicI32::new(0),
            mouse_anchor_y: AtomicI32::new(0),
            ptt_label: Mutex::new(DEFAULT_PTT_HOTKEY.to_string()),
            ptt_required_mods: AtomicU32::new(default_chord.required_mods),
            ptt_trigger_vk: AtomicU32::new(default_chord.trigger_vk),
            held_mods: AtomicU32::new(0),
            ptt_trigger_held: AtomicBool::new(false),
            ptt_active: AtomicBool::new(false),
            on_trip: Mutex::new(Vec::new()),
            on_yield: Mutex::new(Vec::new()),
            on_ptt_press: Mutex::new(Vec::new()),
            on_ptt_release: Mutex::new(Vec::new()),
            running: AtomicBool::new(false),
            #[cfg(windows)]
            hook_thread_id: AtomicU32::new(0),
            hook_thread: Mutex::new(None),
            #[cfg(windows)]
            notify_tx: Mutex::new(None),
            #[cfg(windows)]
            notify_thread: Mutex::new(None),
        })
    }

    #[inline]
    fn elapsed_ms(&self) -> u64 {
        // Ensure non-zero monotonic millisecond timestamp (0 is sentinel for "no prior Esc").
        (self.epoch.elapsed().as_millis() as u64).saturating_add(1)
    }

    /// Start the dedicated global low-level hook thread (`WH_KEYBOARD_LL` + `WH_MOUSE_LL` on Windows).
    ///
    /// Idempotent: calling multiple times only spawns one hook thread.
    pub fn start_global_hook(self: &Arc<Self>) {
        if self
            .running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        self.hooks_lost.store(false, Ordering::Release);

        #[cfg(windows)]
        {
            win_hooks::start_win32_hooks(self);
        }

        #[cfg(not(windows))]
        {
            self.kb_hook_installed.store(true, Ordering::Release);
            tracing::debug!("KillSwitch mock safety hooks active (non-Windows target)");
        }
    }

    /// Convenience alias for [`KillSwitch::start_global_hook`].
    pub fn start(self: &Arc<Self>) {
        self.start_global_hook();
    }

    /// Dynamically update the Push-to-Talk hotkey chord (e.g. `"Ctrl+Space"`, `"Alt+Space"`, `"F9"`).
    pub fn set_ptt_hotkey(&self, chord: &str) {
        let trimmed = chord.trim();
        let label = if trimmed.is_empty() {
            DEFAULT_PTT_HOTKEY.to_string()
        } else {
            trimmed.to_string()
        };
        let parsed = parse_ptt_chord(&label);
        self.ptt_required_mods
            .store(parsed.required_mods, Ordering::Release);
        self.ptt_trigger_vk
            .store(parsed.trigger_vk, Ordering::Release);
        self.held_mods.store(0, Ordering::Release);
        self.ptt_trigger_held.store(false, Ordering::Release);
        self.ptt_active.store(false, Ordering::Release);

        let mut guard = self.ptt_label.lock().unwrap_or_else(|e| e.into_inner());
        *guard = label;
    }

    /// Return the currently configured Push-to-Talk hotkey chord label.
    pub fn ptt_hotkey(&self) -> String {
        self.ptt_label
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Return `true` while the Push-to-Talk chord is currently held down.
    #[inline]
    pub fn is_ptt_active(&self) -> bool {
        self.ptt_active.load(Ordering::Acquire)
    }

    /// Register Push-to-Talk press and release callbacks.
    pub fn register_on_ptt(&self, on_press: Callback, on_release: Callback) {
        {
            let mut guard = self.on_ptt_press.lock().unwrap_or_else(|e| e.into_inner());
            guard.push(on_press);
        }
        {
            let mut guard = self.on_ptt_release.lock().unwrap_or_else(|e| e.into_inner());
            guard.push(on_release);
        }
    }

    /// Return `true` if Windows silently dropped `WH_KEYBOARD_LL` (triggering the fail-safe).
    #[inline]
    pub fn hooks_lost(&self) -> bool {
        self.hooks_lost.load(Ordering::Acquire)
    }

    /// Fail-safe handler invoked if `WH_KEYBOARD_LL` is lost while agents are active.
    /// Marks `hooks_lost`, releases all modifiers, and trips the kill switch immediately.
    pub fn trigger_hooks_lost_failsafe(&self) {
        self.kb_hook_installed.store(false, Ordering::Release);
        self.hooks_lost.store(true, Ordering::Release);
        if self.agents_active.load(Ordering::Acquire) {
            tracing::error!("WH_KEYBOARD_LL hook lost while agents active; tripping kill switch!");
            crate::platform::input::release_all_modifiers();
            self.trip();
        }
    }

    /// Immediately trip the kill switch, increment `trigger_count`, and invoke all registered callbacks.
    pub fn trip(&self) {
        self.tripped.store(true, Ordering::Release);
        self.trigger_count.fetch_add(1, Ordering::AcqRel);
        self.invoke_trip_callbacks();
    }

    /// Reset tripped and user-yield state before launching a new swarm wave.
    pub fn reset_for_run(&self) {
        self.tripped.store(false, Ordering::Release);
        self.user_yielded.store(false, Ordering::Release);
        self.last_esc_ms.store(0, Ordering::Release);
        self.mouse_anchor_set.store(false, Ordering::Release);
    }

    /// Return `true` if the kill switch has been tripped (`Esc × 2`, `hooks_lost`, or explicit `trip()`).
    #[inline]
    pub fn is_tripped(&self) -> bool {
        self.tripped.load(Ordering::Acquire)
    }

    /// Alias for [`KillSwitch::is_tripped`].
    #[inline]
    pub fn is_killed(&self) -> bool {
        self.is_tripped()
    }

    /// Total number of times the kill switch has been tripped during this process lifetime.
    #[inline]
    pub fn trigger_count(&self) -> u64 {
        self.trigger_count.load(Ordering::Acquire)
    }

    /// Mark whether Aether cursors/agents are currently actively controlling the desktop.
    ///
    /// While `true`, physical user mouse movement (`>24px`) or physical clicks set `user_yielded`,
    /// and a lost `WH_KEYBOARD_LL` hook trips the fail-safe immediately.
    pub fn set_agents_active(&self, active: bool) {
        self.agents_active.store(active, Ordering::Release);
        self.mouse_anchor_set.store(false, Ordering::Release);
        if !active {
            self.user_yielded.store(false, Ordering::Release);
        } else if self.hooks_lost.load(Ordering::Acquire) {
            crate::platform::input::release_all_modifiers();
            self.trip();
        }
    }

    /// Return `true` while agents are marked active.
    #[inline]
    pub fn agents_active(&self) -> bool {
        self.agents_active.load(Ordering::Acquire)
    }

    /// Return `true` if physical user mouse activity requested yield while agents were active.
    #[inline]
    pub fn is_user_yielded(&self) -> bool {
        self.user_yielded.load(Ordering::Acquire)
    }

    /// Clear the physical user-yield flag without resetting `trigger_count`.
    pub fn clear_user_yield(&self) {
        self.user_yielded.store(false, Ordering::Release);
        self.mouse_anchor_set.store(false, Ordering::Release);
    }

    /// Register a callback invoked whenever the kill switch trips.
    pub fn register_on_trip(&self, cb: Callback) {
        let mut guard = self.on_trip.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(cb);
    }

    /// Register a callback invoked whenever physical user mouse input triggers yield.
    pub fn register_on_yield(&self, cb: Callback) {
        let mut guard = self.on_yield.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(cb);
    }

    fn invoke_trip_callbacks(&self) {
        let guard = self.on_trip.lock().unwrap_or_else(|e| e.into_inner());
        for cb in guard.iter() {
            cb();
        }
    }

    fn invoke_yield_callbacks(&self) {
        let guard = self.on_yield.lock().unwrap_or_else(|e| e.into_inner());
        for cb in guard.iter() {
            cb();
        }
    }

    fn invoke_ptt_press_callbacks(&self) {
        let guard = self.on_ptt_press.lock().unwrap_or_else(|e| e.into_inner());
        for cb in guard.iter() {
            cb();
        }
    }

    fn invoke_ptt_release_callbacks(&self) {
        let guard = self.on_ptt_release.lock().unwrap_or_else(|e| e.into_inner());
        for cb in guard.iter() {
            cb();
        }
    }

    /// Lock-free hot-path handler called on each physical `VK_ESCAPE` keydown.
    /// Returns `true` if this press completed a `<450ms` double-`Esc` kill gesture.
    pub(crate) fn handle_physical_esc_at(&self, now_ms: u64) -> bool {
        let prev = self.last_esc_ms.swap(now_ms, Ordering::AcqRel);
        if prev != 0 && now_ms.saturating_sub(prev) < DOUBLE_ESC_WINDOW_MS {
            self.last_esc_ms.store(0, Ordering::Release);
            self.tripped.store(true, Ordering::Release);
            self.trigger_count.fetch_add(1, Ordering::AcqRel);
            return true;
        }
        false
    }

    /// Lock-free hot-path handler tracking the configured Push-to-Talk chord transitions.
    pub(crate) fn handle_physical_key_for_ptt(&self, vk: u32, down: bool) -> PttTransition {
        let mod_bit = modifier_bit_for_vk(vk);
        if mod_bit != 0 {
            if down {
                self.held_mods.fetch_or(mod_bit, Ordering::AcqRel);
            } else {
                self.held_mods.fetch_and(!mod_bit, Ordering::AcqRel);
            }
        }

        let trigger_vk = self.ptt_trigger_vk.load(Ordering::Acquire);
        if vk == trigger_vk {
            self.ptt_trigger_held.store(down, Ordering::Release);
        }

        let req_mods = self.ptt_required_mods.load(Ordering::Acquire);
        let cur_mods = self.held_mods.load(Ordering::Acquire);
        let trigger_held = self.ptt_trigger_held.load(Ordering::Acquire);
        let should_be_active = trigger_held && (cur_mods & req_mods) == req_mods;

        let was_active = self.ptt_active.swap(should_be_active, Ordering::AcqRel);
        match (was_active, should_be_active) {
            (false, true) => PttTransition::Pressed,
            (true, false) => PttTransition::Released,
            _ => PttTransition::None,
        }
    }

    /// Lock-free hot-path handler called on each physical mouse event.
    /// Returns `true` if this event newly set the user-yield flag.
    pub(crate) fn handle_physical_mouse_event(&self, x: i32, y: i32, is_click: bool) -> bool {
        if !self.agents_active.load(Ordering::Acquire) {
            return false;
        }
        if is_click {
            return !self.user_yielded.swap(true, Ordering::AcqRel);
        }

        if !self.mouse_anchor_set.swap(true, Ordering::AcqRel) {
            self.mouse_anchor_x.store(x, Ordering::Release);
            self.mouse_anchor_y.store(y, Ordering::Release);
            return false;
        }

        let ax = self.mouse_anchor_x.load(Ordering::Acquire);
        let ay = self.mouse_anchor_y.load(Ordering::Acquire);
        let dx = (x - ax) as i64;
        let dy = (y - ay) as i64;
        let thresh = PHYSICAL_MOUSE_YIELD_PX as i64;
        if dx * dx + dy * dy > thresh * thresh {
            return !self.user_yielded.swap(true, Ordering::AcqRel);
        }
        false
    }

    /// Test / mock helper: simulate a single physical `Esc` press (does not trip by itself).
    pub fn simulate_single_esc(&self) {
        let now = self.elapsed_ms();
        if self.handle_physical_esc_at(now) {
            self.invoke_trip_callbacks();
        }
    }

    /// Test / mock helper: simulate a rapid double-`Esc` (`<450ms`) triggering the kill switch.
    pub fn simulate_double_esc(&self) {
        let t0 = self.elapsed_ms();
        let _ = self.handle_physical_esc_at(t0);
        if self.handle_physical_esc_at(t0.saturating_add(80)) {
            self.invoke_trip_callbacks();
        }
    }

    /// Test / mock helper: simulate a physical key transition for PTT chord testing.
    pub fn simulate_physical_key(&self, vk: u32, down: bool) {
        match self.handle_physical_key_for_ptt(vk, down) {
            PttTransition::Pressed => self.invoke_ptt_press_callbacks(),
            PttTransition::Released => self.invoke_ptt_release_callbacks(),
            PttTransition::None => {}
        }
    }

    /// Test / mock helper: simulate a physical mouse move or click at `(x, y)`.
    pub fn simulate_physical_mouse(&self, x: i32, y: i32, is_click: bool) {
        if self.handle_physical_mouse_event(x, y, is_click) {
            self.invoke_yield_callbacks();
        }
    }

    /// Cleanly stop the hook thread (posts `WM_QUIT` and unhooks both hooks on Windows).
    pub fn shutdown(&self) {
        if !self.running.swap(false, Ordering::AcqRel) {
            return;
        }
        self.kb_hook_installed.store(false, Ordering::Release);

        #[cfg(windows)]
        {
            win_hooks::stop_win32_hooks(self);
        }

        if let Some(handle) = self
            .hook_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
    }

    /// Alias for [`KillSwitch::shutdown`].
    pub fn stop(&self) {
        self.shutdown();
    }
}

impl Drop for KillSwitch {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
mod win_hooks {
    use std::sync::atomic::Ordering;
    use std::sync::{mpsc, Arc, Mutex, OnceLock, Weak};
    use std::thread;
    use std::time::Duration;
    use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, PM_NOREMOVE};

    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
        LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP,
        WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN,
        WM_SYSKEYUP,
    };

    use super::{HookSignal, KillSwitch, PttTransition, AETHER_EXTRA_INFO};

    static GLOBAL_KILL_SWITCH: OnceLock<Mutex<Option<Weak<KillSwitch>>>> = OnceLock::new();

    fn global_slot() -> &'static Mutex<Option<Weak<KillSwitch>>> {
        GLOBAL_KILL_SWITCH.get_or_init(|| Mutex::new(None))
    }

    fn current_kill_switch() -> Option<Arc<KillSwitch>> {
        let guard = global_slot().try_lock().ok()?;
        guard.as_ref()?.upgrade()
    }

    fn dispatch_signal(ks: &KillSwitch, sig: HookSignal) {
        if let Ok(guard) = ks.notify_tx.try_lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(sig);
            }
        }
    }

    unsafe extern "system" fn keyboard_hook_proc(
        n_code: i32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        if n_code >= 0 {
            let msg = w_param.0 as u32;
            let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            if is_down || is_up {
                let kb = &*(l_param.0 as *const KBDLLHOOKSTRUCT);
                let is_injected = (kb.flags.0 & LLKHF_INJECTED.0) != 0
                    || kb.dwExtraInfo == AETHER_EXTRA_INFO;
                if !is_injected {
                    if let Some(ks) = current_kill_switch() {
                        if is_down && kb.vkCode == VK_ESCAPE.0 as u32 {
                            let now_ms = ks.elapsed_ms();
                            if ks.handle_physical_esc_at(now_ms) {
                                dispatch_signal(&ks, HookSignal::Trip);
                            }
                        }

                        match ks.handle_physical_key_for_ptt(kb.vkCode, is_down) {
                            PttTransition::Pressed => dispatch_signal(&ks, HookSignal::PttPress),
                            PttTransition::Released => dispatch_signal(&ks, HookSignal::PttRelease),
                            PttTransition::None => {}
                        }
                    }
                }
            }
        }
        // CRITICAL: Unconditionally pass every event down the hook chain — never swallow input.
        CallNextHookEx(None, n_code, w_param, l_param)
    }

    unsafe extern "system" fn mouse_hook_proc(
        n_code: i32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        if n_code >= 0 {
            let msg = w_param.0 as u32;
            let is_click = msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN || msg == WM_MBUTTONDOWN;
            if is_click || msg == WM_MOUSEMOVE {
                let ms = &*(l_param.0 as *const MSLLHOOKSTRUCT);
                let is_injected =
                    (ms.flags & LLMHF_INJECTED) != 0 || ms.dwExtraInfo == AETHER_EXTRA_INFO;
                if !is_injected {
                    if let Some(ks) = current_kill_switch() {
                        if ks.handle_physical_mouse_event(ms.pt.x, ms.pt.y, is_click) {
                            dispatch_signal(&ks, HookSignal::Yield);
                        }
                    }
                }
            }
        }
        // CRITICAL: Unconditionally pass every event down the hook chain — never swallow input.
        CallNextHookEx(None, n_code, w_param, l_param)
    }

    pub fn start_win32_hooks(ks: &Arc<KillSwitch>) {
        {
            let mut slot = global_slot().lock().unwrap_or_else(|e| e.into_inner());
            *slot = Some(Arc::downgrade(ks));
        }

        // Dedicated non-blocking callback dispatch thread so LL hook procs return in microseconds.
        let (tx, rx) = mpsc::channel::<HookSignal>();
        {
            let mut guard = ks.notify_tx.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(tx);
        }
        let ks_notify = Arc::clone(ks);
        let notify_handle = thread::Builder::new()
            .name("aether-hook-notify".to_string())
            .spawn(move || {
                while let Ok(sig) = rx.recv() {
                    match sig {
                        HookSignal::Trip => ks_notify.invoke_trip_callbacks(),
                        HookSignal::Yield => ks_notify.invoke_yield_callbacks(),
                        HookSignal::PttPress => ks_notify.invoke_ptt_press_callbacks(),
                        HookSignal::PttRelease => ks_notify.invoke_ptt_release_callbacks(),
                    }
                }
            })
            .ok();
        {
            let mut guard = ks.notify_thread.lock().unwrap_or_else(|e| e.into_inner());
            *guard = notify_handle;
        }

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let ks_hook = Arc::clone(ks);
        let handle = thread::Builder::new()
            .name("aether-win32-hooks".to_string())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                ks_hook.hook_thread_id.store(tid, Ordering::Release);

                // Force message queue creation before signaling readiness so PostThreadMessageW succeeds.
                let mut init_msg = MSG::default();
                let _ = PeekMessageW(&mut init_msg, HWND::default(), 0, 0, PM_NOREMOVE);
                let _ = ready_tx.send(());

                let hinst = GetModuleHandleW(None)
                    .map(|m| HINSTANCE(m.0))
                    .unwrap_or_default();

                let kb_hook: Option<HHOOK> =
                    match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), hinst, 0) {
                        Ok(h) => {
                            ks_hook.kb_hook_installed.store(true, Ordering::Release);
                            Some(h)
                        }
                        Err(e) => {
                            tracing::warn!("Failed to install WH_KEYBOARD_LL hook: {e}");
                            ks_hook.trigger_hooks_lost_failsafe();
                            None
                        }
                    };

                let mouse_hook: Option<HHOOK> =
                    match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), hinst, 0) {
                        Ok(h) => Some(h),
                        Err(e) => {
                            tracing::warn!("Failed to install WH_MOUSE_LL hook: {e}");
                            None
                        }
                    };

                if kb_hook.is_some() || mouse_hook.is_some() {
                    let mut msg = MSG::default();
                    while ks_hook.running.load(Ordering::Acquire) {
                        let ret = GetMessageW(&mut msg, HWND::default(), 0, 0);
                        if ret.0 <= 0 {
                            break;
                        }
                        let _ = TranslateMessage(&msg);
                        let _ = DispatchMessageW(&msg);
                    }
                }

                // If the hook message loop exited unexpectedly while still running, trip fail-safe!
                if ks_hook.running.load(Ordering::Acquire) {
                    ks_hook.trigger_hooks_lost_failsafe();
                }

                if let Some(h) = kb_hook {
                    let _ = UnhookWindowsHookEx(h);
                }
                if let Some(h) = mouse_hook {
                    let _ = UnhookWindowsHookEx(h);
                }
                ks_hook.kb_hook_installed.store(false, Ordering::Release);
                ks_hook.hook_thread_id.store(0, Ordering::Release);
            });

        match handle {
            Ok(h) => {
                let _ = ready_rx.recv_timeout(Duration::from_millis(500));
                let mut guard = ks.hook_thread.lock().unwrap_or_else(|e| e.into_inner());
                *guard = Some(h);
            }
            Err(e) => {
                tracing::error!("Failed to spawn Win32 hook thread: {e}");
                ks.running.store(false, Ordering::Release);
                ks.trigger_hooks_lost_failsafe();
            }
        }
    }

    pub fn stop_win32_hooks(ks: &KillSwitch) {
        let tid = ks.hook_thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }

        // Drop notification sender so callback dispatcher thread exits cleanly.
        {
            let mut tx_guard = ks.notify_tx.lock().unwrap_or_else(|e| e.into_inner());
            let _ = tx_guard.take();
        }
        if let Some(h) = ks
            .notify_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            if h.thread().id() != thread::current().id() {
                let _ = h.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn double_esc_within_450ms_trips_and_fires_callback() {
        let ks = KillSwitch::new();
        let fired = Arc::new(AtomicUsize::new(0));
        let fired_clone = Arc::clone(&fired);
        ks.register_on_trip(Box::new(move || {
            fired_clone.fetch_add(1, Ordering::SeqCst);
        }));

        // Single Esc does not trip
        ks.simulate_single_esc();
        assert!(!ks.is_tripped());
        assert_eq!(ks.trigger_count(), 0);

        // Two Esc presses >450ms apart do not trip
        ks.reset_for_run();
        assert!(!ks.handle_physical_esc_at(1000));
        assert!(!ks.handle_physical_esc_at(1500));
        assert!(!ks.is_tripped());

        // Double Esc within 450ms trips immediately
        ks.reset_for_run();
        ks.simulate_double_esc();
        assert!(ks.is_tripped());
        assert!(ks.is_killed());
        assert_eq!(ks.trigger_count(), 1);
        assert_eq!(fired.load(Ordering::SeqCst), 1);

        ks.reset_for_run();
        assert!(!ks.is_tripped());
        assert_eq!(ks.trigger_count(), 1);
    }

    #[test]
    fn physical_mouse_move_over_24px_or_click_triggers_yield_only_when_agents_active() {
        let ks = KillSwitch::new();
        let yields = Arc::new(AtomicUsize::new(0));
        let yields_clone = Arc::clone(&yields);
        ks.register_on_yield(Box::new(move || {
            yields_clone.fetch_add(1, Ordering::SeqCst);
        }));

        // Inactive agents -> ignored
        ks.simulate_physical_mouse(100, 100, false);
        ks.simulate_physical_mouse(500, 500, false);
        ks.simulate_physical_mouse(500, 500, true);
        assert!(!ks.is_user_yielded());
        assert_eq!(yields.load(Ordering::SeqCst), 0);

        // Active agents: small move <= 24px does NOT yield
        ks.set_agents_active(true);
        ks.simulate_physical_mouse(200, 200, false); // sets anchor
        ks.simulate_physical_mouse(215, 210, false); // dist = sqrt(325) ≈ 18px <= 24px
        assert!(!ks.is_user_yielded());

        // Move > 24px yields immediately
        ks.simulate_physical_mouse(230, 200, false); // dist = 30px > 24px
        assert!(ks.is_user_yielded());
        assert_eq!(yields.load(Ordering::SeqCst), 1);

        // Physical click yields immediately even on first event
        ks.clear_user_yield();
        assert!(!ks.is_user_yielded());
        ks.simulate_physical_mouse(300, 300, true);
        assert!(ks.is_user_yielded());
        assert_eq!(yields.load(Ordering::SeqCst), 2);

        ks.stop();
    }

    #[test]
    fn ptt_chord_press_release_and_dynamic_rebind() {
        let ks = KillSwitch::new();
        let presses = Arc::new(AtomicUsize::new(0));
        let releases = Arc::new(AtomicUsize::new(0));
        let p = Arc::clone(&presses);
        let r = Arc::clone(&releases);
        ks.register_on_ptt(
            Box::new(move || {
                p.fetch_add(1, Ordering::SeqCst);
            }),
            Box::new(move || {
                r.fetch_add(1, Ordering::SeqCst);
            }),
        );

        assert_eq!(ks.ptt_hotkey(), "Ctrl+Space");
        // Default Ctrl+Space
        ks.simulate_physical_key(0x11, true); // Ctrl down
        assert!(!ks.is_ptt_active());
        ks.simulate_physical_key(0x20, true); // Space down -> press!
        assert!(ks.is_ptt_active());
        ks.simulate_physical_key(0x20, true); // Repeat Space -> ignored!
        assert_eq!(presses.load(Ordering::SeqCst), 1);
        ks.simulate_physical_key(0x20, false); // Space up -> release!
        assert!(!ks.is_ptt_active());
        assert_eq!(releases.load(Ordering::SeqCst), 1);
        ks.simulate_physical_key(0x11, false); // Ctrl up

        // Dynamic rebind to Alt+Space
        ks.set_ptt_hotkey("Alt+Space");
        assert_eq!(ks.ptt_hotkey(), "Alt+Space");
        ks.simulate_physical_key(0x11, true);
        ks.simulate_physical_key(0x20, true);
        assert!(!ks.is_ptt_active());
        ks.simulate_physical_key(0x11, false);
        ks.simulate_physical_key(0x20, false);

        ks.simulate_physical_key(0x12, true); // Alt down
        ks.simulate_physical_key(0x20, true); // Space down -> press!
        assert!(ks.is_ptt_active());
        assert_eq!(presses.load(Ordering::SeqCst), 2);
        ks.simulate_physical_key(0x12, false); // Alt up -> release!
        assert!(!ks.is_ptt_active());
        assert_eq!(releases.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn hooks_lost_failsafe_trips_when_agents_active() {
        let ks = KillSwitch::new();
        assert!(!ks.hooks_lost());

        // While idle, marks lost without tripping
        ks.trigger_hooks_lost_failsafe();
        assert!(ks.hooks_lost());
        assert!(!ks.is_tripped());

        // Activating agents while hooks_lost is true immediately trips fail-safe
        ks.set_agents_active(true);
        assert!(ks.is_tripped());
        assert!(ks.trigger_count() >= 1);
    }
}
