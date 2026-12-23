"""Minimal vector stroke icons (Lucide / SF-Symbol aesthetic) for Aether UI.

All icons are pure 24x24 inline SVG paths rendered on demand via `QSvgRenderer`
at exact HiDPI scale with LRU caching — zero external asset files required.
"""

from __future__ import annotations

from functools import lru_cache

from PySide6.QtCore import QByteArray, Qt
from PySide6.QtGui import QColor, QIcon, QPainter, QPixmap
from PySide6.QtSvg import QSvgRenderer

# ---------------------------------------------------------------------------
# Minimal Monochrome Stroke SVG Paths (24x24 viewBox, stroke-width 1.7)
# ---------------------------------------------------------------------------

ICONS: dict[str, str] = {
    "cursor": (
        '<path d="M5 3.5l6.4 17 2.4-6.2 6.2-2.4L5 3.5z"/>'
    ),
    "cursor_filled": (
        '<path d="M5 3.5l6.4 17 2.4-6.2 6.2-2.4L5 3.5z" fill="currentColor"/>'
    ),
    "arrow_up": (
        '<line x1="12" y1="18.5" x2="12" y2="5.5"/>'
        '<polyline points="6.5 11 12 5.5 17.5 11"/>'
    ),
    "stop": (
        '<rect x="6.5" y="6.5" width="11" height="11" rx="2.2" fill="currentColor"/>'
    ),
    "pause": (
        '<rect x="6.5" y="5" width="3.6" height="14" rx="1.2"/>'
        '<rect x="13.9" y="5" width="3.6" height="14" rx="1.2"/>'
    ),
    "play": (
        '<polygon points="7.5 5 19 12 7.5 19 7.5 5"/>'
    ),
    "settings": (
        '<line x1="4" y1="7" x2="20" y2="7"/>'
        '<line x1="4" y1="12" x2="20" y2="12"/>'
        '<line x1="4" y1="17" x2="20" y2="17"/>'
        '<circle cx="9" cy="7" r="2" fill="#0E1016"/>'
        '<circle cx="15" cy="12" r="2" fill="#0E1016"/>'
        '<circle cx="11" cy="17" r="2" fill="#0E1016"/>'
    ),
    "sliders": (
        '<line x1="4" y1="7" x2="20" y2="7"/>'
        '<line x1="4" y1="12" x2="20" y2="12"/>'
        '<line x1="4" y1="17" x2="20" y2="17"/>'
        '<circle cx="9" cy="7" r="2" fill="#0E1016"/>'
        '<circle cx="15" cy="12" r="2" fill="#0E1016"/>'
        '<circle cx="11" cy="17" r="2" fill="#0E1016"/>'
    ),
    "shield": (
        '<path d="M12 3.2l6.8 2.8v5.4c0 4.5-2.9 7.7-6.8 9.4-3.9-1.7-6.8-4.9-6.8-9.4V6L12 3.2z"/>'
        '<path d="M9.2 12.2l1.9 1.9 3.8-4"/>'
    ),
    "shield_alert": (
        '<path d="M12 3.2l6.8 2.8v5.4c0 4.5-2.9 7.7-6.8 9.4-3.9-1.7-6.8-4.9-6.8-9.4V6L12 3.2z"/>'
        '<line x1="12" y1="8.5" x2="12" y2="12.8"/>'
        '<circle cx="12" cy="15.8" r="0.6" fill="currentColor"/>'
    ),
    "x": (
        '<line x1="6.5" y1="6.5" x2="17.5" y2="17.5"/>'
        '<line x1="17.5" y1="6.5" x2="6.5" y2="17.5"/>'
    ),
    "minus": (
        '<line x1="5.5" y1="12" x2="18.5" y2="12"/>'
    ),
    "key": (
        '<circle cx="8" cy="14" r="3.8"/>'
        '<path d="M10.8 11.2l8.2-8.2"/>'
        '<path d="M16.2 5.8l2 2"/>'
        '<path d="M13.8 8.2l2 2"/>'
    ),
    "check": (
        '<polyline points="5 12.5 9.8 17.3 19 7"/>'
    ),
    "plus": (
        '<line x1="12" y1="5.5" x2="12" y2="18.5"/>'
        '<line x1="5.5" y1="12" x2="18.5" y2="12"/>'
    ),
    "chat": (
        '<path d="M5 6.5A2.5 2.5 0 0 1 7.5 4h9A2.5 2.5 0 0 1 19 6.5v7A2.5 2.5 0 0 1 16.5 16H10l-4 3.5V16H7.5A2.5 2.5 0 0 1 5 13.5v-7z"/>'
    ),
    "trash": (
        '<polyline points="4.5 7 19.5 7"/>'
        '<path d="M9 7V5c0-.5.4-.9.9-.9h4.2c.5 0 .9.4.9.9v2"/>'
        '<path d="M6.8 7l.9 11.8c.1.9.8 1.7 1.8 1.7h5c1 0 1.7-.8 1.8-1.7L17.2 7"/>'
    ),
    "layers": (
        '<polygon points="12 3.5 3.5 8.2 12 12.8 20.5 8.2 12 3.5"/>'
        '<polyline points="3.5 12.5 12 17.2 20.5 12.5"/>'
        '<polyline points="3.5 16.8 12 21.5 20.5 16.8"/>'
    ),
    "music": (
        '<path d="M9 17.5V6.5l9.5-2v11"/>'
        '<circle cx="6.8" cy="17.5" r="2.2"/>'
        '<circle cx="16.3" cy="15.5" r="2.2"/>'
    ),
    "chevron_down": (
        '<polyline points="6 9 12 15 18 9"/>'
    ),
    "chevron_up": (
        '<polyline points="6 15 12 9 18 15"/>'
    ),
    "command": (
        '<path d="M18 3.5a2.8 2.8 0 0 0-2.8 2.8v11.4a2.8 2.8 0 1 0 2.8-2.8H6a2.8 2.8 0 1 0 2.8 2.8V6.3A2.8 2.8 0 1 0 6 9.1h12a2.8 2.8 0 0 0 0-5.6z"/>'
    ),
}


