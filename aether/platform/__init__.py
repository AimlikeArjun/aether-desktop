"""Windows 11 native platform layer for Aether (with Linux/CI mock fallbacks).

Provides:
- Per-Monitor DPI v2 & multi-monitor geometry (``dpi.py``)
- Windows 11 DWM Liquid Acrylic / Sheet-of-Glass / Click-Through / Capture Exclusion (``dwm.py``)
- Fast DXGI / ``mss`` screen capture with diffing & privacy masking (``capture.py``)
- COM-MTA batched UI Automation inspector/reader (``uia.py``)
- Exact 40-byte x64 ``SendInput`` driver & async ``InputArbiter`` (``input_driver.py`` / ``input_engine.py``)
- Dedicated-thread ``WH_KEYBOARD_LL`` / ``WH_MOUSE_LL`` safety hooks (``safety_hooks.py`` / ``hooks.py``)
- WASAPI loopback audio capturer & 0-token DSP metrics (``audio.py``)
"""

from __future__ import annotations

from aether.platform.audio import AudioLoopbackCapturer
from aether.platform.capture import (
    MEDIA_RESOLUTION_QUALITIES,
    MEDIA_RESOLUTION_WIDTHS,
    ScreenCapturer,
)
from aether.platform.dpi import (
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    enable_per_monitor_dpi_v2,
    get_monitor_rects,
    get_virtual_screen_rect,
)
from aether.platform.dwm import (
    DWMSBT_AUTO,
    DWMSBT_MAINWINDOW,
    DWMSBT_NONE,
    DWMSBT_TABBEDWINDOW,
    DWMSBT_TRANSIENTWINDOW,
    DWMWCP_DEFAULT,
    DWMWCP_DONOTROUND,
    DWMWCP_ROUND,
    DWMWCP_ROUNDSMALL,
    WDA_EXCLUDEFROMCAPTURE,
    WDA_NONE,
    apply_liquid_acrylic,
    apply_liquid_glass,
    apply_sheet_of_glass,
    configure_overlay_window,
    exclude_from_capture,
    make_click_through_overlay,
    set_capture_excluded,
)
from aether.platform.input_driver import (
    AETHER_EXTRA_INFO,
    HARDWAREINPUT,
    INPUT,
    KEYBDINPUT,
    MOUSEINPUT,
    VK_MAP,
    InputArbiter,
    InputEngine,
    resolve_vk,
)
from aether.platform.safety_hooks import (
    LLKHF_INJECTED,
    LLMHF_INJECTED,
    WM_MOUSEHWHEEL,
    WM_MOUSEWHEEL,
    SafetyHookManager,
    SafetyHooks,
)
from aether.platform.uia import UIAInspector, UIAutomationReader

__all__ = [
    "AETHER_EXTRA_INFO",
    "DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2",
    "DWMSBT_AUTO",
    "DWMSBT_MAINWINDOW",
    "DWMSBT_NONE",
    "DWMSBT_TABBEDWINDOW",
    "DWMSBT_TRANSIENTWINDOW",
    "DWMWCP_DEFAULT",
    "DWMWCP_DONOTROUND",
    "DWMWCP_ROUND",
    "DWMWCP_ROUNDSMALL",
    "HARDWAREINPUT",
    "INPUT",
    "KEYBDINPUT",
    "LLKHF_INJECTED",
    "LLMHF_INJECTED",
    "MEDIA_RESOLUTION_QUALITIES",
    "MEDIA_RESOLUTION_WIDTHS",
    "MOUSEINPUT",
    "VK_MAP",
    "WDA_EXCLUDEFROMCAPTURE",
    "WDA_NONE",
    "WM_MOUSEHWHEEL",
    "WM_MOUSEWHEEL",
    "AudioLoopbackCapturer",
    "InputArbiter",
    "InputEngine",
    "SafetyHookManager",
    "SafetyHooks",
    "ScreenCapturer",
    "UIAInspector",
    "UIAutomationReader",
    "apply_liquid_acrylic",
    "apply_liquid_glass",
    "apply_sheet_of_glass",
    "configure_overlay_window",
    "enable_per_monitor_dpi_v2",
    "exclude_from_capture",
    "get_monitor_rects",
    "get_virtual_screen_rect",
    "make_click_through_overlay",
    "resolve_vk",
    "set_capture_excluded",
]
