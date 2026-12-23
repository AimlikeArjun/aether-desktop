"""Windows 11 DWM Liquid Glass, Sheet-of-Glass, Click-Through & Capture Exclusion.

Implements both the native Windows 11 22H2+ ``DwmSetWindowAttribute`` API
(Mica / Desktop Acrylic / rounded corners / dark mode / border hiding) with
automatic Windows 11 21H2 (Build 22000) ``SetWindowCompositionAttribute``
fallback, AND click-through / ``WDA_EXCLUDEFROMCAPTURE`` overlay window setup.

CRITICAL WIN11 RULES:
- **Full-screen click-through overlays** (``click_through=True``): MUST set
  ``WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE``.
  In Win32, ``WS_EX_TRANSPARENT`` ONLY passes mouse clicks AND scroll wheel
  events through to underlying windows when ``WS_EX_LAYERED`` is ALSO set!
  NEVER strip ``WS_EX_LAYERED`` on a click-through overlay.
- **Floating Acrylic panels** (``click_through=False``, e.g., Dock, Chatbox,
  Settings): do NOT add ``WS_EX_TRANSPARENT`` and do NOT set ``WS_EX_LAYERED``
  when using ``DWMWA_SYSTEMBACKDROP_TYPE`` Desktop Acrylic.
- ``exclude_from_capture`` (``WDA_EXCLUDEFROMCAPTURE = 0x11``) is strictly
  best-effort: if Windows 11 returns ``ERROR_NOT_ENOUGH_MEMORY (8)`` on a
  layered window, log silently at debug level and never fail or block.
"""

from __future__ import annotations

import ctypes
import logging
import sys

from aether.platform.dpi import (
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    enable_per_monitor_dpi_v2,
    get_monitor_rects,
    get_virtual_screen_rect,
)

logger = logging.getLogger(__name__)

# ---------------------------------------------------------------------------
# DWM Window Attributes (dwmapi.h)
# ---------------------------------------------------------------------------

DWMWA_USE_IMMERSIVE_DARK_MODE: int = 20
DWMWA_WINDOW_CORNER_PREFERENCE: int = 33
DWMWA_BORDER_COLOR: int = 34
DWMWA_CAPTION_COLOR: int = 35
DWMWA_SYSTEMBACKDROP_TYPE: int = 38

DWMWA_COLOR_NONE: int = 0xFFFFFFFE
DWMWA_COLOR_DEFAULT: int = 0xFFFFFFFF

# DWM_SYSTEMBACKDROP_TYPE (Win11 22H2 Build 22621+)
DWMSBT_AUTO: int = 0
DWMSBT_NONE: int = 1
DWMSBT_MAINWINDOW: int = 2       # Mica (Settings)
DWMSBT_TRANSIENTWINDOW: int = 3  # Desktop Acrylic (Dock & Spotlight)
DWMSBT_TABBEDWINDOW: int = 4     # Mica Alt

# DWM_WINDOW_CORNER_PREFERENCE
DWMWCP_DEFAULT: int = 0
DWMWCP_DONOTROUND: int = 1
DWMWCP_ROUND: int = 2            # Standard 8px Win11 radius
DWMWCP_ROUNDSMALL: int = 3       # Compact 4px radius

# Legacy / custom-tint SetWindowCompositionAttribute constants (Win11 21H2)
WCA_ACCENT_POLICY: int = 19
ACCENT_DISABLED: int = 0
ACCENT_ENABLE_GRADIENT: int = 1
ACCENT_ENABLE_TRANSPARENTGRADIENT: int = 2
ACCENT_ENABLE_BLURBEHIND: int = 3
ACCENT_ENABLE_ACRYLICBLURBEHIND: int = 4
ACCENT_ENABLE_HOSTBACKDROP: int = 5

