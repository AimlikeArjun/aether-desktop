"""Windows 11 Per-Monitor DPI v2 & multi-monitor virtual desktop geometry.

Safe to import on Linux/macOS: all Win32 DLL calls are guarded behind
``sys.platform == "win32"`` and return deterministic fallback geometry on
non-Windows platforms.
"""

from __future__ import annotations

import ctypes
import logging
import sys

logger = logging.getLogger(__name__)

# Win32 DPI awareness & virtual screen metric constants
DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: int = -4
PROCESS_PER_MONITOR_DPI_AWARE: int = 2

SM_XVIRTUALSCREEN: int = 76
SM_YVIRTUALSCREEN: int = 77
SM_CXVIRTUALSCREEN: int = 78
SM_CYVIRTUALSCREEN: int = 79

MONITORINFOF_PRIMARY: int = 0x00000001
ERROR_ACCESS_DENIED: int = 5

DEFAULT_MOCK_RECT: tuple[int, int, int, int] = (0, 0, 1920, 1080)


class _RECT(ctypes.Structure):
    _fields_ = [
        ("left", ctypes.c_int32),
        ("top", ctypes.c_int32),
        ("right", ctypes.c_int32),
        ("bottom", ctypes.c_int32),
    ]


class _MONITORINFO(ctypes.Structure):
    _fields_ = [
        ("cbSize", ctypes.c_uint32),
        ("rcMonitor", _RECT),
        ("rcWork", _RECT),
        ("dwFlags", ctypes.c_uint32),
    ]


def enable_per_monitor_dpi_v2() -> bool:
    """Enable Windows 11 Per-Monitor DPI Awareness v2 before QApplication init.

    MUST be invoked as early as possible (before importing or instantiating
    PySide6 ``QApplication``) so all Win32 coordinates, ``SendInput`` virtual
    desktop metrics, and UIA bounding rectangles are in physical pixels.

    Returns ``True`` if DPI awareness is enabled (or on non-Windows mocks).
    """
    if sys.platform != "win32":
        return True

    try:
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        set_ctx = getattr(user32, "SetProcessDpiAwarenessContext", None)
        if set_ctx is not None:
            set_ctx.argtypes = [ctypes.c_void_p]
            set_ctx.restype = ctypes.c_int
            ok = bool(set_ctx(ctypes.c_void_p(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)))
            if ok:
                return True
            err = ctypes.get_last_error()
            if err == ERROR_ACCESS_DENIED:
                # Already set by process manifest or an earlier startup call.
                return True
    except Exception as exc:
        logger.debug("SetProcessDpiAwarenessContext(-4) failed: %s", exc)

    # Fallback 1: shcore.SetProcessDpiAwareness(PROCESS_PER_MONITOR_DPI_AWARE)
    try:
        shcore = ctypes.WinDLL("shcore", use_last_error=True)
        shcore.SetProcessDpiAwareness.argtypes = [ctypes.c_int]
        shcore.SetProcessDpiAwareness.restype = ctypes.c_long
        hr = shcore.SetProcessDpiAwareness(PROCESS_PER_MONITOR_DPI_AWARE)
        # S_OK (0) or E_ACCESSDENIED (0x80070005 as signed int32)
        if hr == 0 or (hr & 0xFFFFFFFF) == 0x80070005:
            return True
    except Exception as exc:
        logger.debug("shcore.SetProcessDpiAwareness fallback failed: %s", exc)

    # Fallback 2: legacy user32.SetProcessDPIAware()
    try:
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        user32.SetProcessDPIAware.argtypes = []
        user32.SetProcessDPIAware.restype = ctypes.c_int
        return bool(user32.SetProcessDPIAware())
    except Exception as exc:
        logger.warning("Failed to enable DPI awareness: %s", exc)
        return False


def get_virtual_screen_rect() -> tuple[int, int, int, int]:
    """Return the physical virtual desktop rectangle as ``(left, top, width, height)``."""
    if sys.platform != "win32":
        return DEFAULT_MOCK_RECT

    try:
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        user32.GetSystemMetrics.argtypes = [ctypes.c_int]
        user32.GetSystemMetrics.restype = ctypes.c_int

        vx = int(user32.GetSystemMetrics(SM_XVIRTUALSCREEN))
        vy = int(user32.GetSystemMetrics(SM_YVIRTUALSCREEN))
        vw = int(user32.GetSystemMetrics(SM_CXVIRTUALSCREEN))
        vh = int(user32.GetSystemMetrics(SM_CYVIRTUALSCREEN))
        if vw > 0 and vh > 0:
            return (vx, vy, vw, vh)
    except Exception as exc:
        logger.debug("GetSystemMetrics virtual screen query failed: %s", exc)

    return DEFAULT_MOCK_RECT


def get_monitor_rects() -> list[tuple[int, int, int, int]]:
    """Return physical monitor rects as ``[(left, top, right, bottom), ...]``.

    The primary monitor is ordered first when identifiable.
    """
    if sys.platform != "win32":
        left, top, width, height = DEFAULT_MOCK_RECT
        return [(left, top, left + width, top + height)]

    primary_rects: list[tuple[int, int, int, int]] = []
    other_rects: list[tuple[int, int, int, int]] = []

    try:
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        monitor_enum_proc = ctypes.WINFUNCTYPE(
            ctypes.c_int,
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.POINTER(_RECT),
            ctypes.c_ssize_t,
        )
        user32.EnumDisplayMonitors.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            monitor_enum_proc,
            ctypes.c_ssize_t,
        ]
        user32.EnumDisplayMonitors.restype = ctypes.c_int

        user32.GetMonitorInfoW.argtypes = [ctypes.c_void_p, ctypes.POINTER(_MONITORINFO)]
        user32.GetMonitorInfoW.restype = ctypes.c_int

        def _callback(hmon: int, _hdc: int, lprect: ctypes.POINTER(_RECT), _lparam: int) -> int:
            info = _MONITORINFO()
            info.cbSize = ctypes.sizeof(_MONITORINFO)
            if user32.GetMonitorInfoW(hmon, ctypes.byref(info)):
                rc = info.rcMonitor
                rect = (int(rc.left), int(rc.top), int(rc.right), int(rc.bottom))
                if info.dwFlags & MONITORINFOF_PRIMARY:
                    primary_rects.append(rect)
                else:
                    other_rects.append(rect)
            elif lprect:
                rc = lprect.contents
                other_rects.append((int(rc.left), int(rc.top), int(rc.right), int(rc.bottom)))
            return 1

        cb = monitor_enum_proc(_callback)
        user32.EnumDisplayMonitors(None, None, cb, 0)
    except Exception as exc:
        logger.debug("EnumDisplayMonitors failed: %s", exc)

    rects = primary_rects + other_rects
    if rects:
        return rects

    vx, vy, vw, vh = get_virtual_screen_rect()
    return [(vx, vy, vx + vw, vy + vh)]


__all__ = [
    "DEFAULT_MOCK_RECT",
    "DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2",
    "SM_CXVIRTUALSCREEN",
    "SM_CYVIRTUALSCREEN",
    "SM_XVIRTUALSCREEN",
    "SM_YVIRTUALSCREEN",
    "enable_per_monitor_dpi_v2",
    "get_monitor_rects",
    "get_virtual_screen_rect",
]
