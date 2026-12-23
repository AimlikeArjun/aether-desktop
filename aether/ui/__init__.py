"""Aether Liquid Translucent Windows 11 UI & Skydive-Fast 60fps Multi-Cursor Engine."""

from __future__ import annotations

from aether.ui.command_bar import LiquidChatBox, LiquidCommandBar, SpotlightCommandBar
from aether.ui.dock import FloatingGlassDock, RightCursorDock
from aether.ui.icons import ICONS, build_svg_xml, make_icon, render_svg_pixmap
from aether.ui.overlay import MultiCursorOverlay, MultiCursorOverlayManager
from aether.ui.physics import (
    ACTIVE_OVERLAY_STATES,
    CLICK_RIPPLE_DURATION_S,
    LAUNCH_DURATION_S,
    RETURN_DURATION_S,
    SPRING_OMEGA,
    ClickRipple,
    CursorPhysicsEngine,
    CursorVisualState,
    ease_out_expo,
    ease_out_quint,
    smootherstep_quint,
)
from aether.ui.safety_modal import SafetyModal
from aether.ui.settings_dialog import SettingsDialog
from aether.ui.theme import (
    TOKENS,
    LiquidGlassPanel,
    apply_overlay_win11_glass,
    apply_panel_liquid_glass,
    liquid_qss,
    make_font,
    make_glass_noise_tile,
    mono_font_family,
    ui_font_family,
)

__all__ = [
    "ACTIVE_OVERLAY_STATES",
    "CLICK_RIPPLE_DURATION_S",
    "ICONS",
    "LAUNCH_DURATION_S",
    "RETURN_DURATION_S",
    "SPRING_OMEGA",
    "TOKENS",
    "ClickRipple",
    "CursorPhysicsEngine",
    "CursorVisualState",
    "FloatingGlassDock",
    "LiquidChatBox",
    "LiquidCommandBar",
    "LiquidGlassPanel",
    "MultiCursorOverlay",
    "MultiCursorOverlayManager",
    "RightCursorDock",
    "SafetyModal",
    "SettingsDialog",
    "SpotlightCommandBar",
    "apply_overlay_win11_glass",
    "apply_panel_liquid_glass",
    "build_svg_xml",
    "ease_out_expo",
    "ease_out_quint",
    "liquid_qss",
    "make_font",
    "make_glass_noise_tile",
    "make_icon",
    "mono_font_family",
    "render_svg_pixmap",
    "smootherstep_quint",
    "ui_font_family",
]
