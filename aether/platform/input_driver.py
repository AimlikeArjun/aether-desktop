"""Exact 40-byte x64 Win32 ``SendInput`` driver, ``InputEngine``, and ``InputArbiter``.

Uses fixed-width ctypes fields (``c_int32``, ``c_uint32``, ``c_uint16``,
``c_size_t``) so ``ctypes.sizeof(INPUT) == 40`` on BOTH 64-bit Windows 11 and
64-bit Linux CI, with zero truncation bugs and 100% synthetic-event tagging via
``AETHER_EXTRA_INFO = 0xAE74E801``.
"""

from __future__ import annotations

import asyncio
from collections import deque
from contextlib import asynccontextmanager
import ctypes
import heapq
import logging
import math
import sys
import threading
import time
from typing import Any, AsyncIterator, Callable

from aether.models import ActionPace, AtomicAction, ScreenFrame
from aether.platform.dpi import get_virtual_screen_rect

logger = logging.getLogger(__name__)

# ---------------------------------------------------------------------------
# Win32 SendInput Constants & Magic Extra Info Tag
# ---------------------------------------------------------------------------

AETHER_EXTRA_INFO: int = 0xAE74E801

INPUT_MOUSE: int = 0
INPUT_KEYBOARD: int = 1
INPUT_HARDWARE: int = 2

MOUSEEVENTF_MOVE: int = 0x0001
MOUSEEVENTF_LEFTDOWN: int = 0x0002
MOUSEEVENTF_LEFTUP: int = 0x0004
MOUSEEVENTF_RIGHTDOWN: int = 0x0008
MOUSEEVENTF_RIGHTUP: int = 0x0010
MOUSEEVENTF_MIDDLEDOWN: int = 0x0020
MOUSEEVENTF_MIDDLEUP: int = 0x0040
MOUSEEVENTF_WHEEL: int = 0x0800
MOUSEEVENTF_HWHEEL: int = 0x1000
MOUSEEVENTF_VIRTUALDESK: int = 0x4000
MOUSEEVENTF_ABSOLUTE: int = 0x8000

KEYEVENTF_EXTENDEDKEY: int = 0x0001
KEYEVENTF_KEYUP: int = 0x0002
KEYEVENTF_UNICODE: int = 0x0004
KEYEVENTF_SCANCODE: int = 0x0008

WHEEL_DELTA: int = 120


# ---------------------------------------------------------------------------
# Exact x64 Win32 SendInput ctypes Structures (40 bytes on 64-bit, 28 on 32-bit)
# ---------------------------------------------------------------------------

ULONG_PTR = ctypes.c_size_t


class _POINT(ctypes.Structure):
    _fields_ = [("x", ctypes.c_int32), ("y", ctypes.c_int32)]


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [
        ("dx", ctypes.c_int32),
        ("dy", ctypes.c_int32),
        ("mouseData", ctypes.c_uint32),
        ("dwFlags", ctypes.c_uint32),
        ("time", ctypes.c_uint32),
        ("dwExtraInfo", ULONG_PTR),
    ]


class KEYBDINPUT(ctypes.Structure):
    _fields_ = [
        ("wVk", ctypes.c_uint16),
        ("wScan", ctypes.c_uint16),
        ("dwFlags", ctypes.c_uint32),
        ("time", ctypes.c_uint32),
        ("dwExtraInfo", ULONG_PTR),
    ]


class HARDWAREINPUT(ctypes.Structure):
    _fields_ = [
        ("uMsg", ctypes.c_uint32),
        ("wParamL", ctypes.c_uint16),
        ("wParamH", ctypes.c_uint16),
    ]


class _INPUT_UNION(ctypes.Union):
    _fields_ = [
        ("mi", MOUSEINPUT),
        ("ki", KEYBDINPUT),
        ("hi", HARDWAREINPUT),
    ]


class INPUT(ctypes.Structure):
    _anonymous_ = ("u",)
    _fields_ = [
        ("type", ctypes.c_uint32),
        ("u", _INPUT_UNION),
    ]


EXPECTED_INPUT_SIZE: int = 40 if ctypes.sizeof(ctypes.c_void_p) == 8 else 28
if ctypes.sizeof(INPUT) != EXPECTED_INPUT_SIZE:  # pragma: no cover
    raise RuntimeError(
        f"Unexpected INPUT struct size: {ctypes.sizeof(INPUT)} (expected {EXPECTED_INPUT_SIZE})"
    )


# ---------------------------------------------------------------------------
# Full Windows Virtual-Key Map
# ---------------------------------------------------------------------------