# Win32 extended window styles & SetWindowPos flags
GWL_EXSTYLE: int = -20
WS_EX_TOPMOST: int = 0x00000008
WS_EX_TRANSPARENT: int = 0x00000020
WS_EX_TOOLWINDOW: int = 0x00000080
WS_EX_LAYERED: int = 0x00080000
WS_EX_NOACTIVATE: int = 0x08000000

SWP_NOSIZE: int = 0x0001
SWP_NOMOVE: int = 0x0002
SWP_NOZORDER: int = 0x0004
SWP_NOACTIVATE: int = 0x0010
SWP_FRAMECHANGED: int = 0x0020
HWND_TOPMOST: int = -1
HWND_NOTOPMOST: int = -2

# Window Display Affinity (capture exclusion)
WDA_NONE: int = 0x00000000
WDA_MONITOR: int = 0x00000001
WDA_EXCLUDEFROMCAPTURE: int = 0x00000011

ERROR_NOT_ENOUGH_MEMORY: int = 8


# ---------------------------------------------------------------------------
# Cross-platform fixed-width ctypes structures
# ---------------------------------------------------------------------------


class MARGINS(ctypes.Structure):
    """DWM margins structure (exact 16-byte layout on x86/x64)."""

    _fields_ = [
        ("cxLeftWidth", ctypes.c_int32),
        ("cxRightWidth", ctypes.c_int32),
        ("cyTopHeight", ctypes.c_int32),
        ("cyBottomHeight", ctypes.c_int32),
    ]


class ACCENT_POLICY(ctypes.Structure):
    """Undocumented Win32 ACCENT_POLICY for SetWindowCompositionAttribute."""

    _fields_ = [
        ("AccentState", ctypes.c_int32),
        ("AccentFlags", ctypes.c_int32),
        ("GradientColor", ctypes.c_uint32),  # 0xAABBGGRR
        ("AnimationId", ctypes.c_int32),
    ]


class WINDOWCOMPOSITIONATTRIBDATA(ctypes.Structure):
    """Descriptor passed to user32.SetWindowCompositionAttribute."""

    _fields_ = [
        ("Attribute", ctypes.c_int32),
        ("Data", ctypes.c_void_p),
        ("SizeOfData", ctypes.c_size_t),
    ]


# ---------------------------------------------------------------------------
# Lazy Win32 DLL bindings (only loaded on sys.platform == "win32")
# ---------------------------------------------------------------------------

_dwmapi: ctypes.WinDLL | None = None  # type: ignore[attr-defined]
_user32: ctypes.WinDLL | None = None  # type: ignore[attr-defined]


def _get_win32_libs() -> tuple[ctypes.CDLL, ctypes.CDLL]:
    """Lazily load and configure ctypes signatures for dwmapi and user32."""
    global _dwmapi, _user32
    if _dwmapi is None or _user32 is None:
        dwmapi = ctypes.WinDLL("dwmapi", use_last_error=True)
        user32 = ctypes.WinDLL("user32", use_last_error=True)

        dwmapi.DwmSetWindowAttribute.argtypes = [
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.c_void_p,
            ctypes.c_uint32,
        ]
        dwmapi.DwmSetWindowAttribute.restype = ctypes.c_long

        dwmapi.DwmExtendFrameIntoClientArea.argtypes = [
            ctypes.c_void_p,
            ctypes.POINTER(MARGINS),
        ]
        dwmapi.DwmExtendFrameIntoClientArea.restype = ctypes.c_long

        if hasattr(user32, "SetWindowCompositionAttribute"):
            user32.SetWindowCompositionAttribute.argtypes = [
                ctypes.c_void_p,
                ctypes.POINTER(WINDOWCOMPOSITIONATTRIBDATA),
            ]
            user32.SetWindowCompositionAttribute.restype = ctypes.c_int

        if hasattr(user32, "GetWindowLongPtrW"):
            user32.GetWindowLongPtrW.argtypes = [ctypes.c_void_p, ctypes.c_int]
            user32.GetWindowLongPtrW.restype = ctypes.c_ssize_t
            user32.SetWindowLongPtrW.argtypes = [
                ctypes.c_void_p,
                ctypes.c_int,
                ctypes.c_ssize_t,
            ]
            user32.SetWindowLongPtrW.restype = ctypes.c_ssize_t
        else:
            user32.GetWindowLongW.argtypes = [ctypes.c_void_p, ctypes.c_int]
            user32.GetWindowLongW.restype = ctypes.c_long
            user32.SetWindowLongW.argtypes = [
                ctypes.c_void_p,
                ctypes.c_int,
                ctypes.c_long,
            ]
            user32.SetWindowLongW.restype = ctypes.c_long

        user32.SetWindowPos.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_int,
            ctypes.c_int,
            ctypes.c_int,
            ctypes.c_int,
            ctypes.c_uint32,
        ]
        user32.SetWindowPos.restype = ctypes.c_int

        user32.SetWindowDisplayAffinity.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
        user32.SetWindowDisplayAffinity.restype = ctypes.c_int

        _dwmapi = dwmapi
        _user32 = user32

    return _dwmapi, _user32


