"""Crisp inline SVG icons (Lucide / Fluent minimal stroke style) for Aether UI.

All icons are pure 24x24 inline vector paths rendered on demand via `QSvgRenderer`
at exact HiDPI scale with LRU caching — zero external asset files required.
"""

from __future__ import annotations

from functools import lru_cache

from PySide6.QtCore import QByteArray, Qt
from PySide6.QtGui import QColor, QIcon, QPainter, QPixmap
from PySide6.QtSvg import QSvgRenderer

# ---------------------------------------------------------------------------
# Inline Minimal Stroke SVG Bodies (24x24 viewBox, stroke-width 1.75)
# ---------------------------------------------------------------------------

ICONS: dict[str, str] = {
    "cursor": (
        '<path d="M4.5 3.5l6.8 17.2 2.5-6.4 6.4-2.5L4.5 3.5z"/>'
    ),
    "cursor_filled": (
        '<path d="M4.5 3.5l6.8 17.2 2.5-6.4 6.4-2.5L4.5 3.5z" fill="currentColor"/>'
    ),
    "play": (
        '<polygon points="7 4.5 19.5 12 7 19.5 7 4.5"/>'
    ),
    "pause": (
        '<rect x="6.5" y="4.5" width="3.8" height="15" rx="1.2"/>'
        '<rect x="13.7" y="4.5" width="3.8" height="15" rx="1.2"/>'
    ),
    "stop": (
        '<rect x="6" y="6" width="12" height="12" rx="2.4"/>'
    ),
    "settings": (
        '<line x1="4" y1="7" x2="20" y2="7"/>'
        '<line x1="4" y1="12" x2="20" y2="12"/>'
        '<line x1="4" y1="17" x2="20" y2="17"/>'
        '<circle cx="9" cy="7" r="2" fill="#10131A"/>'
        '<circle cx="15" cy="12" r="2" fill="#10131A"/>'
        '<circle cx="11" cy="17" r="2" fill="#10131A"/>'
    ),
    "sliders": (
        '<line x1="4" y1="7" x2="20" y2="7"/>'
        '<line x1="4" y1="12" x2="20" y2="12"/>'
        '<line x1="4" y1="17" x2="20" y2="17"/>'
        '<circle cx="9" cy="7" r="2" fill="#10131A"/>'
        '<circle cx="15" cy="12" r="2" fill="#10131A"/>'
        '<circle cx="11" cy="17" r="2" fill="#10131A"/>'
    ),
    "sparkles": (
        '<path d="M12 3l1.7 5.3L19 10l-5.3 1.7L12 17l-1.7-5.3L5 10l5.3-1.7L12 3z"/>'
        '<path d="M18.5 3.5l.6 1.9 1.9.6-1.9.6-.6 1.9-.6-1.9-1.9-.6 1.9-.6.6-1.9z"/>'
    ),
    "brain": (
        '<path d="M9.5 4.5a3 3 0 0 0-3 3c0 .4.1.8.2 1.1A3 3 0 0 0 5 11.4c0 1 .5 2 1.3 2.5A3 3 0 0 0 9 18.5h1V4.5h-.5z"/>'
        '<path d="M14.5 4.5a3 3 0 0 1 3 3c0 .4-.1.8-.2 1.1a3 3 0 0 1 1.7 2.8c0 1-.5 2-1.3 2.5a3 3 0 0 1-2.7 4.6h-1V4.5h.5z"/>'
    ),
    "shield": (
        '<path d="M12 3l7 3v5.5c0 4.6-3 7.9-7 9.5-4-1.6-7-4.9-7-9.5V6l7-3z"/>'
        '<path d="M9.2 12.2l1.9 1.9 3.8-4"/>'
    ),
    "shield_alert": (
        '<path d="M12 3l7 3v5.5c0 4.6-3 7.9-7 9.5-4-1.6-7-4.9-7-9.5V6l7-3z"/>'
        '<line x1="12" y1="8.5" x2="12" y2="12.8"/>'
        '<circle cx="12" cy="15.8" r="0.6" fill="currentColor"/>'
    ),
    "music": (
        '<path d="M9 18V6.5l10-2V16"/>'
        '<circle cx="6.5" cy="18" r="2.5"/>'
        '<circle cx="16.5" cy="16" r="2.5"/>'
    ),
    "plus": (
        '<line x1="12" y1="5" x2="12" y2="19"/>'
        '<line x1="5" y1="12" x2="19" y2="12"/>'
    ),
    "key": (
        '<circle cx="8" cy="14" r="4"/>'
        '<path d="M11 11l8.5-8.5"/>'
        '<path d="M16.5 5.5l2 2"/>'
        '<path d="M14 8l2 2"/>'
    ),
    "check": (
        '<polyline points="5 12.5 9.8 17.3 19 7"/>'
    ),
    "x": (
        '<line x1="6" y1="6" x2="18" y2="18"/>'
        '<line x1="18" y1="6" x2="6" y2="18"/>'
    ),
    "arrow_up": (
        '<line x1="12" y1="18" x2="12" y2="6"/>'
        '<polyline points="7 11 12 6 17 11"/>'
    ),
    "chevron_down": (
        '<polyline points="6 9 12 15 18 9"/>'
    ),
    "chevron_up": (
        '<polyline points="6 15 12 9 18 15"/>'
    ),
    "trash": (
        '<polyline points="4 7 20 7"/>'
        '<path d="M9 7V4.8c0-.4.4-.8.8-.8h4.4c.4 0 .8.4.8.8V7"/>'
        '<path d="M6.5 7l1 12.2c.1.9.8 1.8 1.8 1.8h5.4c1 0 1.7-.9 1.8-1.8l1-12.2"/>'
    ),
    "zap": (
        '<polygon points="13 2.5 4.5 13.5 11.5 13.5 10.5 21.5 19.5 10.5 12.5 10.5 13 2.5"/>'
    ),
    "layers": (
        '<polygon points="12 3 3 8 12 13 21 8 12 3"/>'
        '<polyline points="3 12.5 12 17.5 21 12.5"/>'
        '<polyline points="3 17 12 22 21 17"/>'
    ),
    "command": (
        '<path d="M18 3a3 3 0 0 0-3 3v12a3 3 0 0 0 3 3 3 3 0 0 0 3-3 3 3 0 0 0-3-3H6a3 3 0 0 0-3 3 3 3 0 0 0 3 3 3 3 0 0 0 3-3V6a3 3 0 0 0-3-3 3 3 0 0 0-3 3 3 3 0 0 0 3 3h12a3 3 0 0 0 3-3 3 3 0 0 0-3-3z"/>'
    ),
}


def build_svg_xml(name: str, color: str = "#F4F6FA", stroke_width: float = 1.75) -> bytes:
    """Wrap an icon path body in a crisp 24x24 SVG document."""
    body = ICONS.get(name, ICONS["sparkles"])
    xml = (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" '
        f'fill="none" stroke="{color}" stroke-width="{stroke_width}" '
        f'stroke-linecap="round" stroke-linejoin="round">'
        f"{body}</svg>"
    )
    return xml.replace('currentColor', color).encode("utf-8")


@lru_cache(maxsize=256)
def render_svg_pixmap(
    name: str,
    size: int = 18,
    color: str = "#F4F6FA",
    dpr: float = 1.0,
    stroke_width: float = 1.75,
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
    color: str = "#F4F6FA",
    dpr: float = 1.0,
    stroke_width: float = 1.75,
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