VK_MAP: dict[str, int] = {
    # Modifiers
    "shift": 0x10,
    "lshift": 0xA0,
    "rshift": 0xA1,
    "ctrl": 0x11,
    "control": 0x11,
    "lctrl": 0xA2,
    "rctrl": 0xA3,
    "alt": 0x12,
    "menu": 0x12,
    "lalt": 0xA4,
    "ralt": 0xA5,
    "win": 0x5B,
    "lwin": 0x5B,
    "super": 0x5B,
    "meta": 0x5B,
    "cmd": 0x5B,
    "windows": 0x5B,
    "rwin": 0x5C,
    # Control & navigation
    "backspace": 0x08,
    "bs": 0x08,
    "tab": 0x09,
    "enter": 0x0D,
    "return": 0x0D,
    "pause": 0x13,
    "capslock": 0x14,
    "caps": 0x14,
    "esc": 0x1B,
    "escape": 0x1B,
    "space": 0x20,
    "spacebar": 0x20,
    " ": 0x20,
    "pageup": 0x21,
    "pgup": 0x21,
    "pagedown": 0x22,
    "pgdn": 0x22,
    "end": 0x23,
    "home": 0x24,
    "left": 0x25,
    "up": 0x26,
    "right": 0x27,
    "down": 0x28,
    "printscreen": 0x2C,
    "prtsc": 0x2C,
    "insert": 0x2D,
    "ins": 0x2D,
    "delete": 0x2E,
    "del": 0x2E,
    "apps": 0x5D,
    "context": 0x5D,
    "numlock": 0x90,
    "scrolllock": 0x91,
    # Numpad
    "num0": 0x60,
    "num1": 0x61,
    "num2": 0x62,
    "num3": 0x63,
    "num4": 0x64,
    "num5": 0x65,
    "num6": 0x66,
    "num7": 0x67,
    "num8": 0x68,
    "num9": 0x69,
    "multiply": 0x6A,
    "add": 0x6B,
    "subtract": 0x6D,
    "decimal": 0x6E,
    "divide": 0x6F,
    # OEM punctuation
    ";": 0xBA,
    "semicolon": 0xBA,
    "=": 0xBB,
    "equal": 0xBB,
    "plus": 0xBB,
    ",": 0xBC,
    "comma": 0xBC,
    "-": 0xBD,
    "minus": 0xBD,
    ".": 0xBE,
    "period": 0xBE,
    "/": 0xBF,
    "slash": 0xBF,
    "`": 0xC0,
    "grave": 0xC0,
    "tilde": 0xC0,
    "[": 0xDB,
    "lbracket": 0xDB,
    "\\": 0xDC,
    "backslash": 0xDC,
    "]": 0xDD,
    "rbracket": 0xDD,
    "'": 0xDE,
    "quote": 0xDE,
    # Media keys
    "volume_mute": 0xAD,
    "volume_down": 0xAE,
    "volume_up": 0xAF,
    "media_next": 0xB0,
    "media_prev": 0xB1,
    "media_stop": 0xB2,
    "media_play_pause": 0xB3,
}

# Digits 0-9, letters a-z, and function keys f1-f24
for _d in range(10):
    VK_MAP[str(_d)] = 0x30 + _d
for _c in range(26):
    VK_MAP[chr(ord("a") + _c)] = 0x41 + _c
for _f in range(1, 25):
    VK_MAP[f"f{_f}"] = 0x6F + _f

EXTENDED_VKS: frozenset[int] = frozenset(
    {
        0x21,  # PageUp
        0x22,  # PageDown
        0x23,  # End
        0x24,  # Home
        0x25,  # Left
        0x26,  # Up
        0x27,  # Right
        0x28,  # Down
        0x2C,  # PrintScreen
        0x2D,  # Insert
        0x2E,  # Delete
        0x5B,  # LWin
        0x5C,  # RWin
        0x5D,  # Apps
        0x6F,  # Numpad Divide
        0x90,  # NumLock
        0xA3,  # RControl
        0xA5,  # RAlt
    }
)

MODIFIER_VKS: tuple[int, ...] = (
    0x10,  # VK_SHIFT
    0xA0,  # VK_LSHIFT
    0xA1,  # VK_RSHIFT
    0x11,  # VK_CONTROL
    0xA2,  # VK_LCONTROL
    0xA3,  # VK_RCONTROL
    0x12,  # VK_MENU (Alt)
    0xA4,  # VK_LMENU
    0xA5,  # VK_RMENU
    0x5B,  # VK_LWIN
    0x5C,  # VK_RWIN
)


def resolve_vk(key: str) -> int | None:
    """Resolve a human key name (e.g., ``'win'``, ``'ctrl'``, ``'f5'``, ``'a'``) to a VK code."""
    cleaned = (key or "").strip().lower()
    if not cleaned:
        return None
    if cleaned in VK_MAP:
        return VK_MAP[cleaned]
    # Support "key_a" or "vk_escape" style aliases
    stripped = cleaned.replace("vk_", "").replace("key_", "").replace("-", "").replace("_", "")
    return VK_MAP.get(stripped)


# ---------------------------------------------------------------------------
# Lazy Win32 user32 binding
# ---------------------------------------------------------------------------

_user32: Any = None


def _get_user32() -> Any:
    global _user32
    if _user32 is None:
        lib = ctypes.WinDLL("user32", use_last_error=True)
        lib.SendInput.argtypes = [ctypes.c_uint32, ctypes.POINTER(INPUT), ctypes.c_int]
        lib.SendInput.restype = ctypes.c_uint32
        lib.GetCursorPos.argtypes = [ctypes.POINTER(_POINT)]
        lib.GetCursorPos.restype = ctypes.c_int
        _user32 = lib
    return _user32


def _to_virtual_abs(px: int, py: int) -> tuple[int, int]:
    """Convert physical desktop pixels ``(px, py)`` to ``[0, 65535]`` virtual-desktop space."""
    vx, vy, vw, vh = get_virtual_screen_rect()
    dx = max(0, min(65535, int(round((px - vx) * 65535.0 / max(vw - 1, 1)))))
    dy = max(0, min(65535, int(round((py - vy) * 65535.0 / max(vh - 1, 1)))))
    return dx, dy


def _pace_move_duration_ms(pace: ActionPace, distance_px: float) -> int:
    """Return snappy Skydive-grade move durations (ms) per ActionPace."""
    if pace == ActionPace.TURBO:
        return 0  # Instant jump (single SendInput call)
    if pace == ActionPace.DELIBERATE:
        return 90
    # ActionPace.SMOOTH -> crisp 30ms 3-step glide
    return 30