def _get_ex_style(user32: ctypes.CDLL, hwnd: int) -> int:
    if hasattr(user32, "GetWindowLongPtrW"):
        return int(user32.GetWindowLongPtrW(ctypes.c_void_p(hwnd), GWL_EXSTYLE))
    return int(user32.GetWindowLongW(ctypes.c_void_p(hwnd), GWL_EXSTYLE))


def _set_ex_style(user32: ctypes.CDLL, hwnd: int, ex_style: int) -> int:
    if hasattr(user32, "SetWindowLongPtrW"):
        return int(user32.SetWindowLongPtrW(ctypes.c_void_p(hwnd), GWL_EXSTYLE, ex_style))
    return int(user32.SetWindowLongW(ctypes.c_void_p(hwnd), GWL_EXSTYLE, ex_style))


# ---------------------------------------------------------------------------
# Public DWM & Overlay API
# ---------------------------------------------------------------------------


def apply_sheet_of_glass(hwnd: int) -> bool:
    """Extend DWM glass frame across the entire client area (MARGINS(-1,-1,-1,-1)).

    Enables true per-pixel alpha transparency over the desktop/DWM backdrop
    without ``WS_EX_LAYERED`` / ``WA_TranslucentBackground``.
    """
    if sys.platform != "win32":
        return bool(hwnd is not None)
    if not hwnd:
        return False

    try:
        dwmapi, _ = _get_win32_libs()
        margins = MARGINS(-1, -1, -1, -1)
        hr = dwmapi.DwmExtendFrameIntoClientArea(ctypes.c_void_p(hwnd), ctypes.byref(margins))
        return hr == 0
    except Exception as exc:
        logger.warning("DwmExtendFrameIntoClientArea failed for hwnd=%s: %s", hwnd, exc)
        return False


