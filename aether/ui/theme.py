"""Obsidian liquid translucent glass theme tokens, typography, noise, and base panel.

Implements the critical Windows 11 DWM composition contract from RESEARCH_WIN11_UI.md:
- On Windows 11, floating liquid-glass panels and overlays MUST NOT set
  `Qt.WidgetAttribute.WA_TranslucentBackground` when using DWM Desktop Acrylic or
  `WDA_EXCLUDEFROMCAPTURE` (avoids `ERROR_NOT_ENOUGH_MEMORY = 8` and black boxes).
- Instead, Windows 11 windows use `Qt.WidgetAttribute.WA_NoSystemBackground`,
  `DwmExtendFrameIntoClientArea(MARGINS(-1,-1,-1,-1))` / `apply_liquid_acrylic`,
  and clear their backing store with `QPainter.CompositionMode.CompositionMode_Clear`.
- On non-Windows platforms (Linux headless CI/tests, macOS), widgets gracefully fall
  back to `Qt.WidgetAttribute.WA_TranslucentBackground`.
"""

from __future__ import annotations

import random
import sys
from functools import lru_cache
from typing import Any

from PySide6.QtCore import QPoint, QRectF, Qt
from PySide6.QtGui import (
    QColor,
    QFont,
    QFontDatabase,
    QImage,
    QLinearGradient,
    QPainter,
    QPainterPath,
    QPen,
    QPixmap,
    QRadialGradient,
)
from PySide6.QtWidgets import QWidget

# ---------------------------------------------------------------------------
# Design Tokens — Dark Obsidian Liquid Glass (Windows 11)
# ---------------------------------------------------------------------------

TOKENS: dict[str, Any] = {
    # Surfaces
    "glass.base_rgb": (16, 19, 26),          # #10131A
    "glass.base_alpha": 184,                 # ~0.72 opacity
    "glass.elevated_rgb": (22, 26, 36),      # #161A24
    "glass.elevated_alpha": 208,             # ~0.82 opacity
    "glass.pill_rgb": (14, 16, 22),          # #0E1016
    "glass.pill_alpha": 220,                 # ~0.86 opacity
    "glass.input": "rgba(255, 255, 255, 0.055)",
    "glass.input_hover": "rgba(255, 255, 255, 0.085)",
    "glass.input_focus": "rgba(56, 189, 248, 0.10)",
    "glass.well": "rgba(255, 255, 255, 0.04)",
    "glass.divider": "rgba(255, 255, 255, 0.075)",
    # Specular rims & refraction
    "glass.rim.top": QColor(255, 255, 255, 48),       # ~0.19 white specular
    "glass.rim.cyan": QColor(200, 236, 255, 28),      # subtle cool liquid tint
    "glass.rim.mid": QColor(255, 255, 255, 11),       # ~0.04
    "glass.rim.bottom": QColor(255, 255, 255, 24),    # ~0.09
    "glass.caustic.top": QColor(255, 255, 255, 22),   # top glass sheen
    "glass.caustic.bottom": QColor(255, 255, 255, 0),
    # Typography colors
    "text.primary": "#F4F6FA",
    "text.secondary": "#9CA3B4",
    "text.muted": "#646C7E",
    # Semantic states
    "accent.primary": "#38BDF8",             # Ice Cyan
    "accent.violet": "#A78BFA",
    "state.success": "#34D399",
    "state.yield": "#FBBF24",
    "state.danger": "#F87171",
    # DWM backdrop constants (matching dwmapi.h)
    "dwm.mica": 2,
    "dwm.acrylic": 3,
    "dwm.tabbed": 4,
    "dwm.tint_abgr": 0xB81A1310,             # ~72% alpha #10131A in little-endian ABGR
}


# ---------------------------------------------------------------------------
# Typography Helpers
# ---------------------------------------------------------------------------

_RESOLVED_UI_FAMILY: str | None = None
_RESOLVED_MONO_FAMILY: str | None = None


def _pick_font_family(candidates: tuple[str, ...], fallback: str) -> str:
    try:
        available = set(QFontDatabase.families())
        for name in candidates:
            if name in available:
                return name
    except Exception:
        pass
    return fallback