def _pace_click_hold_ms(pace: ActionPace) -> int:
    if pace == ActionPace.TURBO:
        return 8
    if pace == ActionPace.DELIBERATE:
        return 20
    return 12


def _pace_hotkey_hold_ms(pace: ActionPace) -> int:
    if pace == ActionPace.TURBO:
        return 10
    if pace == ActionPace.DELIBERATE:
        return 28
    return 18


def _pace_char_delay_s(pace: ActionPace) -> float:
    if pace == ActionPace.TURBO:
        return 0.0
    if pace == ActionPace.DELIBERATE:
        return 0.008
    return 0.002


def _pace_type_chunk_size(pace: ActionPace) -> int:
    """Number of characters batched per SendInput syscall (0 = entire string at once)."""
    if pace == ActionPace.TURBO:
        return 0
    if pace == ActionPace.DELIBERATE:
        return 4
    return 8


def _build_text_events(text: str) -> list[INPUT]:
    """Encode Unicode text into a flat Win32 SendInput array (UTF-16LE + Enter/Tab)."""
    events: list[INPUT] = []
    for ch in text:
        if ch == "\r":
            continue
        if ch == "\n":
            vk = VK_MAP["enter"]
            events.append(
                INPUT(type=INPUT_KEYBOARD, ki=KEYBDINPUT(vk, 0, 0, 0, AETHER_EXTRA_INFO))
            )
            events.append(
                INPUT(
                    type=INPUT_KEYBOARD,
                    ki=KEYBDINPUT(vk, 0, KEYEVENTF_KEYUP, 0, AETHER_EXTRA_INFO),
                )
            )
            continue
        if ch == "\t":
            vk = VK_MAP["tab"]
            events.append(
                INPUT(type=INPUT_KEYBOARD, ki=KEYBDINPUT(vk, 0, 0, 0, AETHER_EXTRA_INFO))
            )
            events.append(
                INPUT(
                    type=INPUT_KEYBOARD,
                    ki=KEYBDINPUT(vk, 0, KEYEVENTF_KEYUP, 0, AETHER_EXTRA_INFO),
                )
            )
            continue
        raw = ch.encode("utf-16-le")
        for i in range(0, len(raw), 2):
            code_unit = int.from_bytes(raw[i : i + 2], "little")
            events.append(
                INPUT(
                    type=INPUT_KEYBOARD,
                    ki=KEYBDINPUT(0, code_unit, KEYEVENTF_UNICODE, 0, AETHER_EXTRA_INFO),
                )
            )
            events.append(
                INPUT(
                    type=INPUT_KEYBOARD,
                    ki=KEYBDINPUT(
                        0,
                        code_unit,
                        KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                        0,
                        AETHER_EXTRA_INFO,
                    ),
                )
            )
    return events


# ---------------------------------------------------------------------------
# Low-level SendInput Engine
# ---------------------------------------------------------------------------