def apply_liquid_acrylic(
    hwnd: int,
    dark_mode: bool = True,
    corner_pref: int = DWMWCP_ROUND,
    tint_abgr: int = 0xCC10131A,
    *,
    backdrop: int = DWMSBT_TRANSIENTWINDOW,
    hide_dwm_border: bool = True,
) -> bool:
    """Apply Windows 11 Liquid Acrylic/Mica backdrop with Build 22000 fallback.

    1. Extends DWM sheet-of-glass (``MARGINS(-1,-1,-1,-1)``)
    2. Sets ``DWMWA_USE_IMMERSIVE_DARK_MODE`` (20)
    3. Sets ``DWMWA_WINDOW_CORNER_PREFERENCE`` (33)
    4. Optionally hides default DWM 1px border (``DWMWA_BORDER_COLOR`` = 34 -> ``0xFFFFFFFE``)
    5. Applies ``DWMWA_SYSTEMBACKDROP_TYPE`` (38, default ``3`` = Desktop Acrylic)
    6. Falls back to ``SetWindowCompositionAttribute(ACCENT_ENABLE_ACRYLICBLURBEHIND=4)``
       with ``tint_abgr`` on Windows 11 Build 22000 (21H2) where attr 38 is unsupported.
    """
    if sys.platform != "win32":
        return bool(hwnd is not None)
    if not hwnd:
        return False

    try:
        dwmapi, user32 = _get_win32_libs()
        hwnd_ptr = ctypes.c_void_p(hwnd)

        # 1. Sheet of glass across full client area
        margins = MARGINS(-1, -1, -1, -1)
        dwmapi.DwmExtendFrameIntoClientArea(hwnd_ptr, ctypes.byref(margins))

        # 2. Dark mode luminance
        dark_val = ctypes.c_int32(1 if dark_mode else 0)
        dwmapi.DwmSetWindowAttribute(
            hwnd_ptr,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            ctypes.byref(dark_val),
            ctypes.sizeof(dark_val),
        )

        # 3. GPU-clipped rounded corners + soft native shadow
        corner_val = ctypes.c_int32(int(corner_pref))
        dwmapi.DwmSetWindowAttribute(
            hwnd_ptr,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            ctypes.byref(corner_val),
            ctypes.sizeof(corner_val),
        )

        # 4. Suppress default gray 1px border so QPainter renders the specular rim
        if hide_dwm_border:
            no_border = ctypes.c_uint32(DWMWA_COLOR_NONE)
            dwmapi.DwmSetWindowAttribute(
                hwnd_ptr,
                DWMWA_BORDER_COLOR,
                ctypes.byref(no_border),
                ctypes.sizeof(no_border),
            )

        # 5. Primary Windows 11 22H2+ official system backdrop
        backdrop_val = ctypes.c_int32(int(backdrop))
        hr = dwmapi.DwmSetWindowAttribute(
            hwnd_ptr,
            DWMWA_SYSTEMBACKDROP_TYPE,
            ctypes.byref(backdrop_val),
            ctypes.sizeof(backdrop_val),
        )
        if hr == 0:
            return True

        # 6. Fallback for Windows 11 Build 22000 (21H2)
        swca = getattr(user32, "SetWindowCompositionAttribute", None)
        if swca is None:
            return False

        policy = ACCENT_POLICY(
            AccentState=ACCENT_ENABLE_ACRYLICBLURBEHIND,
            AccentFlags=2,
            GradientColor=int(tint_abgr) & 0xFFFFFFFF,
            AnimationId=0,
        )
        data = WINDOWCOMPOSITIONATTRIBDATA(
            Attribute=WCA_ACCENT_POLICY,
            Data=ctypes.cast(ctypes.byref(policy), ctypes.c_void_p),
            SizeOfData=ctypes.sizeof(policy),
        )
        return bool(swca(hwnd_ptr, ctypes.byref(data)))
    except Exception as exc:
        logger.warning("apply_liquid_acrylic failed for hwnd=%s: %s", hwnd, exc)
        return False


def apply_liquid_glass(
    hwnd: int,
    backdrop: int = DWMSBT_TRANSIENTWINDOW,
    corner_pref: int = DWMWCP_ROUND,
    dark_mode: bool = True,
    hide_dwm_border: bool = True,
    tint_abgr: int = 0xCC10131A,
) -> bool:
    """Architecture-contract alias for ``apply_liquid_acrylic``."""
    return apply_liquid_acrylic(
        hwnd,
        dark_mode=dark_mode,
        corner_pref=corner_pref,
        tint_abgr=tint_abgr,
        backdrop=backdrop,
        hide_dwm_border=hide_dwm_border,
    )