def ui_font_family() -> str:
    """Return the best available sans-serif family (Segoe UI Variable -> Inter -> system)."""
    global _RESOLVED_UI_FAMILY
    if _RESOLVED_UI_FAMILY is None:
        _RESOLVED_UI_FAMILY = _pick_font_family(
            (
                "Segoe UI Variable Text",
                "Segoe UI Variable",
                "Inter",
                "Segoe UI",
                "SF Pro Text",
                "Ubuntu",
                "DejaVu Sans",
            ),
            "Segoe UI",
        )
    return _RESOLVED_UI_FAMILY


def mono_font_family() -> str:
    """Return the best available monospace family (Cascadia Mono -> JetBrains Mono -> fallback)."""
    global _RESOLVED_MONO_FAMILY
    if _RESOLVED_MONO_FAMILY is None:
        _RESOLVED_MONO_FAMILY = _pick_font_family(
            (
                "Cascadia Mono",
                "JetBrains Mono",
                "Consolas",
                "DejaVu Sans Mono",
                "Monospace",
            ),
            "Consolas",
        )
    return _RESOLVED_MONO_FAMILY


def make_font(
    pixel_size: int = 13,
    weight: QFont.Weight = QFont.Weight.Normal,
    *,
    mono: bool = False,
    letter_spacing_pct: float | None = None,
) -> QFont:
    """Create a crisp HiDPI pixel-sized QFont using Aether's typography scale."""
    font = QFont(mono_font_family() if mono else ui_font_family())
    font.setPixelSize(pixel_size)
    font.setWeight(weight)
    font.setHintingPreference(QFont.HintingPreference.PreferNoHinting)
    if letter_spacing_pct is not None:
        font.setLetterSpacing(QFont.SpacingType.PercentageSpacing, letter_spacing_pct)
    return font


# ---------------------------------------------------------------------------
# Cached Frosted Glass Micro-Noise Tile (128x128 monochrome)
# ---------------------------------------------------------------------------


@lru_cache(maxsize=4)
def make_glass_noise_tile(size: int = 128, seed: int = 42) -> QPixmap:
    """Generate and cache a tileable monochrome frosted-glass grain QPixmap.

    Uses NumPy when installed (<1 ms), with a pure-Python fallback so headless
    environments never fail.
    """
    try:
        import numpy as np

        rng = np.random.default_rng(seed)
        grain = rng.integers(0, 256, size=(size, size), dtype=np.uint8)
        rgba = np.empty((size, size, 4), dtype=np.uint8)
        rgba[..., 0] = grain
        rgba[..., 1] = grain
        rgba[..., 2] = grain
        rgba[..., 3] = 255
        img = QImage(rgba.data, size, size, size * 4, QImage.Format.Format_RGBA8888)
        return QPixmap.fromImage(img.copy())
    except Exception:
        rng_py = random.Random(seed)
        buf = bytearray(size * size * 4)
        for i in range(0, len(buf), 4):
            g = rng_py.randrange(0, 256)
            buf[i] = g
            buf[i + 1] = g
            buf[i + 2] = g
            buf[i + 3] = 255
        img = QImage(bytes(buf), size, size, size * 4, QImage.Format.Format_RGBA8888)
        return QPixmap.fromImage(img.copy())


# ---------------------------------------------------------------------------
# Safe Windows 11 DWM Integration Bridge
# ---------------------------------------------------------------------------


def _import_dwm() -> Any | None:
    try:
        from aether.platform import dwm

        return dwm
    except Exception:
        return None


