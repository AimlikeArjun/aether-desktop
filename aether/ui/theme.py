"""Obsidian liquid translucent glass theme tokens, typography, noise, and base panel.

Refined Apple VisionOS / Raycast / Linear restraint:
- Deep monochrome obsidian liquid glass (`rgba(14, 16, 22, 0.78)`), razor-thin `1px`
  specular white glass border (`rgba(255, 255, 255, 0.13)`), and subtle top sheen.
- Zero cluttered neon glow or AI-slop chrome.
- Click-through overlays (`apply_overlay_win11_glass`) ALWAYS pair
  `Qt.WA_TranslucentBackground` with `make_click_through_overlay(hwnd)`
  (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`)
  so Windows 11 passes 100% of clicks and scroll-wheel events cleanly through.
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
# Design Tokens — Monochrome Obsidian Liquid Glass
# ---------------------------------------------------------------------------

TOKENS: dict[str, Any] = {
    # Surfaces
    "glass.base_rgb": (14, 16, 22),           # #0E1016
    "glass.base_alpha": 199,                  # ~0.78 opacity
    "glass.elevated_rgb": (20, 22, 30),       # #14161E
    "glass.elevated_alpha": 218,              # ~0.85 opacity
    "glass.pill_rgb": (14, 16, 22),           # #0E1016
    "glass.pill_alpha": 226,                  # ~0.89 opacity
    "glass.input": "rgba(255, 255, 255, 0.045)",
    "glass.input_hover": "rgba(255, 255, 255, 0.075)",
    "glass.input_focus": "rgba(255, 255, 255, 0.09)",
    "glass.well": "rgba(255, 255, 255, 0.035)",
    "glass.divider": "rgba(255, 255, 255, 0.075)",
    # Specular rims & top sheen (pure crisp white glass, no neon)
    "glass.rim.top": QColor(255, 255, 255, 42),        # subtle top specular catch
    "glass.rim.mid": QColor(255, 255, 255, 24),        # clean 1px glass edge
    "glass.rim.bottom": QColor(255, 255, 255, 18),     # soft lower edge
    "glass.caustic.top": QColor(255, 255, 255, 16),    # whisper-thin top sheen
    "glass.caustic.bottom": QColor(255, 255, 255, 0),
    # Typography colors (clean monochrome hierarchy)
    "text.primary": "#F4F5F7",
    "text.secondary": "#9A9FA8",
    "text.muted": "#626873",
    # Restrained semantic accents (used sparingly for active state only)
    "accent.primary": "#E5E7EB",              # Crisp silver-white primary
    "accent.active": "#5AC8FA",               # Subtle ice tint for live indicator
    "accent.violet": "#A78BFA",               # Planning/auditor accent
    "state.success": "#34D399",               # Clean emerald
    "state.yield": "#F59E0B",                 # Clean amber
    "state.danger": "#EF4444",                # Crisp stop red
    # DWM backdrop constants (matching dwmapi.h)
    "dwm.mica": 2,
    "dwm.acrylic": 3,
    "dwm.tabbed": 4,
    "dwm.tint_abgr": 0xC716100E,              # ~78% alpha #0E1016 in ABGR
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
                "SF Pro Text",
                "Segoe UI",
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
                "SF Mono",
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
    """Generate and cache a subtle tileable monochrome frosted-glass grain QPixmap."""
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
# Safe Windows 11 DWM & Click-Through Integration Bridge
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
    tint_abgr: int = 0xC716100E,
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
    """Enforce 100% click-through & scroll-through on a Windows 11 overlay HWND.

    Pairs `Qt.WA_TranslucentBackground` with `dwm.make_click_through_overlay(hwnd)`
    (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`)
    so mouse clicks and scroll wheel events ALWAYS pass through natively to Windows 11 apps.
    Capture exclusion (`WDA_EXCLUDEFROMCAPTURE`) is applied strictly best-effort.
    """
    if sys.platform != "win32" or not hwnd:
        return False
    dwm = _import_dwm()
    if dwm is None:
        return False

    ok = False
    try:
        if hasattr(dwm, "make_click_through_overlay"):
            try:
                ok = bool(dwm.make_click_through_overlay(hwnd, exclude_capture=exclude_capture))
            except TypeError:
                ok = bool(dwm.make_click_through_overlay(hwnd))
                if exclude_capture and hasattr(dwm, "exclude_from_capture"):
                    try:
                        dwm.exclude_from_capture(hwnd)
                    except Exception:
                        pass
        elif hasattr(dwm, "configure_overlay_window"):
            ok = bool(
                dwm.configure_overlay_window(
                    hwnd,
                    click_through=True,
                    exclude_from_capture=exclude_capture,
                    no_activate=True,
                )
            )
    except Exception:
        ok = False
    return ok


# ---------------------------------------------------------------------------
# Shared QSS Helpers (Monochrome Obsidian Liquid Controls)
# ---------------------------------------------------------------------------


def liquid_qss() -> str:
    """Return shared ultra-minimal dark obsidian glass stylesheet for child widgets."""
    family = ui_font_family()
    mono = mono_font_family()
    return f"""
    QWidget {{
        color: #F4F5F7;
        font-family: "{family}", "Inter", "Segoe UI", sans-serif;
        font-size: 13px;
        selection-background-color: rgba(255, 255, 255, 0.22);
        selection-color: #FFFFFF;
    }}
    QLabel {{
        background: transparent;
        border: none;
    }}
    QLineEdit, QPlainTextEdit {{
        background: rgba(255, 255, 255, 0.045);
        border: 1px solid rgba(255, 255, 255, 0.10);
        border-radius: 10px;
        padding: 7px 11px;
        color: #F4F5F7;
    }}
    QLineEdit:focus, QPlainTextEdit:focus {{
        background: rgba(255, 255, 255, 0.075);
        border: 1px solid rgba(255, 255, 255, 0.28);
    }}
    QPushButton {{
        background: rgba(255, 255, 255, 0.06);
        border: 1px solid rgba(255, 255, 255, 0.11);
        border-radius: 9px;
        padding: 6px 13px;
        color: #E5E7EB;
        font-weight: 500;
    }}
    QPushButton:hover {{
        background: rgba(255, 255, 255, 0.11);
        border-color: rgba(255, 255, 255, 0.20);
        color: #FFFFFF;
    }}
    QPushButton:pressed {{
        background: rgba(255, 255, 255, 0.04);
    }}
    QPushButton:disabled {{
        color: #626873;
        background: rgba(255, 255, 255, 0.025);
        border-color: rgba(255, 255, 255, 0.05);
    }}
    QPushButton[variant="primary"] {{
        background: rgba(244, 245, 247, 0.92);
        border: 1px solid rgba(255, 255, 255, 0.96);
        color: #0E1016;
        font-weight: 600;
    }}
    QPushButton[variant="primary"]:hover {{
        background: #FFFFFF;
        border-color: #FFFFFF;
        color: #0E1016;
    }}
    QPushButton[variant="primary"]:pressed {{
        background: rgba(226, 232, 240, 0.85);
    }}
    QPushButton[variant="danger"] {{
        background: rgba(239, 68, 68, 0.18);
        border: 1px solid rgba(239, 68, 68, 0.42);
        color: #FCA5A5;
        font-weight: 600;
    }}
    QPushButton[variant="danger"]:hover {{
        background: rgba(239, 68, 68, 0.28);
        border-color: rgba(239, 68, 68, 0.65);
        color: #FEE2E2;
    }}
    QPushButton[variant="ghost"] {{
        background: transparent;
        border: 1px solid transparent;
        color: #9A9FA8;
        padding: 4px 8px;
    }}
    QPushButton[variant="ghost"]:hover {{
        background: rgba(255, 255, 255, 0.08);
        color: #F4F5F7;
    }}
    QCheckBox {{
        spacing: 8px;
        color: #E5E7EB;
    }}
    QCheckBox::indicator {{
        width: 15px;
        height: 15px;
        border-radius: 5px;
        border: 1px solid rgba(255, 255, 255, 0.22);
        background: rgba(255, 255, 255, 0.04);
    }}
    QCheckBox::indicator:checked {{
        border-color: rgba(244, 245, 247, 0.92);
        background: rgba(244, 245, 247, 0.92);
    }}
    QSlider::groove:horizontal {{
        height: 4px;
        border-radius: 2px;
        background: rgba(255, 255, 255, 0.12);
    }}
    QSlider::sub-page:horizontal {{
        height: 4px;
        border-radius: 2px;
        background: rgba(244, 245, 247, 0.78);
    }}
    QSlider::handle:horizontal {{
        width: 14px;
        height: 14px;
        margin: -5px 0;
        border-radius: 7px;
        background: #F4F5F7;
        border: 1px solid rgba(14, 16, 22, 0.65);
    }}
    QMenu {{
        background: rgba(16, 18, 24, 0.96);
        border: 1px solid rgba(255, 255, 255, 0.14);
        border-radius: 11px;
        padding: 5px;
        color: #F4F5F7;
    }}
    QMenu::item {{
        padding: 6px 14px;
        border-radius: 7px;
        background: transparent;
    }}
    QMenu::item:selected {{
        background: rgba(255, 255, 255, 0.10);
        color: #FFFFFF;
    }}
    QMenu::separator {{
        height: 1px;
        background: rgba(255, 255, 255, 0.08);
        margin: 4px 8px;
    }}
    QScrollArea {{
        background: transparent;
        border: none;
    }}
    QScrollBar:vertical {{
        background: transparent;
        width: 5px;
        margin: 2px 0;
    }}
    QScrollBar::handle:vertical {{
        background: rgba(255, 255, 255, 0.16);
        border-radius: 2px;
        min-height: 22px;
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
    """Frameless Windows 11 monochrome obsidian liquid-glass base widget.

    Pairs native Win11 DWM Acrylic backdrop with a restrained dark obsidian fill
    (`rgba(14, 16, 22, 0.78)`), subtle top specular sheen, faint micro-grain, and
    razor-thin `1px` specular white border (`rgba(255, 255, 255, 0.13)`).
    """

    def __init__(
        self,
        *,
        radius: float = 20.0,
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
        self._glass_opacity = max(0.45, min(1.0, float(opacity)))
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
            self.setAttribute(Qt.WidgetAttribute.WA_NoSystemBackground, True)
            self.setAttribute(Qt.WidgetAttribute.WA_OpaquePaintEvent, False)
        else:
            self.setAttribute(Qt.WidgetAttribute.WA_TranslucentBackground, True)

        self.setStyleSheet(liquid_qss())

    # -- Appearance controls ------------------------------------------------

    def set_glass_opacity(self, opacity: float) -> None:
        self._glass_opacity = max(0.45, min(1.0, float(opacity)))
        self.update()

    def set_accent_rim(self, color: QColor | str | None, strength: float = 0.0) -> None:
        """Temporarily tint the 1px specular rim (e.g. kill pulse or safety review)."""
        self._accent_rim_color = QColor(color) if color is not None else None
        self._accent_rim_strength = max(0.0, min(1.0, float(strength)))
        self.update()

    def set_ambient_glow(self, color: QColor | str | None, strength: float = 0.0) -> None:
        """Render a whisper-subtle internal tint for critical alerts only."""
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

    # -- Smooth window dragging ---------------------------------------------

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
        """Paint the restrained obsidian translucent liquid-glass surface."""
        r = rect if rect is not None else QRectF(self.rect())
        if r.width() <= 1.0 or r.height() <= 1.0:
            return

        painter.setRenderHint(QPainter.RenderHint.Antialiasing, True)

        # 1. Clear backing store to alpha=0 so DWM Acrylic composites cleanly
        painter.setCompositionMode(QPainter.CompositionMode.CompositionMode_Clear)
        painter.fillRect(r, Qt.GlobalColor.transparent)
        painter.setCompositionMode(QPainter.CompositionMode.CompositionMode_SourceOver)

        inset = r.adjusted(0.5, 0.5, -0.5, -0.5)
        rad = min(self._radius, inset.width() * 0.5, inset.height() * 0.5)
        clip = QPainterPath()
        clip.addRoundedRect(inset, rad, rad)

        painter.save()
        painter.setClipPath(clip)

        # 2. Dark obsidian liquid translucency — rgba(14, 16, 22, 0.78) nominal
        top_alpha = int(round(199 * self._glass_opacity))
        bot_alpha = int(round(218 * self._glass_opacity))
        body_grad = QLinearGradient(inset.left(), inset.top(), inset.left(), inset.bottom())
        body_grad.setColorAt(0.0, QColor(17, 19, 26, top_alpha))
        body_grad.setColorAt(0.5, QColor(14, 16, 22, top_alpha + 8))
        body_grad.setColorAt(1.0, QColor(11, 13, 18, min(242, bot_alpha)))
        painter.fillPath(clip, body_grad)

        # 3. Very subtle optional semantic tint (e.g. crimson review modal only)
        if self._ambient_glow_color is not None and self._ambient_glow_strength > 0.01:
            glow = QRadialGradient(
                inset.center().x(),
                inset.top() + inset.height() * 0.15,
                max(inset.width(), inset.height()) * 0.65,
            )
            c = QColor(self._ambient_glow_color)
            c.setAlpha(int(round(24 * self._ambient_glow_strength)))
            c_end = QColor(c)
            c_end.setAlpha(0)
            glow.setColorAt(0.0, c)
            glow.setColorAt(1.0, c_end)
            painter.fillRect(inset, glow)

        # 4. Subtle top specular sheen (refined liquid glass refraction)
        sheen = QLinearGradient(0.0, inset.top(), 0.0, inset.top() + min(52.0, inset.height() * 0.30))
        sheen.setColorAt(0.0, QColor(255, 255, 255, 16))
        sheen.setColorAt(0.5, QColor(255, 255, 255, 4))
        sheen.setColorAt(1.0, QColor(255, 255, 255, 0))
        painter.fillRect(inset, sheen)

        # 5. Whisper-fine frosted micro-grain texture
        painter.save()
        painter.setOpacity(0.020)
        painter.drawTiledPixmap(self.rect(), self._noise)
        painter.restore()

        painter.restore()

        # 6. Razor-thin 1px specular white glass border (rgba(255,255,255,0.13))
        if self._accent_rim_color is not None and self._accent_rim_strength > 0.01:
            rim = QLinearGradient(inset.left(), inset.top(), inset.right(), inset.bottom())
            ac = QColor(self._accent_rim_color)
            ac_hi = QColor(ac)
            ac_hi.setAlpha(int(round(175 * self._accent_rim_strength)))
            ac_lo = QColor(ac)
            ac_lo.setAlpha(int(round(60 * self._accent_rim_strength)))
            rim.setColorAt(0.0, ac_hi)
            rim.setColorAt(0.5, ac_lo)
            rim.setColorAt(1.0, ac_hi)
            painter.setPen(QPen(rim, 1.0))
        else:
            rim = QLinearGradient(inset.left(), inset.top(), inset.left(), inset.bottom())
            rim.setColorAt(0.00, QColor(255, 255, 255, 46))   # ~0.18 crisp top specular
            rim.setColorAt(0.25, QColor(255, 255, 255, 33))   # ~0.13 standard specular
            rim.setColorAt(1.00, QColor(255, 255, 255, 22))   # ~0.09 clean base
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