def set_capture_excluded(hwnd: int, excluded: bool = True) -> bool:
    """Best-effort exclusion (or restoration) of a top-level HWND from Windows screen capture.

    Uses ``WDA_EXCLUDEFROMCAPTURE (0x11)`` so DXGI (``dxcam``), WGC, and GDI
    (``mss``) capture the clean desktop underneath with zero Aether chrome.

    Strictly best-effort: if Windows 11 returns ``ERROR_NOT_ENOUGH_MEMORY (8)``
    on a ``WS_EX_LAYERED`` click-through overlay, logs silently at debug level
    and never raises or blocks.
    """
    if sys.platform != "win32":
        return bool(hwnd is not None)
    if not hwnd:
        return False

    try:
        _, user32 = _get_win32_libs()
        affinity = WDA_EXCLUDEFROMCAPTURE if excluded else WDA_NONE
        ok = bool(user32.SetWindowDisplayAffinity(ctypes.c_void_p(hwnd), affinity))
        if not ok:
            err = ctypes.get_last_error()
            if err == ERROR_NOT_ENOUGH_MEMORY:
                logger.debug(
                    "SetWindowDisplayAffinity(0x%X) returned ERROR_NOT_ENOUGH_MEMORY (8) "
                    "for hwnd=%s (best-effort on layered overlay; continuing normally).",
                    affinity,
                    hwnd,
                )
            else:
                logger.debug(
                    "SetWindowDisplayAffinity(0x%X) skipped for hwnd=%s (Win32 error %d).",
                    affinity,
                    hwnd,
                    err,
                )
        return ok
    except Exception as exc:
        logger.debug("set_capture_excluded failed for hwnd=%s: %s", hwnd, exc)
        return False


def exclude_from_capture(hwnd: int, excluded: bool = True) -> bool:
    """Convenience alias for ``set_capture_excluded(hwnd, excluded=True)``."""
    return set_capture_excluded(hwnd, excluded=excluded)


def _compute_overlay_ex_style(
    ex_style: int,
    *,
    click_through: bool = True,
    no_activate: bool = True,
    topmost: bool = True,
    tool_window: bool = True,
) -> int:
    """Compute target Win32 ``GWL_EXSTYLE`` bitmask for Aether overlays and glass panels.

    - ``click_through=True``: MUST set ``WS_EX_LAYERED | WS_EX_TRANSPARENT`` (plus
      requested topmost/tool/no-activate flags). On Windows 11, ``WS_EX_TRANSPARENT``
      only passes mouse clicks AND scroll wheel events through when ``WS_EX_LAYERED``
      is also set!
    - ``click_through=False``: strips ``WS_EX_TRANSPARENT`` and ``WS_EX_LAYERED``
      so floating ``DWMWA_SYSTEMBACKDROP_TYPE`` Acrylic windows (Dock, Chatbox,
      Settings) render native backdrop blur cleanly.
    """
    if click_through:
        # CRITICAL WIN11 FIX: NEVER strip WS_EX_LAYERED on a click-through overlay!
        ex_style |= (
            WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE
        )
        if not topmost:
            ex_style &= ~WS_EX_TOPMOST
        if not tool_window:
            ex_style &= ~WS_EX_TOOLWINDOW
        if not no_activate:
            ex_style &= ~WS_EX_NOACTIVATE
    else:
        ex_style &= ~WS_EX_TRANSPARENT
        ex_style &= ~WS_EX_LAYERED
        if topmost:
            ex_style |= WS_EX_TOPMOST
        else:
            ex_style &= ~WS_EX_TOPMOST
        if tool_window:
            ex_style |= WS_EX_TOOLWINDOW
        if no_activate:
            ex_style |= WS_EX_NOACTIVATE
        else:
            ex_style &= ~WS_EX_NOACTIVATE
    return ex_style