def apply_panel_liquid_glass(
    hwnd: int,
    *,
    backdrop: int = 3,
    corner_pref: int = 2,
    dark_mode: bool = True,
    exclude_capture: bool = True,
    no_activate: bool = False,
    tint_abgr: int = 0xB81A1310,
) -> bool:
    """Apply native Windows 11 DWM liquid acrylic + capture exclusion to a panel HWND.

    Gracefully no-ops on non-Windows platforms.
    """
    if sys.platform != "win32" or not hwnd:
        return False
    dwm = _import_dwm()
    if dwm is None:
        return False

    ok = False
    try:
        if hasattr(dwm, "apply_liquid_acrylic"):
            try:
                ok = bool(
                    dwm.apply_liquid_acrylic(
                        hwnd,
                        dark_mode=dark_mode,
                        corner_pref=corner_pref,
                        tint_abgr=tint_abgr,
                        backdrop=backdrop,
                    )
                )
            except TypeError:
                ok = bool(
                    dwm.apply_liquid_acrylic(
                        hwnd,
                        dark_mode=dark_mode,
                        corner_pref=corner_pref,
                        tint_abgr=tint_abgr,
                    )
                )
        elif hasattr(dwm, "apply_liquid_glass"):
            ok = bool(
                dwm.apply_liquid_glass(
                    hwnd,
                    backdrop=backdrop,
                    corner_pref=corner_pref,
                    dark_mode=dark_mode,
                    hide_dwm_border=True,
                )
            )
    except Exception:
        ok = False

    if no_activate:
        try:
            if hasattr(dwm, "configure_overlay_window"):
                dwm.configure_overlay_window(
                    hwnd,
                    click_through=False,
                    exclude_from_capture=exclude_capture,
                    no_activate=True,
                )
                return ok
        except Exception:
            pass

    if exclude_capture:
        try:
            if hasattr(dwm, "exclude_from_capture"):
                dwm.exclude_from_capture(hwnd)
            elif hasattr(dwm, "set_capture_excluded"):
                dwm.set_capture_excluded(hwnd, True)
        except Exception:
            pass

    return ok


def apply_overlay_win11_glass(hwnd: int, *, exclude_capture: bool = True) -> bool:
    """Apply Win11 sheet-of-glass + click-through + capture exclusion to overlay HWND.

    CRITICAL: Never combine with `Qt.WA_TranslucentBackground` on Windows 11!
    """
    if sys.platform != "win32" or not hwnd:
        return False
    dwm = _import_dwm()
    if dwm is None:
        return False

    ok = True
    try:
        if hasattr(dwm, "apply_sheet_of_glass"):
            dwm.apply_sheet_of_glass(hwnd)
        if hasattr(dwm, "make_click_through_overlay"):
            dwm.make_click_through_overlay(hwnd)
        elif hasattr(dwm, "configure_overlay_window"):
            dwm.configure_overlay_window(
                hwnd,
                click_through=True,
                exclude_from_capture=exclude_capture,
                no_activate=True,
            )
            return True
        if exclude_capture:
            if hasattr(dwm, "exclude_from_capture"):
                dwm.exclude_from_capture(hwnd)
            elif hasattr(dwm, "set_capture_excluded"):
                dwm.set_capture_excluded(hwnd, True)
    except Exception:
        ok = False
    return ok


# ---------------------------------------------------------------------------
# Shared QSS Helpers (Minimal Liquid Obsidian Controls)
# ---------------------------------------------------------------------------