def build_svg_xml(name: str, color: str = "#F4F5F7", stroke_width: float = 1.7) -> bytes:
    """Wrap an icon path body in a crisp 24x24 SVG document."""
    body = ICONS.get(name, ICONS["cursor"])
    xml = (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" '
        f'fill="none" stroke="{color}" stroke-width="{stroke_width}" '
        f'stroke-linecap="round" stroke-linejoin="round">'
        f"{body}</svg>"
    )
    return xml.replace("currentColor", color).encode("utf-8")


@lru_cache(maxsize=256)
def render_svg_pixmap(
    name: str,
    size: int = 18,
    color: str = "#F4F5F7",
    dpr: float = 1.0,
    stroke_width: float = 1.7,
) -> QPixmap:
    """Render an inline SVG icon cleanly into a HiDPI QPixmap."""
    scale = max(1.0, float(dpr))
    phys = max(1, int(round(size * scale)))
    pm = QPixmap(phys, phys)
    pm.fill(Qt.GlobalColor.transparent)

    renderer = QSvgRenderer(QByteArray(build_svg_xml(name, color=color, stroke_width=stroke_width)))
    painter = QPainter(pm)
    painter.setRenderHint(QPainter.RenderHint.Antialiasing, True)
    renderer.render(painter)
    painter.end()

    pm.setDevicePixelRatio(scale)
    return pm


def make_icon(
    name: str,
    size: int = 18,
    color: str = "#F4F5F7",
    dpr: float = 1.0,
    stroke_width: float = 1.7,
) -> QIcon:
    """Create a QIcon backed by a crisp cached SVG QPixmap."""
    return QIcon(render_svg_pixmap(name, size=size, color=color, dpr=dpr, stroke_width=stroke_width))


def tint_color_hex(color: str | QColor) -> str:
    return color.name() if isinstance(color, QColor) else str(color)


__all__ = [
    "ICONS",
    "build_svg_xml",
    "make_icon",
    "render_svg_pixmap",
    "tint_color_hex",
]