class InputEngine:
    """Exact 40-byte x64 ctypes ``SendInput`` executor with ``dwExtraInfo`` tagging.

    Degrades gracefully to an instrumented dry-run/mock executor on non-Windows
    platforms so tests can verify coordinates, key sequences, and arbiter pacing.
    """

    def __init__(
        self,
        *,
        dry_run: bool | None = None,
        cursor_move_callback: Callable[[int, int], None] | None = None,
    ) -> None:
        self._dry_run = (sys.platform != "win32") if dry_run is None else bool(dry_run)
        self._cursor_move_callback = cursor_move_callback
        self._lock = threading.Lock()
        self._mock_pos: tuple[int, int] = (960, 540)
        self.action_log: deque[dict[str, Any]] = deque(maxlen=256)

    @property
    def is_dry_run(self) -> bool:
        return self._dry_run

    def set_cursor_move_callback(self, callback: Callable[[int, int], None] | None) -> None:
        self._cursor_move_callback = callback

    def _emit_cursor_pos(
        self,
        px: int,
        py: int,
        on_step: Callable[[int, int], None] | None = None,
    ) -> None:
        cb = on_step or self._cursor_move_callback
        if cb is not None:
            try:
                cb(int(px), int(py))
            except Exception:
                pass

    def _send_inputs(self, events: list[INPUT]) -> bool:
        if not events:
            return True
        if self._dry_run:
            return True
        user32 = _get_user32()
        arr = (INPUT * len(events))(*events)
        sent = int(user32.SendInput(len(events), arr, ctypes.sizeof(INPUT)))
        if sent != len(events):
            logger.warning(
                "SendInput sent %d/%d events (target window may be elevated/UIPI-blocked).",
                sent,
                len(events),
            )
            return False
        return True

    def get_cursor_pos(self) -> tuple[int, int]:
        """Return current physical pointer coordinates ``(px, py)``."""
        if self._dry_run:
            return self._mock_pos
        try:
            user32 = _get_user32()
            pt = _POINT()
            if user32.GetCursorPos(ctypes.byref(pt)):
                return (int(pt.x), int(pt.y))
        except Exception:
            pass
        return self._mock_pos

    def move_to(self, px: int, py: int) -> bool:
        """Immediately move the hardware pointer to physical ``(px, py)``."""
        ipx, ipy = int(px), int(py)
        dx, dy = _to_virtual_abs(ipx, ipy)
        flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK
        ev = INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dx, dy, 0, flags, 0, AETHER_EXTRA_INFO))
        with self._lock:
            ok = self._send_inputs([ev])
            self._mock_pos = (ipx, ipy)
            self.action_log.append({"op": "move_to", "x": ipx, "y": ipy, "ok": ok})
        self._emit_cursor_pos(ipx, ipy)
        return ok

    def smooth_move_to(
        self,
        px: int,
        py: int,
        *,
        duration_ms: int = 30,
        on_step: Callable[[int, int], None] | None = None,
        abort_check: Callable[[], bool] | None = None,
    ) -> bool:
        """Move pointer to ``(px, py)`` (instant jump at 0ms, crisp 3-step glide at 30ms)."""
        tx, ty = int(px), int(py)
        sx, sy = self.get_cursor_pos()
        dist = math.hypot(tx - sx, ty - sy)
        if duration_ms <= 0 or dist < 3.0:
            if abort_check and abort_check():
                return False
            ok = self.move_to(tx, ty)
            if on_step is not None:
                self._emit_cursor_pos(tx, ty, on_step=on_step)
            return ok

        steps = 3 if duration_ms <= 40 else max(3, min(12, int(round(duration_ms / 15.0))))
        step_sleep = (duration_ms / 1000.0) / steps
        for i in range(1, steps + 1):
            if abort_check and abort_check():
                return False
            u = i / float(steps)
            # Quintic smootherstep
            s = u * u * u * (u * (6.0 * u - 15.0) + 10.0)
            cx = int(round(sx + (tx - sx) * s))
            cy = int(round(sy + (ty - sy) * s))
            dx, dy = _to_virtual_abs(cx, cy)
            flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK
            ev = INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dx, dy, 0, flags, 0, AETHER_EXTRA_INFO))
            with self._lock:
                ok = self._send_inputs([ev])
                self._mock_pos = (cx, cy)
            if not ok:
                return False
            self._emit_cursor_pos(cx, cy, on_step=on_step)
            if i < steps:
                time.sleep(step_sleep)
        with self._lock:
            self.action_log.append(
                {"op": "smooth_move_to", "x": tx, "y": ty, "steps": steps, "ok": True}
            )
        return True

    def click(
        self,
        px: int,
        py: int,
        button: str = "left",
        clicks: int = 1,
        *,
        pace: ActionPace = ActionPace.SMOOTH,
        hold_ms: int | None = None,
        abort_check: Callable[[], bool] | None = None,
    ) -> bool:
        """Click at physical ``(px, py)`` with ``left``, ``right``, or ``middle`` button.

        Uses crisp hold durations (``8ms`` in ``TURBO``, ``12ms`` in ``SMOOTH``)
        and always releases the mouse button in a ``finally`` block.
        """
        if abort_check and abort_check():
            return False

        ipx, ipy = int(px), int(py)
        btn = (button or "left").lower()
        if btn == "right":
            down_flag, up_flag = MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP
        elif btn == "middle":
            down_flag, up_flag = MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP
        else:
            down_flag, up_flag = MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP

        dx, dy = _to_virtual_abs(ipx, ipy)
        move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK
        count = max(1, int(clicks))
        resolved_hold_ms = _pace_click_hold_ms(pace) if hold_ms is None else max(0, int(hold_ms))
        hold_s = resolved_hold_ms / 1000.0

        ok = True
        for click_idx in range(count):
            if abort_check and abort_check():
                return False
            down_events: list[INPUT] = []
            if click_idx == 0:
                down_events.append(
                    INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dx, dy, 0, move_flags, 0, AETHER_EXTRA_INFO))
                )
            down_events.append(
                INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dx, dy, 0, down_flag, 0, AETHER_EXTRA_INFO))
            )
            up_ev = INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dx, dy, 0, up_flag, 0, AETHER_EXTRA_INFO))

            if resolved_hold_ms <= 0:
                with self._lock:
                    ok = self._send_inputs(down_events + [up_ev]) and ok
                    self._mock_pos = (ipx, ipy)
            else:
                with self._lock:
                    sent_down = self._send_inputs(down_events)
                    self._mock_pos = (ipx, ipy)
                if not sent_down:
                    ok = False
                    break
                try:
                    if not self._dry_run:
                        time.sleep(hold_s)
                finally:
                    with self._lock:
                        ok = self._send_inputs([up_ev]) and ok

            if click_idx + 1 < count and not self._dry_run:
                time.sleep(min(0.025, max(0.008, hold_s)))

        with self._lock:
            self.action_log.append(
                {
                    "op": "click",
                    "x": ipx,
                    "y": ipy,
                    "button": btn,
                    "clicks": count,
                    "hold_ms": resolved_hold_ms,
                    "ok": ok,
                }
            )
        self._emit_cursor_pos(ipx, ipy)
        return ok

    def drag(
        self,
        x1: int,
        y1: int,
        x2: int,
        y2: int,
        duration_ms: int = 100,
        *,
        on_step: Callable[[int, int], None] | None = None,
        abort_check: Callable[[], bool] | None = None,
    ) -> bool:
        """Press left button at ``(x1, y1)``, smoothly drag to ``(x2, y2)``, and release."""
        if abort_check and abort_check():
            return False

        ix1, iy1, ix2, iy2 = int(x1), int(y1), int(x2), int(y2)
        dx1, dy1 = _to_virtual_abs(ix1, iy1)
        move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK

        start_events = [
            INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dx1, dy1, 0, move_flags, 0, AETHER_EXTRA_INFO)),
            INPUT(
                type=INPUT_MOUSE,
                mi=MOUSEINPUT(dx1, dy1, 0, MOUSEEVENTF_LEFTDOWN, 0, AETHER_EXTRA_INFO),
            ),
        ]
        with self._lock:
            if not self._send_inputs(start_events):
                return False
            self._mock_pos = (ix1, iy1)
        self._emit_cursor_pos(ix1, iy1, on_step=on_step)

        eff_ms = max(30, int(duration_ms))
        steps = max(3, min(16, int(round(eff_ms / 15.0))))
        step_sleep = max(0.002, (eff_ms / 1000.0) / steps)
        aborted = False
        cur_x, cur_y = ix1, iy1
        try:
            for i in range(1, steps + 1):
                if abort_check and abort_check():
                    aborted = True
                    break
                u = i / float(steps)
                s = u * u * u * (u * (6.0 * u - 15.0) + 10.0)
                cur_x = int(round(ix1 + (ix2 - ix1) * s))
                cur_y = int(round(iy1 + (iy2 - iy1) * s))
                dx, dy = _to_virtual_abs(cur_x, cur_y)
                ev = INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dx, dy, 0, move_flags, 0, AETHER_EXTRA_INFO))
                with self._lock:
                    self._send_inputs([ev])
                    self._mock_pos = (cur_x, cur_y)
                self._emit_cursor_pos(cur_x, cur_y, on_step=on_step)
                if i < steps:
                    time.sleep(step_sleep)
        finally:
            dx_end, dy_end = _to_virtual_abs(cur_x, cur_y)
            up_ev = INPUT(
                type=INPUT_MOUSE,
                mi=MOUSEINPUT(dx_end, dy_end, 0, MOUSEEVENTF_LEFTUP, 0, AETHER_EXTRA_INFO),
            )
            with self._lock:
                ok_up = self._send_inputs([up_ev])
                self.action_log.append(
                    {
                        "op": "drag",
                        "x1": ix1,
                        "y1": iy1,
                        "x2": ix2,
                        "y2": iy2,
                        "aborted": aborted,
                        "ok": (not aborted) and ok_up,
                    }
                )
        return (not aborted) and ok_up

    def type_text(
        self,
        text: str,
        pace: ActionPace = ActionPace.SMOOTH,
        *,
        abort_check: Callable[[], bool] | None = None,
    ) -> bool:
        """Inject layout-independent Unicode text via batched UTF-16LE ``SendInput`` arrays.

        - ``TURBO``: 0ms single ``SendInput`` syscall for the entire string.
        - ``SMOOTH``: fast batched chunks (up to 8 chars/syscall, 2ms between chunks).
        - ``DELIBERATE``: compact 4-char chunks with 8ms between chunks.
        """
        if not text:
            return True
        if abort_check and abort_check():
            return False

        chunk_size = _pace_type_chunk_size(pace)
        chunk_delay = _pace_char_delay_s(pace)

        if chunk_size <= 0 or chunk_delay <= 0.0 or len(text) <= chunk_size:
            events = _build_text_events(text)
            with self._lock:
                ok = self._send_inputs(events)
                self.action_log.append(
                    {"op": "type_text", "length": len(text), "batched": True, "ok": ok}
                )
            return ok

        # Fast batched chunks with abort checks between chunks
        total_len = len(text)
        for offset in range(0, total_len, chunk_size):
            if abort_check and abort_check():
                return False
            chunk = text[offset : offset + chunk_size]
            events = _build_text_events(chunk)
            with self._lock:
                if not self._send_inputs(events):
                    return False
            if offset + chunk_size < total_len:
                time.sleep(chunk_delay)

        with self._lock:
            self.action_log.append(
                {"op": "type_text", "length": total_len, "batched": True, "ok": True}
            )
        return True

    def press_key(
        self,
        key: str,
        *,
        pace: ActionPace = ActionPace.SMOOTH,
        hold_ms: int | None = None,
    ) -> bool:
        """Press and release a single named virtual key."""
        vk = resolve_vk(key)
        if vk is None:
            # Fallback to Unicode typing for a single printable character
            if len(key) == 1:
                return self.type_text(key, pace=ActionPace.TURBO)
            logger.warning("Unknown key name for press_key: %r", key)
            return False

        ext = KEYEVENTF_EXTENDEDKEY if vk in EXTENDED_VKS else 0
        down_ev = INPUT(type=INPUT_KEYBOARD, ki=KEYBDINPUT(vk, 0, ext, 0, AETHER_EXTRA_INFO))
        up_ev = INPUT(
            type=INPUT_KEYBOARD,
            ki=KEYBDINPUT(vk, 0, ext | KEYEVENTF_KEYUP, 0, AETHER_EXTRA_INFO),
        )
        resolved_hold_ms = 0 if hold_ms is None else max(0, int(hold_ms))
        if resolved_hold_ms <= 0:
            with self._lock:
                ok = self._send_inputs([down_ev, up_ev])
                self.action_log.append({"op": "press_key", "key": key, "vk": vk, "ok": ok})
            return ok

        with self._lock:
            ok_down = self._send_inputs([down_ev])
        if not ok_down:
            return False
        try:
            if not self._dry_run:
                time.sleep(resolved_hold_ms / 1000.0)
        finally:
            with self._lock:
                ok_up = self._send_inputs([up_ev])
                self.action_log.append({"op": "press_key", "key": key, "vk": vk, "ok": ok_up})
        return ok_up

    def hotkey(
        self,
        keys: list[str],
        *,
        pace: ActionPace = ActionPace.SMOOTH,
        hold_ms: int | None = None,
        abort_check: Callable[[], bool] | None = None,
    ) -> bool:
        """Press a chord (e.g. ``['ctrl', 'shift', 's']``) and release in reverse order.

        Uses crisp press/release hold (``10ms`` in ``TURBO``, ``18ms`` in ``SMOOTH``)
        and unconditionally releases keys in ``finally`` so modifiers never stick.
        """
        if abort_check and abort_check():
            return False

        vks: list[int] = []
        for k in keys:
            vk = resolve_vk(k)
            if vk is None:
                logger.warning("Unknown key in hotkey %r: %r", keys, k)
                return False
            vks.append(vk)
        if not vks:
            return True

        down_events = [
            INPUT(
                type=INPUT_KEYBOARD,
                ki=KEYBDINPUT(
                    vk,
                    0,
                    KEYEVENTF_EXTENDEDKEY if vk in EXTENDED_VKS else 0,
                    0,
                    AETHER_EXTRA_INFO,
                ),
            )
            for vk in vks
        ]
        up_events = [
            INPUT(
                type=INPUT_KEYBOARD,
                ki=KEYBDINPUT(
                    vk,
                    0,
                    (KEYEVENTF_EXTENDEDKEY if vk in EXTENDED_VKS else 0) | KEYEVENTF_KEYUP,
                    0,
                    AETHER_EXTRA_INFO,
                ),
            )
            for vk in reversed(vks)
        ]

        resolved_hold_ms = _pace_hotkey_hold_ms(pace) if hold_ms is None else max(0, int(hold_ms))
        hold_s = resolved_hold_ms / 1000.0

        with self._lock:
            ok_down = self._send_inputs(down_events)
        if not ok_down:
            with self._lock:
                self._send_inputs(up_events)
                self.action_log.append(
                    {"op": "hotkey", "keys": list(keys), "hold_ms": resolved_hold_ms, "ok": False}
                )
            return False

        ok_up = False
        try:
            if hold_s > 0 and not self._dry_run:
                time.sleep(hold_s)
        finally:
            with self._lock:
                ok_up = self._send_inputs(up_events)
                self.action_log.append(
                    {
                        "op": "hotkey",
                        "keys": list(keys),
                        "hold_ms": resolved_hold_ms,
                        "ok": ok_down and ok_up,
                    }
                )
            if abort_check and abort_check():
                self.release_all_modifiers()
        return ok_down and ok_up

    def scroll(self, px: int, py: int, delta: int) -> bool:
        """Move pointer to ``(px, py)`` and emit vertical wheel scroll (positive = up)."""
        ipx, ipy = int(px), int(py)
        dx, dy = _to_virtual_abs(ipx, ipy)
        move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK
        wheel_data = int(delta)
        # If callers pass small notch counts (e.g., -3 or +5), scale to WHEEL_DELTA=120
        if 0 < abs(wheel_data) < 20:
            wheel_data *= WHEEL_DELTA
        mouse_data = wheel_data & 0xFFFFFFFF

        events = [
            INPUT(type=INPUT_MOUSE, mi=MOUSEINPUT(dx, dy, 0, move_flags, 0, AETHER_EXTRA_INFO)),
            INPUT(
                type=INPUT_MOUSE,
                mi=MOUSEINPUT(dx, dy, mouse_data, MOUSEEVENTF_WHEEL, 0, AETHER_EXTRA_INFO),
            ),
        ]
        with self._lock:
            ok = self._send_inputs(events)
            self._mock_pos = (ipx, ipy)
            self.action_log.append(
                {"op": "scroll", "x": ipx, "y": ipy, "delta": wheel_data, "ok": ok}
            )
        self._emit_cursor_pos(ipx, ipy)
        return ok

    def release_all_modifiers(self) -> None:
        """Emit synthetic KEYUP for all modifier keys (ctrl, alt, shift, win) so nothing sticks."""
        events = [
            INPUT(
                type=INPUT_KEYBOARD,
                ki=KEYBDINPUT(
                    vk,
                    0,
                    (KEYEVENTF_EXTENDEDKEY if vk in EXTENDED_VKS else 0) | KEYEVENTF_KEYUP,
                    0,
                    AETHER_EXTRA_INFO,
                ),
            )
            for vk in MODIFIER_VKS
        ]
        with self._lock:
            self._send_inputs(events)
            self.action_log.append({"op": "release_all_modifiers", "ok": True})

    def execute_action(
        self,
        action: AtomicAction,
        frame: ScreenFrame,
        pace: ActionPace = ActionPace.SMOOTH,
        *,
        on_cursor_pos: Callable[[int, int], None] | None = None,
        abort_check: Callable[[], bool] | None = None,
    ) -> bool:
        """Execute a single ``AtomicAction`` against ``frame`` coordinates.

        Checks ``abort_check`` before and after every step and immediately
        releases all held modifier keys on abort/pause.
        """

        def _should_stop() -> bool:
            return bool(abort_check and abort_check())

        if _should_stop():
            self.release_all_modifiers()
            return False

        kind = action.action

        def _target_px() -> tuple[int, int]:
            if action.x is not None and action.y is not None:
                return frame.denormalize(action.x, action.y)
            return self.get_cursor_pos()

        ok = True
        if kind in ("move", "click", "double_click", "right_click"):
            tx, ty = _target_px()
            sx, sy = self.get_cursor_pos()
            dur = (
                int(action.duration_ms)
                if action.duration_ms is not None
                else _pace_move_duration_ms(pace, math.hypot(tx - sx, ty - sy))
            )
            if not self.smooth_move_to(
                tx, ty, duration_ms=dur, on_step=on_cursor_pos, abort_check=abort_check
            ):
                if _should_stop():
                    self.release_all_modifiers()
                return False
            if _should_stop():
                self.release_all_modifiers()
                return False
            if kind == "move":
                ok = True
            elif kind == "click":
                ok = self.click(tx, ty, button="left", clicks=1, pace=pace, abort_check=abort_check)
            elif kind == "double_click":
                ok = self.click(tx, ty, button="left", clicks=2, pace=pace, abort_check=abort_check)
            elif kind == "right_click":
                ok = self.click(tx, ty, button="right", clicks=1, pace=pace, abort_check=abort_check)

        elif kind == "drag":
            x1, y1 = _target_px()
            if action.end_x is not None and action.end_y is not None:
                x2, y2 = frame.denormalize(action.end_x, action.end_y)
            else:
                x2, y2 = x1, y1
            default_drag_ms = 40 if pace == ActionPace.TURBO else (160 if pace == ActionPace.DELIBERATE else 90)
            dur = int(action.duration_ms) if action.duration_ms is not None else default_drag_ms
            ok = self.drag(
                x1,
                y1,
                x2,
                y2,
                duration_ms=dur,
                on_step=on_cursor_pos,
                abort_check=abort_check,
            )

        elif kind == "type_text":
            ok = self.type_text(action.text or "", pace=pace, abort_check=abort_check)

        elif kind == "key_press":
            key = action.keys[0] if action.keys else (action.text or "")
            ok = self.press_key(key, pace=pace)

        elif kind == "hotkey":
            keys = list(action.keys)
            if not keys and action.text:
                keys = [part.strip() for part in action.text.split("+") if part.strip()]
            ok = self.hotkey(keys, pace=pace, abort_check=abort_check)

        elif kind == "scroll":
            tx, ty = _target_px()
            delta = action.scroll_delta if action.scroll_delta is not None else -3
            ok = self.scroll(tx, ty, delta)

        elif kind == "wait":
            wait_ms = action.duration_ms if action.duration_ms is not None else 120
            deadline = time.monotonic() + (wait_ms / 1000.0)
            while time.monotonic() < deadline:
                if _should_stop():
                    self.release_all_modifiers()
                    return False
                time.sleep(min(0.015, max(0.0, deadline - time.monotonic())))
            ok = True

        # Post-step abort check: guarantee clean modifier release if aborted mid-action
        if _should_stop():
            self.release_all_modifiers()
            return False
        return ok