def liquid_qss() -> str:
    """Return shared ultra-minimal dark obsidian glass stylesheet for child widgets."""
    family = ui_font_family()
    mono = mono_font_family()
    return f"""
    QWidget {{
        color: #F4F6FA;
        font-family: "{family}", "Inter", "Segoe UI", sans-serif;
        font-size: 13px;
        selection-background-color: rgba(56, 189, 248, 0.32);
        selection-color: #FFFFFF;
    }}
    QLabel {{
        background: transparent;
        border: none;
    }}
    QLineEdit, QPlainTextEdit {{
        background: rgba(255, 255, 255, 0.05);
        border: 1px solid rgba(255, 255, 255, 0.09);
        border-radius: 10px;
        padding: 7px 11px;
        color: #F4F6FA;
    }}
    QLineEdit:focus, QPlainTextEdit:focus {{
        background: rgba(255, 255, 255, 0.075);
        border: 1px solid rgba(56, 189, 248, 0.48);
    }}
    QPushButton {{
        background: rgba(255, 255, 255, 0.06);
        border: 1px solid rgba(255, 255, 255, 0.10);
        border-radius: 9px;
        padding: 6px 13px;
        color: #E8ECF4;
        font-weight: 500;
    }}
    QPushButton:hover {{
        background: rgba(255, 255, 255, 0.11);
        border-color: rgba(255, 255, 255, 0.18);
    }}
    QPushButton:pressed {{
        background: rgba(255, 255, 255, 0.04);
    }}
    QPushButton:disabled {{
        color: #646C7E;
        background: rgba(255, 255, 255, 0.025);
        border-color: rgba(255, 255, 255, 0.05);
    }}
    QPushButton[variant="primary"] {{
        background: rgba(56, 189, 248, 0.22);
        border: 1px solid rgba(56, 189, 248, 0.45);
        color: #F0F9FF;
        font-weight: 600;
    }}
    QPushButton[variant="primary"]:hover {{
        background: rgba(56, 189, 248, 0.32);
        border-color: rgba(56, 189, 248, 0.65);
    }}
    QPushButton[variant="danger"] {{
        background: rgba(248, 113, 113, 0.18);
        border: 1px solid rgba(248, 113, 113, 0.42);
        color: #FEE2E2;
        font-weight: 600;
    }}
    QPushButton[variant="danger"]:hover {{
        background: rgba(248, 113, 113, 0.28);
        border-color: rgba(248, 113, 113, 0.65);
    }}
    QPushButton[variant="ghost"] {{
        background: transparent;
        border: 1px solid transparent;
        color: #9CA3B4;
        padding: 5px 8px;
    }}
    QPushButton[variant="ghost"]:hover {{
        background: rgba(255, 255, 255, 0.08);
        color: #F4F6FA;
    }}
    QCheckBox {{
        spacing: 8px;
        color: #E2E7F0;
    }}
    QCheckBox::indicator {{
        width: 16px;
        height: 16px;
        border-radius: 5px;
        border: 1px solid rgba(255, 255, 255, 0.20);
        background: rgba(255, 255, 255, 0.05);
    }}
    QCheckBox::indicator:checked {{
        border-color: rgba(56, 189, 248, 0.75);
        background: rgba(56, 189, 248, 0.72);
    }}
    QSlider::groove:horizontal {{
        height: 4px;
        border-radius: 2px;
        background: rgba(255, 255, 255, 0.12);
    }}
    QSlider::sub-page:horizontal {{
        height: 4px;
        border-radius: 2px;
        background: rgba(56, 189, 248, 0.75);
    }}
    QSlider::handle:horizontal {{
        width: 14px;
        height: 14px;
        margin: -5px 0;
        border-radius: 7px;
        background: #F4F6FA;
        border: 1px solid rgba(56, 189, 248, 0.65);
    }}
    QScrollArea {{
        background: transparent;
        border: none;
    }}
    QScrollBar:vertical {{
        background: transparent;
        width: 6px;
        margin: 2px 0;
    }}
    QScrollBar::handle:vertical {{
        background: rgba(255, 255, 255, 0.16);
        border-radius: 3px;
        min-height: 24px;
    }}
    QScrollBar::handle:vertical:hover {{
        background: rgba(255, 255, 255, 0.28);
    }}
    QScrollBar::add-line:vertical, QScrollBar::sub-line:vertical {{
        height: 0px;
    }}
    QLabel[mono="true"] {{
        font-family: "{mono}", "Consolas", monospace;
        font-size: 11px;
    }}
    """


# ---------------------------------------------------------------------------
# LiquidGlassPanel — Base Frameless Obsidian Translucent Surface
# ---------------------------------------------------------------------------


