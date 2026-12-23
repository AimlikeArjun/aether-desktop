"""Dedicated-thread Windows 11 low-level safety hooks (``WH_KEYBOARD_LL`` & ``WH_MOUSE_LL``).

Safety guarantees:
- Ignores all synthetic/injected input where ``LLMHF_INJECTED (0x01)`` /
  ``LLKHF_INJECTED (0x10)`` or ``dwExtraInfo == AETHER_EXTRA_INFO (0xAE74E801)``.
- Physical double-``Esc`` within ``esc_window_s`` (<450ms) triggers
  ``on_kill_switch`` in <5ms.
- Physical mouse movement >22px or physical mouse click while agents are active
  triggers ``on_user_override`` in <2ms.
- Physical ``Alt+Space`` or ``Ctrl+Space`` triggers ``on_spotlight_hotkey``.
- Zero blocking inside Win32 hook callbacks (non-blocking ``SimpleQueue`` handoff
  to a lightweight dispatcher thread so Windows never hits ``LowLevelHooksTimeout``).
- ``_kb_cb`` and ``_ms_cb`` unconditionally pass every event to ``CallNextHookEx``
  and NEVER swallow clicks, moves, or ``WM_MOUSEWHEEL`` events.
- Safe no-op with deterministic manual/simulation trigger methods on Linux/macOS.
"""

from __future__ import annotations

import ctypes
import logging
import math
import queue
import sys
import threading
import time
from typing import Any, Callable

from aether.platform.input_driver import AETHER_EXTRA_INFO

logger = logging.getLogger(__name__)

# ---------------------------------------------------------------------------
# Win32 Hook Constants & Bitmasks (winuser.h)
# ---------------------------------------------------------------------------

WH_KEYBOARD_LL: int = 13
WH_MOUSE_LL: int = 14

WM_KEYDOWN: int = 0x0100
WM_KEYUP: int = 0x0101
WM_SYSKEYDOWN: int = 0x0104
WM_SYSKEYUP: int = 0x0105

WM_MOUSEMOVE: int = 0x0200
WM_LBUTTONDOWN: int = 0x0201
WM_RBUTTONDOWN: int = 0x0204
WM_MBUTTONDOWN: int = 0x0207
WM_MOUSEWHEEL: int = 0x020A
WM_MOUSEHWHEEL: int = 0x020E

WM_QUIT: int = 0x0012

VK_ESCAPE: int = 0x1B
VK_SPACE: int = 0x20
VK_CONTROL: int = 0x11
VK_LCONTROL: int = 0xA2
VK_RCONTROL: int = 0xA3
VK_MENU: int = 0x12
VK_LMENU: int = 0xA4
VK_RMENU: int = 0xA5

LLMHF_INJECTED: int = 0x00000001
LLMHF_LOWER_IL_INJECTED: int = 0x00000002

LLKHF_EXTENDED: int = 0x00000001
LLKHF_LOWER_IL_INJECTED: int = 0x00000002
LLKHF_INJECTED: int = 0x00000010
LLKHF_ALTDOWN: int = 0x00000020
LLKHF_UP: int = 0x00000080

ULONG_PTR = ctypes.c_size_t
LRESULT = ctypes.c_ssize_t


class POINT(ctypes.Structure):
    _fields_ = [("x", ctypes.c_int32), ("y", ctypes.c_int32)]


class MSLLHOOKSTRUCT(ctypes.Structure):
    _fields_ = [
        ("pt", POINT),
        ("mouseData", ctypes.c_uint32),
        ("flags", ctypes.c_uint32),
        ("time", ctypes.c_uint32),
        ("dwExtraInfo", ULONG_PTR),
    ]


class KBDLLHOOKSTRUCT(ctypes.Structure):
    _fields_ = [
        ("vkCode", ctypes.c_uint32),
        ("scanCode", ctypes.c_uint32),
        ("flags", ctypes.c_uint32),
        ("time", ctypes.c_uint32),
        ("dwExtraInfo", ULONG_PTR),
    ]


class _MSG(ctypes.Structure):
    _fields_ = [
        ("hwnd", ctypes.c_void_p),
        ("message", ctypes.c_uint32),
        ("wParam", ctypes.c_size_t),
        ("lParam", ctypes.c_ssize_t),
        ("time", ctypes.c_uint32),
        ("pt", POINT),
    ]