# ---------------------------------------------------------------------------
# Priority-Aware Async InputArbiter (Multi-Cursor Hardware Gesture Mutex)
# ---------------------------------------------------------------------------


class InputArbiter:
    """Async micro-slot hardware input arbiter with priority queue, pause/kill barrier,
    and smooth cursor-position callback so the visual overlay stays synced with real input.
    """

    def __init__(
        self,
        engine: InputEngine | None = None,
        *,
        on_cursor_move: Callable[[str, int, int], None] | None = None,
    ) -> None:
        self._engine = engine or InputEngine()
        self._on_cursor_move = on_cursor_move

        self._paused: bool = False
        self._aborted: bool = False
        self._state_lock = threading.Lock()

        # Priority queue state (all mutated on the active event loop)
        self._holder: str | None = None
        self._waiters: list[tuple[int, int, str, asyncio.Future[None]]] = []
        self._seq: int = 0
        self._pause_waiters: list[asyncio.Future[None]] = []

    @property
    def engine(self) -> InputEngine:
        return self._engine

    @property
    def active_cursor_id(self) -> str | None:
        return self._holder

    @property
    def is_paused(self) -> bool:
        with self._state_lock:
            return self._paused

    @property
    def is_aborted(self) -> bool:
        with self._state_lock:
            return self._aborted

    @property
    def is_killed(self) -> bool:
        return self.is_aborted

    def set_cursor_callback(
        self, callback: Callable[[str, int, int], None] | None
    ) -> None:
        """Register ``callback(cursor_id, px, py)`` for synced visual cursor updates."""
        self._on_cursor_move = callback

    def pause(self) -> None:
        with self._state_lock:
            self._paused = True
        # Release any held modifiers immediately so user gets clean keyboard/mouse control
        self._engine.release_all_modifiers()

    def resume(self) -> None:
        with self._state_lock:
            self._paused = False
            waiters = list(self._pause_waiters)
            self._pause_waiters.clear()
        for fut in waiters:
            self._resolve_future_threadsafe(fut, None)

    def abort_all(self) -> None:
        """Immediately halt all queued/in-flight actions and release stuck modifier keys."""
        with self._state_lock:
            self._aborted = True
            self._paused = False
            pause_waiters = list(self._pause_waiters)
            self._pause_waiters.clear()
            lock_waiters = [w[3] for w in self._waiters]
            self._waiters.clear()

        for fut in pause_waiters:
            self._resolve_future_threadsafe(fut, asyncio.CancelledError("Aether emergency stop"))
        for fut in lock_waiters:
            self._resolve_future_threadsafe(fut, asyncio.CancelledError("Aether emergency stop"))

        self._engine.release_all_modifiers()

    def kill(self) -> None:
        """Alias for ``abort_all()``."""
        self.abort_all()

    def reset_abort(self) -> None:
        with self._state_lock:
            self._aborted = False

    def reset(self) -> None:
        with self._state_lock:
            self._aborted = False
            self._paused = False

    @staticmethod
    def _resolve_future_threadsafe(fut: asyncio.Future[Any], exc: BaseException | None) -> None:
        try:
            loop = fut.get_loop()
            if loop.is_closed():
                return
            if exc is None:
                loop.call_soon_threadsafe(lambda f=fut: None if f.done() else f.set_result(None))
            else:
                loop.call_soon_threadsafe(
                    lambda f=fut, e=exc: None if f.done() else f.set_exception(e)
                )
        except Exception:
            pass

    async def _wait_if_paused(self) -> bool:
        """Block while paused; return ``False`` immediately if aborted."""
        while True:
            with self._state_lock:
                if self._aborted:
                    return False
                if not self._paused:
                    return True
                loop = asyncio.get_running_loop()
                fut: asyncio.Future[None] = loop.create_future()
                self._pause_waiters.append(fut)
            try:
                await fut
            except asyncio.CancelledError:
                return False

    @asynccontextmanager
    async def acquire(
        self,
        cursor_id: str,
        priority: int = 0,
        timeout_s: float = 5.0,
    ) -> AsyncIterator[None]:
        """Acquire exclusive hardware input slot for ``cursor_id`` (higher ``priority`` wins)."""
        if not await self._wait_if_paused():
            raise asyncio.CancelledError("InputArbiter is aborted")

        loop = asyncio.get_running_loop()
        acquired_immediately = False
        waiter_fut: asyncio.Future[None] | None = None

        with self._state_lock:
            if self._aborted:
                raise asyncio.CancelledError("InputArbiter is aborted")
            if self._holder is None:
                self._holder = cursor_id
                acquired_immediately = True
            else:
                self._seq += 1
                waiter_fut = loop.create_future()
                heapq.heappush(self._waiters, (-int(priority), self._seq, cursor_id, waiter_fut))

        if not acquired_immediately and waiter_fut is not None:
            try:
                await asyncio.wait_for(waiter_fut, timeout=timeout_s)
            except asyncio.TimeoutError:
                with self._state_lock:
                    if not waiter_fut.done():
                        waiter_fut.cancel()
                raise
            except BaseException:
                with self._state_lock:
                    if self._holder == cursor_id:
                        self._handoff_next_locked()
                raise

        try:
            if self.is_aborted:
                raise asyncio.CancelledError("InputArbiter is aborted")
            yield
        finally:
            with self._state_lock:
                if self._holder == cursor_id:
                    self._handoff_next_locked()

    def _handoff_next_locked(self) -> None:
        """Pop the highest-priority live waiter and grant it the slot (caller holds _state_lock)."""
        self._holder = None
        while self._waiters:
            _, _, next_cursor, next_fut = heapq.heappop(self._waiters)
            if not next_fut.done():
                self._holder = next_cursor
                self._resolve_future_threadsafe(next_fut, None)
                return

    @asynccontextmanager
    async def lease(
        self,
        cursor_id: str,
        timeout_s: float = 5.0,
        priority: int = 0,
    ) -> AsyncIterator[None]:
        """ARCHITECTURE.md alias for ``acquire(cursor_id, priority, timeout_s)``."""
        async with self.acquire(cursor_id, priority=priority, timeout_s=timeout_s):
            yield

    async def execute_action(
        self,
        cursor_id: str,
        action: AtomicAction,
        frame: ScreenFrame,
        pace: ActionPace = ActionPace.SMOOTH,
        *,
        priority: int = 0,
        timeout_s: float = 5.0,
    ) -> bool:
        """Acquire a micro-slot and execute ``action`` while keeping the visual overlay synced."""
        if not await self._wait_if_paused():
            self._engine.release_all_modifiers()
            return False

        def _abort_check() -> bool:
            return self.is_aborted or self.is_paused

        def _on_pos(px: int, py: int) -> None:
            cb = self._on_cursor_move
            if cb is not None:
                try:
                    cb(cursor_id, px, py)
                except Exception:
                    pass

        try:
            async with self.acquire(cursor_id, priority=priority, timeout_s=timeout_s):
                if _abort_check():
                    self._engine.release_all_modifiers()
                    return False
                ok = await asyncio.to_thread(
                    self._engine.execute_action,
                    action,
                    frame,
                    pace,
                    on_cursor_pos=_on_pos,
                    abort_check=_abort_check,
                )
                if _abort_check():
                    self._engine.release_all_modifiers()
                    return False
                return ok
        except asyncio.CancelledError:
            self._engine.release_all_modifiers()
            return False
        except asyncio.TimeoutError:
            logger.warning("InputArbiter timed out waiting for slot (cursor=%s)", cursor_id)
            return False


