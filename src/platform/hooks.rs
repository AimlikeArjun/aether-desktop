//! Hardware-level `<1ms` safety hooks (`WH_KEYBOARD_LL` + `WH_MOUSE_LL`) for Aether v3.0.
//!
//! Guarantees:
//! - Double-`Esc` (`Esc × 2` within `450ms`) trips an atomic kill flag in `<1ms` and fires
//!   registered emergency-stop callbacks.
//! - Physical mouse movement (`>24px`) or physical clicks while `agents_active` is `true`
//!   set the user-yield flag so Aether yields control immediately.
//! - **NEVER swallows or blocks a single input event**: unconditionally calls
//!   `CallNextHookEx(None, n_code, w_param, l_param)` on every keyboard & mouse event.
//! - Ignores Aether-injected events (`LLKHF_INJECTED`, `LLMHF_INJECTED`, and
//!   `dwExtraInfo == AETHER_EXTRA_INFO`).

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
#[cfg(windows)]
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

/// Magic `dwExtraInfo` tag attached to every Win32 `SendInput` event emitted by Aether
/// so the low-level safety hooks instantly recognize and ignore Aether's own synthetic input.
pub const AETHER_EXTRA_INFO: usize = 0xAE74_E801;

/// Maximum interval between two physical `Esc` presses to trip the hardware kill switch.
pub const DOUBLE_ESC_WINDOW_MS: u64 = 450;

/// Physical mouse displacement threshold (in pixels) while agents are active to signal user yield.
pub const PHYSICAL_MOUSE_YIELD_PX: i32 = 24;

type Callback = Box<dyn Fn() + Send + Sync + 'static>;

/// Hardware-level `<1ms` double-Escape kill switch & physical-user-yield monitor.
pub struct KillSwitch {
    tripped: AtomicBool,
    trigger_count: AtomicU64,
    user_yielded: AtomicBool,
    agents_active: AtomicBool,
    last_esc_ms: AtomicU64,
    epoch: Instant,
    mouse_anchor_set: AtomicBool,
    mouse_anchor_x: AtomicI32,
    mouse_anchor_y: AtomicI32,
    on_trip: Mutex<Vec<Callback>>,
    on_yield: Mutex<Vec<Callback>>,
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
}

impl std::fmt::Debug for KillSwitch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KillSwitch")
            .field("tripped", &self.is_tripped())
            .field("trigger_count", &self.trigger_count())
            .field("user_yielded", &self.is_user_yielded())
            .field("agents_active", &self.agents_active())
            .field("running", &self.running.load(Ordering::Acquire))
            .finish()
    }
}

impl KillSwitch {
    /// Construct a new `KillSwitch` wrapped in an `Arc`.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            tripped: AtomicBool::new(false),
            trigger_count: AtomicU64::new(0),
            user_yielded: AtomicBool::new(false),
            agents_active: AtomicBool::new(false),
            last_esc_ms: AtomicU64::new(0),
            epoch: Instant::now(),
            mouse_anchor_set: AtomicBool::new(false),
            mouse_anchor_x: AtomicI32::new(0),
            mouse_anchor_y: AtomicI32::new(0),
            on_trip: Mutex::new(Vec::new()),
            on_yield: Mutex::new(Vec::new()),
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

        #[cfg(windows)]
        {
            win_hooks::start_win32_hooks(self);
        }

        #[cfg(not(windows))]
        {
            tracing::debug!("KillSwitch mock safety hooks active (non-Windows target)");
        }
    }

    /// Convenience alias for [`KillSwitch::start_global_hook`].
    pub fn start(self: &Arc<Self>) {
        self.start_global_hook();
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

    /// Return `true` if the kill switch has been tripped (`Esc × 2` or explicit `trip()`).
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
    /// While `true`, physical user mouse movement (`>24px`) or physical clicks set `user_yielded`.
    pub fn set_agents_active(&self, active: bool) {
        self.agents_active.store(active, Ordering::Release);
        self.mouse_anchor_set.store(false, Ordering::Release);
        if !active {
            self.user_yielded.store(false, Ordering::Release);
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

    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
        LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN,
        WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN,
    };

    use super::{HookSignal, KillSwitch, AETHER_EXTRA_INFO};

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
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                let kb = &*(l_param.0 as *const KBDLLHOOKSTRUCT);
                let is_injected = (kb.flags.0 & LLKHF_INJECTED.0) != 0
                    || kb.dwExtraInfo == AETHER_EXTRA_INFO;
                if !is_injected && kb.vkCode == VK_ESCAPE.0 as u32 {
                    if let Some(ks) = current_kill_switch() {
                        let now_ms = ks.elapsed_ms();
                        if ks.handle_physical_esc_at(now_ms) {
                            dispatch_signal(&ks, HookSignal::Trip);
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
                    }
                }
            })
            .ok();
        {
            let mut guard = ks.notify_thread.lock().unwrap_or_else(|e| e.into_inner());
            *guard = notify_handle;
        }

        let ks_hook = Arc::clone(ks);
        let handle = thread::Builder::new()
            .name("aether-win32-hooks".to_string())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                ks_hook.hook_thread_id.store(tid, Ordering::Release);

                let hinst = GetModuleHandleW(None)
                    .map(|m| HINSTANCE(m.0))
                    .unwrap_or_default();

                let kb_hook: Option<HHOOK> =
                    match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), hinst, 0) {
                        Ok(h) => Some(h),
                        Err(e) => {
                            tracing::warn!("Failed to install WH_KEYBOARD_LL hook: {e}");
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

                if let Some(h) = kb_hook {
                    let _ = UnhookWindowsHookEx(h);
                }
                if let Some(h) = mouse_hook {
                    let _ = UnhookWindowsHookEx(h);
                }
                ks_hook.hook_thread_id.store(0, Ordering::Release);
            });

        match handle {
            Ok(h) => {
                let mut guard = ks.hook_thread.lock().unwrap_or_else(|e| e.into_inner());
                *guard = Some(h);
            }
            Err(e) => {
                tracing::error!("Failed to spawn Win32 hook thread: {e}");
                ks.running.store(false, Ordering::Release);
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
}