class SafetyHookManager:
    """Global low-level Windows keyboard & mouse safety guard.

    Also exported as ``SafetyHooks`` to match ``docs/ARCHITECTURE.md``.
    """

    def __init__(
        self,
        esc_window_s: float = 0.45,
        move_deadzone_px: float = 22.0,
        *,
        on_kill_switch: Callable[[], None] | None = None,
        on_user_override: Callable[[], None] | None = None,
        on_spotlight_hotkey: Callable[[], None] | None = None,
        override_cooldown_s: float = 0.25,
    ) -> None:
        self._esc_window_s = max(0.05, float(esc_window_s))
        self._move_deadzone_px = max(1.0, float(move_deadzone_px))
        self._override_cooldown_s = max(0.0, float(override_cooldown_s))

        self._on_kill_switch = on_kill_switch
        self._on_user_override = on_user_override
        self._on_spotlight_hotkey = on_spotlight_hotkey

        self.kill_event = threading.Event()
        self.override_event = threading.Event()

        self._agents_active = False
        self._running = False
        self._lock = threading.Lock()

        # Hot-path detection state (accessed from hook thread or test simulator)
        self._last_esc_ts: float = 0.0
        self._esc_held: bool = False
        self._ctrl_held: bool = False
        self._alt_held: bool = False
        self._last_phys_pt: tuple[int, int] | None = None
        self._last_override_ts: float = 0.0
        self._last_spotlight_ts: float = 0.0

        # Non-blocking callback dispatch queue + threads
        self._dispatch_queue: queue.SimpleQueue[str | None] = queue.SimpleQueue()
        self._dispatch_thread: threading.Thread | None = None
        self._hook_thread: threading.Thread | None = None
        self._hook_thread_id: int = 0
        self._kb_hook: Any = None
        self._ms_hook: Any = None
        self._kb_proc: Any = None
        self._ms_proc: Any = None
        self._user32: Any = None

    @property
    def is_running(self) -> bool:
        return self._running

    @property
    def agents_active(self) -> bool:
        return self._agents_active

    @property
    def move_deadzone_px(self) -> float:
        return self._move_deadzone_px

    def set_agents_active(self, active: bool) -> None:
        """Toggle physical-mouse override watching (enable only while cursors are running)."""
        flag = bool(active)
        self._agents_active = flag
        # Always reset baseline anchor when toggling so stale coordinates never trigger
        self._last_phys_pt = None
        if flag:
            self.override_event.clear()

    def start(
        self,
        on_kill: Callable[[], None] | None = None,
        on_user_takeover: Callable[[], None] | None = None,
        on_spotlight_hotkey: Callable[[], None] | None = None,
        *,
        on_kill_switch: Callable[[], None] | None = None,
        on_user_override: Callable[[], None] | None = None,
    ) -> None:
        """Start the dedicated Win32 hook pump + callback dispatcher (no-op pump on Linux)."""
        with self._lock:
            if on_kill_switch is not None:
                self._on_kill_switch = on_kill_switch
            elif on_kill is not None:
                self._on_kill_switch = on_kill

            if on_user_override is not None:
                self._on_user_override = on_user_override
            elif on_user_takeover is not None:
                self._on_user_override = on_user_takeover

            if on_spotlight_hotkey is not None:
                self._on_spotlight_hotkey = on_spotlight_hotkey

            if self._running:
                return
            self._running = True
            self.kill_event.clear()
            self.override_event.clear()

        self._dispatch_thread = threading.Thread(
            target=self._dispatch_loop,
            name="AetherSafetyDispatch",
            daemon=True,
        )
        self._dispatch_thread.start()

        if sys.platform == "win32":
            self._hook_thread = threading.Thread(
                target=self._run_win32_hook_pump,
                name="AetherWin32Hooks",
                daemon=True,
            )
            self._hook_thread.start()

    def stop(self) -> None:
        """Unhook both ``WH_KEYBOARD_LL`` and ``WH_MOUSE_LL``, clear ``agents_active``, and stop threads."""
        with self._lock:
            self._agents_active = False
            self._last_phys_pt = None
            if not self._running:
                return
            self._running = False
            tid = self._hook_thread_id
            user32 = self._user32

        if sys.platform == "win32" and tid and user32 is not None:
            try:
                user32.PostThreadMessageW(tid, WM_QUIT, 0, 0)
            except Exception as exc:
                logger.debug("PostThreadMessageW(WM_QUIT) failed: %s", exc)

        self._dispatch_queue.put(None)

        if self._hook_thread is not None and self._hook_thread.is_alive():
            self._hook_thread.join(timeout=1.5)
            # Retry WM_QUIT once in case the message queue finished initializing right after first post
            if self._hook_thread.is_alive() and sys.platform == "win32":
                with self._lock:
                    tid = self._hook_thread_id
                    user32 = self._user32
                if tid and user32 is not None:
                    try:
                        user32.PostThreadMessageW(tid, WM_QUIT, 0, 0)
                    except Exception:
                        pass
                self._hook_thread.join(timeout=1.0)

        # Guarantee both hooks are unhooked even if the pump thread exited abnormally
        if sys.platform == "win32":
            with self._lock:
                kb_hook, self._kb_hook = self._kb_hook, None
                ms_hook, self._ms_hook = self._ms_hook, None
                u32 = self._user32
            if u32 is not None:
                for hhook in (kb_hook, ms_hook):
                    if hhook:
                        try:
                            u32.UnhookWindowsHookEx(hhook)
                        except Exception as exc:
                            logger.debug("Fallback UnhookWindowsHookEx failed: %s", exc)

        if self._dispatch_thread is not None and self._dispatch_thread.is_alive():
            self._dispatch_thread.join(timeout=1.5)

        self._hook_thread = None
        self._dispatch_thread = None
        self._hook_thread_id = 0
        self._kb_proc = None
        self._ms_proc = None
        self._user32 = None

    # ------------------------------------------------------------------
    # Pure event-classification core (shared by Win32 hooks & Linux tests)
    # ------------------------------------------------------------------

    def _enqueue_event(self, kind: str) -> None:
        if kind == "kill":
            self.kill_event.set()
        elif kind == "override":
            self.override_event.set()
        if self._running:
            self._dispatch_queue.put(kind)
        else:
            # Allow direct synchronous invocation when manually triggered in unit tests
            self._invoke_callback(kind)

    def _invoke_callback(self, kind: str) -> None:
        cb: Callable[[], None] | None = None
        if kind == "kill":
            cb = self._on_kill_switch
        elif kind == "override":
            cb = self._on_user_override
        elif kind == "spotlight":
            cb = self._on_spotlight_hotkey

        if cb is not None:
            try:
                cb()
            except Exception as exc:
                logger.warning("Safety hook callback (%s) raised: %s", kind, exc)

    def _dispatch_loop(self) -> None:
        while True:
            item = self._dispatch_queue.get()
            if item is None:
                break
            self._invoke_callback(item)

    def process_key_event(
        self,
        vk_code: int,
        flags: int,
        extra_info: int,
        w_param: int,
        *,
        now: float | None = None,
    ) -> str | None:
        """Evaluate a keyboard event; returns triggered event tag or ``None``."""
        if (flags & LLKHF_INJECTED) or (extra_info == AETHER_EXTRA_INFO):
            return None

        ts = time.perf_counter() if now is None else now
        is_up = bool(flags & LLKHF_UP) or w_param in (WM_KEYUP, WM_SYSKEYUP)
        is_down = (not is_up) and w_param in (WM_KEYDOWN, WM_SYSKEYDOWN)

        # Track modifier state for Spotlight hotkey (Alt+Space / Ctrl+Space)
        if vk_code in (VK_CONTROL, VK_LCONTROL, VK_RCONTROL):
            self._ctrl_held = not is_up
            return None
        if vk_code in (VK_MENU, VK_LMENU, VK_RMENU):
            self._alt_held = not is_up
            return None

        if vk_code == VK_ESCAPE:
            if is_up:
                self._esc_held = False
                return None
            if is_down:
                if self._esc_held:
                    # Ignore OS key-repeat while holding Esc down
                    return None
                self._esc_held = True
                if self._last_esc_ts > 0.0 and (ts - self._last_esc_ts) <= self._esc_window_s:
                    self._last_esc_ts = 0.0
                    self._enqueue_event("kill")
                    return "kill"
                self._last_esc_ts = ts
                return None

        if vk_code == VK_SPACE and is_down:
            alt_active = self._alt_held or bool(flags & LLKHF_ALTDOWN)
            if alt_active or self._ctrl_held:
                if (ts - self._last_spotlight_ts) >= 0.20:
                    self._last_spotlight_ts = ts
                    self._enqueue_event("spotlight")
                    return "spotlight"

        return None

    def process_mouse_event(
        self,
        x: int,
        y: int,
        flags: int,
        extra_info: int,
        w_param: int,
        *,
        now: float | None = None,
    ) -> str | None:
        """Evaluate a mouse event; returns ``'override'`` if human takeover occurred."""
        if not self._agents_active:
            return None
        if (flags & LLMHF_INJECTED) or (extra_info == AETHER_EXTRA_INFO):
            return None

        ts = time.perf_counter() if now is None else now

        if w_param in (WM_LBUTTONDOWN, WM_RBUTTONDOWN, WM_MBUTTONDOWN):
            if (ts - self._last_override_ts) >= self._override_cooldown_s:
                self._last_override_ts = ts
                self._enqueue_event("override")
                return "override"
            return None

        if w_param == WM_MOUSEMOVE:
            pt = (int(x), int(y))
            if self._last_phys_pt is None:
                self._last_phys_pt = pt
                return None
            dist = math.hypot(pt[0] - self._last_phys_pt[0], pt[1] - self._last_phys_pt[1])
            if dist > self._move_deadzone_px:
                self._last_phys_pt = pt
                if (ts - self._last_override_ts) >= self._override_cooldown_s:
                    self._last_override_ts = ts
                    self._enqueue_event("override")
                    return "override"
        return None

    # ------------------------------------------------------------------
    # Manual / Test Simulation Triggers (for Linux CI & unit tests)
    # ------------------------------------------------------------------

    def trigger_kill_switch(self) -> None:
        """Manually fire the emergency kill-switch callback (for tests/UI stop button)."""
        self._enqueue_event("kill")

    def trigger_user_override(self) -> None:
        """Manually fire the physical user-override callback (for tests)."""
        self._enqueue_event("override")

    def trigger_spotlight_hotkey(self) -> None:
        """Manually fire the Spotlight hotkey callback (for tests)."""
        self._enqueue_event("spotlight")

    def simulate_key_event(
        self,
        vk_code: int,
        *,
        is_down: bool = True,
        injected: bool = False,
        extra_info: int = 0,
        alt_down: bool = False,
    ) -> str | None:
        """Simulate a raw ``WH_KEYBOARD_LL`` event for cross-platform testing."""
        flags = 0
        if injected:
            flags |= LLKHF_INJECTED
        if alt_down:
            flags |= LLKHF_ALTDOWN
        if not is_down:
            flags |= LLKHF_UP
        w_param = (WM_SYSKEYDOWN if alt_down else WM_KEYDOWN) if is_down else WM_KEYUP
        return self.process_key_event(vk_code, flags, extra_info, w_param)

    def simulate_mouse_event(
        self,
        x: int,
        y: int,
        *,
        w_param: int = WM_MOUSEMOVE,
        injected: bool = False,
        extra_info: int = 0,
    ) -> str | None:
        """Simulate a raw ``WH_MOUSE_LL`` event for cross-platform testing."""
        flags = LLMHF_INJECTED if injected else 0
        return self.process_mouse_event(x, y, flags, extra_info, w_param)

    # ------------------------------------------------------------------
    # Dedicated Win32 Hook Thread & Message Pump
    # ------------------------------------------------------------------

    def _run_win32_hook_pump(self) -> None:  # pragma: no cover - Windows runtime only
        try:
            user32 = ctypes.WinDLL("user32", use_last_error=True)
            kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

            hook_proc_t = ctypes.WINFUNCTYPE(
                LRESULT, ctypes.c_int, ctypes.c_size_t, ctypes.c_ssize_t
            )

            user32.SetWindowsHookExW.argtypes = [
                ctypes.c_int,
                hook_proc_t,
                ctypes.c_void_p,
                ctypes.c_uint32,
            ]
            user32.SetWindowsHookExW.restype = ctypes.c_void_p

            user32.CallNextHookEx.argtypes = [
                ctypes.c_void_p,
                ctypes.c_int,
                ctypes.c_size_t,
                ctypes.c_ssize_t,
            ]
            user32.CallNextHookEx.restype = LRESULT

            user32.UnhookWindowsHookEx.argtypes = [ctypes.c_void_p]
            user32.UnhookWindowsHookEx.restype = ctypes.c_int

            user32.GetMessageW.argtypes = [
                ctypes.POINTER(_MSG),
                ctypes.c_void_p,
                ctypes.c_uint32,
                ctypes.c_uint32,
            ]
            user32.GetMessageW.restype = ctypes.c_int

            user32.TranslateMessage.argtypes = [ctypes.POINTER(_MSG)]
            user32.TranslateMessage.restype = ctypes.c_int

            user32.DispatchMessageW.argtypes = [ctypes.POINTER(_MSG)]
            user32.DispatchMessageW.restype = LRESULT

            user32.PostThreadMessageW.argtypes = [
                ctypes.c_uint32,
                ctypes.c_uint32,
                ctypes.c_size_t,
                ctypes.c_ssize_t,
            ]
            user32.PostThreadMessageW.restype = ctypes.c_int

            kernel32.GetCurrentThreadId.argtypes = []
            kernel32.GetCurrentThreadId.restype = ctypes.c_uint32

            with self._lock:
                self._user32 = user32
                self._hook_thread_id = int(kernel32.GetCurrentThreadId())

            def _kb_cb(n_code: int, w_param: int, l_param: int) -> int:
                try:
                    if n_code >= 0 and l_param:
                        info = ctypes.cast(l_param, ctypes.POINTER(KBDLLHOOKSTRUCT)).contents
                        self.process_key_event(
                            int(info.vkCode),
                            int(info.flags),
                            int(info.dwExtraInfo),
                            int(w_param),
                        )
                except Exception:
                    pass
                # NEVER swallow any keyboard event — unconditionally chain to next hook
                return int(user32.CallNextHookEx(None, n_code, w_param, l_param))

            def _ms_cb(n_code: int, w_param: int, l_param: int) -> int:
                try:
                    if n_code >= 0 and l_param and self._agents_active:
                        info = ctypes.cast(l_param, ctypes.POINTER(MSLLHOOKSTRUCT)).contents
                        self.process_mouse_event(
                            int(info.pt.x),
                            int(info.pt.y),
                            int(info.flags),
                            int(info.dwExtraInfo),
                            int(w_param),
                        )
                except Exception:
                    pass
                # NEVER swallow any mouse click, move, or WM_MOUSEWHEEL event!
                return int(user32.CallNextHookEx(None, n_code, w_param, l_param))

            # Store strong references on self so ctypes closures are never GC'd
            self._kb_proc = hook_proc_t(_kb_cb)
            self._ms_proc = hook_proc_t(_ms_cb)

            kb_hook = user32.SetWindowsHookExW(WH_KEYBOARD_LL, self._kb_proc, None, 0)
            ms_hook = user32.SetWindowsHookExW(WH_MOUSE_LL, self._ms_proc, None, 0)
            with self._lock:
                self._kb_hook = kb_hook
                self._ms_hook = ms_hook
                still_running = self._running

            if not kb_hook or not ms_hook:
                logger.warning(
                    "SetWindowsHookExW returned kb=%s ms=%s (err=%d)",
                    kb_hook,
                    ms_hook,
                    ctypes.get_last_error(),
                )

            msg = _MSG()
            try:
                if still_running:
                    while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
                        user32.TranslateMessage(ctypes.byref(msg))
                        user32.DispatchMessageW(ctypes.byref(msg))
            finally:
                with self._lock:
                    kh, self._kb_hook = self._kb_hook, None
                    mh, self._ms_hook = self._ms_hook, None
                if kh:
                    user32.UnhookWindowsHookEx(kh)
                if mh:
                    user32.UnhookWindowsHookEx(mh)
        except Exception as exc:
            logger.warning("Win32 safety hook pump terminated with error: %s", exc)