class LiquidGlassPanel(QWidget):
    """Frameless Windows 11 liquid-glass base widget.

    Combines native Win11 DWM Desktop Acrylic + WDA_EXCLUDEFROMCAPTURE with a
    multi-stop obsidian liquid-glass QPainter pass (refraction caustic sheen,
    cached monochrome frosted grain, and 1px diagonal specular white/cyan rim)
    so it looks super-premium even when DWM blur is disabled or on Linux.
    """

    def __init__(
        self,
        *,
        radius: float = 18.0,
        backdrop: int = 3,
        opacity: float = 0.88,
        exclude_from_capture: bool = True,
        no_activate: bool = False,
        draggable: bool = False,
        stay_on_top: bool = True,
        tool_window: bool = True,
        parent: QWidget | None = None,
    ) -> None:
        super().__init__(parent)
        self._radius = float(radius)
        self._backdrop = int(backdrop)
        self._glass_opacity = max(0.35, min(1.0, float(opacity)))
        self._exclude_from_capture = bool(exclude_from_capture)
        self._no_activate = bool(no_activate)
        self._draggable = bool(draggable)
        self._drag_offset: QPoint | None = None
        self._glass_applied = False
        self._accent_rim_color: QColor | None = None
        self._accent_rim_strength: float = 0.0
        self._ambient_glow_color: QColor | None = None
        self._ambient_glow_strength: float = 0.0
        self._noise = make_glass_noise_tile(128)

        flags = Qt.WindowType.FramelessWindowHint
        if stay_on_top:
            flags |= Qt.WindowType.WindowStaysOnTopHint
        if tool_window:
            flags |= Qt.WindowType.Tool
        if no_activate:
            flags |= Qt.WindowType.WindowDoesNotAcceptFocus
        self.setWindowFlags(flags)

        if sys.platform == "win32":
            # CRITICAL WIN11 RULE: Never use WA_TranslucentBackground with DWM/WDA
            self.setAttribute(Qt.WidgetAttribute.WA_NoSystemBackground, True)
            self.setAttribute(Qt.WidgetAttribute.WA_OpaquePaintEvent, False)
        else:
            self.setAttribute(Qt.WidgetAttribute.WA_TranslucentBackground, True)

        self.setStyleSheet(liquid_qss())

    # -- Appearance controls ------------------------------------------------

    def set_glass_opacity(self, opacity: float) -> None:
        self._glass_opacity = max(0.35, min(1.0, float(opacity)))
        self.update()

    def set_accent_rim(self, color: QColor | str | None, strength: float = 0.0) -> None:
        """Temporarily tint the 1px specular rim (e.g. kill pulse or safety alert)."""
        self._accent_rim_color = QColor(color) if color is not None else None
        self._accent_rim_strength = max(0.0, min(1.0, float(strength)))
        self.update()

    def set_ambient_glow(self, color: QColor | str | None, strength: float = 0.0) -> None:
        """Render a soft internal ambient glow behind active states only."""
        self._ambient_glow_color = QColor(color) if color is not None else None
        self._ambient_glow_strength = max(0.0, min(1.0, float(strength)))
        self.update()

    # -- Win11 DWM activation -----------------------------------------------

    def showEvent(self, event) -> None:
        super().showEvent(event)
        if not self._glass_applied and sys.platform == "win32":
            hwnd = int(self.winId())
            corner_pref = 2 if self._radius >= 8.0 else 3
            apply_panel_liquid_glass(
                hwnd,
                backdrop=self._backdrop,
                corner_pref=corner_pref,
                dark_mode=True,
                exclude_capture=self._exclude_from_capture,
                no_activate=self._no_activate,
            )
            self._glass_applied = True

    # -- Optional smooth dragging for modals/panels -------------------------

    def mousePressEvent(self, event) -> None:
        if self._draggable and event.button() == Qt.MouseButton.LeftButton:
            self._drag_offset = event.globalPosition().toPoint() - self.frameGeometry().topLeft()
            event.accept()
            return
        super().mousePressEvent(event)

    def mouseMoveEvent(self, event) -> None:
        if self._draggable and self._drag_offset is not None:
            self.move(event.globalPosition().toPoint() - self._drag_offset)
            event.accept()
            return
        super().mouseMoveEvent(event)

    def mouseReleaseEvent(self, event) -> None:
        if self._draggable and event.button() == Qt.MouseButton.LeftButton:
            self._drag_offset = None
        super().mouseReleaseEvent(event)

    # -- Liquid glass surface paint pass ------------------------------------

    def paint_glass_surface(self, painter: QPainter, rect: QRectF | None = None) -> None:
        """Paint the multi-stop obsidian translucent liquid-glass card/pill."""
        r = rect if rect is not None else QRectF(self.rect())
        if r.width() <= 1.0 or r.height() <= 1.0:
            return

        painter.setRenderHint(QPainter.RenderHint.Antialiasing, True)

        # 1. Clear backing store to alpha=0 so Win11 DWM Acrylic composites cleanly
        painter.setCompositionMode(QPainter.CompositionMode.CompositionMode_Clear)
        painter.fillRect(r, Qt.GlobalColor.transparent)
        painter.setCompositionMode(QPainter.CompositionMode.CompositionMode_SourceOver)

        inset = r.adjusted(0.5, 0.5, -0.5, -0.5)
        rad = min(self._radius, inset.width() * 0.5, inset.height() * 0.5)
        clip = QPainterPath()
        clip.addRoundedRect(inset, rad, rad)

        painter.save()
        painter.setClipPath(clip)

        # 2. Multi-stop obsidian liquid glass body fill
        base_alpha = int(round(188 * self._glass_opacity))
        deep_alpha = int(round(212 * self._glass_opacity))
        body_grad = QLinearGradient(inset.left(), inset.top(), inset.right(), inset.bottom())
        body_grad.setColorAt(0.0, QColor(20, 24, 34, base_alpha))
        body_grad.setColorAt(0.55, QColor(15, 18, 25, deep_alpha))
        body_grad.setColorAt(1.0, QColor(12, 14, 20, min(238, deep_alpha + 14)))
        painter.fillPath(clip, body_grad)

        # 3. Optional soft ambient glow behind active states only
        if self._ambient_glow_color is not None and self._ambient_glow_strength > 0.01:
            glow = QRadialGradient(
                inset.center().x(),
                inset.top() + inset.height() * 0.22,
                max(inset.width(), inset.height()) * 0.72,
            )
            c = QColor(self._ambient_glow_color)
            c.setAlpha(int(round(44 * self._ambient_glow_strength)))
            c_end = QColor(c)
            c_end.setAlpha(0)
            glow.setColorAt(0.0, c)
            glow.setColorAt(1.0, c_end)
            painter.fillRect(inset, glow)

        # 4. Top-edge caustic refraction highlight (subtle liquid sheen)
        sheen = QLinearGradient(0.0, inset.top(), 0.0, inset.top() + inset.height() * 0.34)
        sheen.setColorAt(0.0, QColor(255, 255, 255, 22))
        sheen.setColorAt(0.45, QColor(215, 240, 255, 8))
        sheen.setColorAt(1.0, QColor(255, 255, 255, 0))
        painter.fillRect(inset, sheen)

        # 5. Cached 128x128 frosted micro-grain texture
        painter.save()
        painter.setOpacity(0.028)
        painter.drawTiledPixmap(self.rect(), self._noise)
        painter.restore()

        painter.restore()

        # 6. Razor-thin 1px specular white/cyan gradient rim
        rim = QLinearGradient(inset.left(), inset.top(), inset.right(), inset.bottom())
        if self._accent_rim_color is not None and self._accent_rim_strength > 0.01:
            ac = QColor(self._accent_rim_color)
            ac_hi = QColor(ac)
            ac_hi.setAlpha(int(round(190 * self._accent_rim_strength)))
            ac_lo = QColor(ac)
            ac_lo.setAlpha(int(round(65 * self._accent_rim_strength)))
            rim.setColorAt(0.0, ac_hi)
            rim.setColorAt(0.5, ac_lo)
            rim.setColorAt(1.0, ac_hi)
        else:
            rim.setColorAt(0.00, QColor(255, 255, 255, 50))
            rim.setColorAt(0.28, QColor(196, 236, 255, 24))
            rim.setColorAt(0.68, QColor(255, 255, 255, 10))
            rim.setColorAt(1.00, QColor(255, 255, 255, 28))

        painter.setPen(QPen(rim, 1.0))
        painter.setBrush(Qt.BrushStyle.NoBrush)
        painter.drawPath(clip)

    def paintEvent(self, event) -> None:
        painter = QPainter(self)
        self.paint_glass_surface(painter)
        painter.end()


__all__ = [
    "TOKENS",
    "LiquidGlassPanel",
    "apply_overlay_win11_glass",
    "apply_panel_liquid_glass",
    "liquid_qss",
    "make_font",
    "make_glass_noise_tile",
    "mono_font_family",
    "ui_font_family",
]