def configure_overlay_window(
    hwnd: int,
    *,
    click_through: bool = True,
    exclude_from_capture: bool = True,
    no_activate: bool = True,
    topmost: bool = True,
    tool_window: bool = True,
) -> bool:
    """Configure a top-level PySide6 window (AFTER ``.show()``) as an Aether overlay.

    - When ``click_through=True``: sets
      ``WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE``
      so all clicks and scroll-wheel events pass through cleanly to underlying apps.
    - When ``click_through=False`` (floating Acrylic Dock/Chatbox/Settings): clears
      ``WS_EX_TRANSPARENT`` and does not set ``WS_EX_LAYERED``.
    - ``exclude_from_capture`` is applied strictly best-effort and never blocks or
      causes ``configure_overlay_window`` to fail.
    """
    if sys.platform != "win32":
        return bool(hwnd is not None)
    if not hwnd:
        return False

    try:
        _, user32 = _get_win32_libs()
        current_style = _get_ex_style(user32, hwnd)
        ex_style = _compute_overlay_ex_style(
            current_style,
            click_through=click_through,
            no_activate=no_activate,
            topmost=topmost,
            tool_window=tool_window,
        )

        _set_ex_style(user32, hwnd, ex_style)
        z_order = ctypes.c_void_p(HWND_TOPMOST if topmost else HWND_NOTOPMOST)
        user32.SetWindowPos(
            ctypes.c_void_p(hwnd),
            z_order,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )

        if exclude_from_capture:
            # Strictly best-effort: Win11 may return error 8 on WS_EX_LAYERED windows
            set_capture_excluded(hwnd, True)
        return True
    except Exception as exc:
        logger.warning("configure_overlay_window failed for hwnd=%s: %s", hwnd, exc)
        return False


def make_click_through_overlay(hwnd: int, *, exclude_capture: bool = False) -> bool:
    """Make an overlay window click-through, topmost, tool-window, and no-activate.

    Sets ``WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE``
    so Windows 11 passes 100% of mouse clicks and scroll-wheel events through.
    """
    return configure_overlay_window(
        hwnd,
        click_through=True,
        exclude_from_capture=exclude_capture,
        no_activate=True,
        topmost=True,
        tool_window=True,
    )


__all__ = [
    "ACCENT_DISABLED",
    "ACCENT_ENABLE_ACRYLICBLURBEHIND",
    "ACCENT_ENABLE_BLURBEHIND",
    "ACCENT_ENABLE_GRADIENT",
    "ACCENT_ENABLE_HOSTBACKDROP",
    "ACCENT_ENABLE_TRANSPARENTGRADIENT",
    "ACCENT_POLICY",
    "DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2",
    "DWMSBT_AUTO",
    "DWMSBT_MAINWINDOW",
    "DWMSBT_NONE",
    "DWMSBT_TABBEDWINDOW",
    "DWMSBT_TRANSIENTWINDOW",
    "DWMWA_BORDER_COLOR",
    "DWMWA_CAPTION_COLOR",
    "DWMWA_COLOR_DEFAULT",
    "DWMWA_COLOR_NONE",
    "DWMWA_SYSTEMBACKDROP_TYPE",
    "DWMWA_USE_IMMERSIVE_DARK_MODE",
    "DWMWA_WINDOW_CORNER_PREFERENCE",
    "DWMWCP_DEFAULT",
    "DWMWCP_DONOTROUND",
    "DWMWCP_ROUND",
    "DWMWCP_ROUNDSMALL",
    "GWL_EXSTYLE",
    "MARGINS",
    "WCA_ACCENT_POLICY",
    "WDA_EXCLUDEFROMCAPTURE",
    "WDA_MONITOR",
    "WDA_NONE",
    "WINDOWCOMPOSITIONATTRIBDATA",
    "WS_EX_LAYERED",
    "WS_EX_NOACTIVATE",
    "WS_EX_TOOLWINDOW",
    "WS_EX_TOPMOST",
    "WS_EX_TRANSPARENT",
    "apply_liquid_acrylic",
    "apply_liquid_glass",
    "apply_sheet_of_glass",
    "configure_overlay_window",
    "enable_per_monitor_dpi_v2",
    "exclude_from_capture",
    "get_monitor_rects",
    "get_virtual_screen_rect",
    "make_click_through_overlay",
    "set_capture_excluded",
]