# Alias matching docs/ARCHITECTURE.md
SafetyHooks = SafetyHookManager

__all__ = [
    "KBDLLHOOKSTRUCT",
    "LLKHF_ALTDOWN",
    "LLKHF_EXTENDED",
    "LLKHF_INJECTED",
    "LLKHF_LOWER_IL_INJECTED",
    "LLKHF_UP",
    "LLMHF_INJECTED",
    "LLMHF_LOWER_IL_INJECTED",
    "LRESULT",
    "MSLLHOOKSTRUCT",
    "POINT",
    "ULONG_PTR",
    "VK_CONTROL",
    "VK_ESCAPE",
    "VK_LCONTROL",
    "VK_LMENU",
    "VK_MENU",
    "VK_RCONTROL",
    "VK_RMENU",
    "VK_SPACE",
    "WH_KEYBOARD_LL",
    "WH_MOUSE_LL",
    "WM_KEYDOWN",
    "WM_KEYUP",
    "WM_LBUTTONDOWN",
    "WM_MBUTTONDOWN",
    "WM_MOUSEHWHEEL",
    "WM_MOUSEMOVE",
    "WM_MOUSEWHEEL",
    "WM_QUIT",
    "WM_RBUTTONDOWN",
    "WM_SYSKEYDOWN",
    "WM_SYSKEYUP",
    "SafetyHookManager",
    "SafetyHooks",
]