__all__ = [
    "AETHER_EXTRA_INFO",
    "EXPECTED_INPUT_SIZE",
    "EXTENDED_VKS",
    "HARDWAREINPUT",
    "INPUT",
    "INPUT_HARDWARE",
    "INPUT_KEYBOARD",
    "INPUT_MOUSE",
    "KEYBDINPUT",
    "KEYEVENTF_EXTENDEDKEY",
    "KEYEVENTF_KEYUP",
    "KEYEVENTF_SCANCODE",
    "KEYEVENTF_UNICODE",
    "MODIFIER_VKS",
    "MOUSEEVENTF_ABSOLUTE",
    "MOUSEEVENTF_HWHEEL",
    "MOUSEEVENTF_LEFTDOWN",
    "MOUSEEVENTF_LEFTUP",
    "MOUSEEVENTF_MIDDLEDOWN",
    "MOUSEEVENTF_MIDDLEUP",
    "MOUSEEVENTF_MOVE",
    "MOUSEEVENTF_RIGHTDOWN",
    "MOUSEEVENTF_RIGHTUP",
    "MOUSEEVENTF_VIRTUALDESK",
    "MOUSEEVENTF_WHEEL",
    "MOUSEINPUT",
    "ULONG_PTR",
    "VK_MAP",
    "WHEEL_DELTA",
    "InputArbiter",
    "InputEngine",
    "resolve_vk",
]
