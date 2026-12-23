"""Full-screen click-through 60fps multi-cursor canvas & annotation overlay.

Critical Windows 11 click/scroll pass-through invariants:
1. ALWAYS uses `Qt.WidgetAttribute.WA_TranslucentBackground` (including on `win32`)
   paired with `apply_overlay_win11_glass(hwnd)` (`make_click_through_overlay` setting
   `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`)
   re-applied on every `showEvent`. This guarantees 100% native click-through AND
   scroll-wheel pass-through across all Windows 11 apps.
2. AUTO-HIDE WHEN IDLE/STOPPED: Whenever every cursor is `DOCKED` and no ripples,
   annotations, or kill-flash remain, `MultiCursorOverlay` automatically calls
   `self.hide()` and stops its 60fps timer (0% CPU, zero window over the desktop).
   The instant any cursor launches or an annotation appears, it calls `self.show()`
   with `WA_ShowWithoutActivating`.
"""

from __future__ import annotations

import math
import sys
import time
from dataclasses import dataclass
from typing import Callable

from PySide6.QtCore import (
    QElapsedTimer,
    QObject,
    QPointF,
    QRectF,
    Qt,
    QTimer,
)
from PySide6.QtGui import (
    QColor,
    QFont,
    QFontMetricsF,
    QGuiApplication,
    QLinearGradient,
    QPainter,
    QPainterPath,
    QPen,
    QScreen,
)
from PySide6.QtWidgets import QWidget

from aether.models import AnnotationMark, CursorRole, CursorSnapshot, CursorState
from aether.ui.physics import ClickRipple, CursorPhysicsEngine, CursorVisualState
from aether.ui.theme import TOKENS, apply_overlay_win11_glass, make_font


@dataclass
class _ActiveAnnotation:
    mark: AnnotationMark
    created_monotonic: float

    def age_ms(self, now: float) -> float:
        return (now - self.created_monotonic) * 1000.0

    def is_expired(self, now: float) -> bool:
        return self.age_ms(now) >= float(self.mark.ttl_ms)

    def opacity(self, now: float) -> float:
        age = self.age_ms(now)
        ttl = float(max(100, self.mark.ttl_ms))
        if age <= 0.0:
            return 0.0
        fade_in = min(1.0, age / 120.0)
        remaining = ttl - age
        fade_out = min(1.0, max(0.0, remaining / 300.0))
        return fade_in * fade_out


class MultiCursorOverlay(QWidget):
    """Per-screen full-screen 100% click/scroll-through 60fps cursor canvas."""

    def __init__(
        self,
        *,
        screen: QScreen | None = None,
        physics: CursorPhysicsEngine | None = None,
        dock_slot_provider: Callable[[int], tuple[float, float]] | None = None,
        show_top_pill: bool = True,
        parent: QWidget | None = None,
    ) -> None:
        super().__init__(parent)
        self.setObjectName("MultiCursorOverlay")

        self._screen = screen or QGuiApplication.primaryScreen()
        self._physics = physics if physics is not None else CursorPhysicsEngine()
        self._owns_physics = physics is None
        self._dock_slot_provider = dock_slot_provider
        self._show_top_pill = show_top_pill

        self._annotations: list[_ActiveAnnotation] = []
        self._run_state: str = "idle"
        self._status_detail: str = ""

        # Cached crisp fonts (zero per-frame allocations)
        self._pill_name_font = make_font(11, QFont.Weight.DemiBold)
        self._pill_status_font = make_font(11, QFont.Weight.Normal)
        self._top_pill_font = make_font(11, QFont.Weight.Medium)
        self._callout_font = make_font(12, QFont.Weight.Medium)

        # Frameless topmost click/scroll-through non-activating overlay
        self.setWindowFlags(
            Qt.WindowType.FramelessWindowHint
            | Qt.WindowType.WindowStaysOnTopHint
            | Qt.WindowType.Tool
            | Qt.WindowType.WindowTransparentForInput
            | Qt.WindowType.WindowDoesNotAcceptFocus
        )
        # ALWAYS use WA_TranslucentBackground (including Win11) + Win32 WS_EX_LAYERED|WS_EX_TRANSPARENT
        self.setAttribute(Qt.WidgetAttribute.WA_TranslucentBackground, True)
        self.setAttribute(Qt.WidgetAttribute.WA_TransparentForMouseEvents, True)
        self.setAttribute(Qt.WidgetAttribute.WA_ShowWithoutActivating, True)

        # 60fps PreciseTimer — sleeps & auto-hides window when idle (0% CPU)
        self._elapsed = QElapsedTimer()
        self._timer = QTimer(self)
        self._timer.setTimerType(Qt.TimerType.PreciseTimer)
        self._timer.setInterval(16)
        self._timer.timeout.connect(self._on_frame)

        self.sync_to_screen()
        self.hide()

    # -- Configuration & Public API -----------------------------------------

    @property
    def physics(self) -> CursorPhysicsEngine:
        return self._physics

    def has_annotations(self) -> bool:
        return bool(self._annotations)

    def has_visual_content(self) -> bool:
        """True iff any cursor, ripple, annotation, or kill-flash needs rendering."""
        return (
            self._physics.has_active_cursors()
            or bool(self._physics.ripples)
            or bool(self._annotations)
            or self._physics.kill_flash_progress >= 0.0
        )

    def set_dock_slot_provider(
        self, provider: Callable[[int], tuple[float, float]] | None
    ) -> None:
        self._dock_slot_provider = provider

    def sync_to_screen(self) -> None:
        target = self._screen or QGuiApplication.primaryScreen()
        if target is not None:
            self.setGeometry(target.geometry())
        else:
            self.setGeometry(0, 0, 1920, 1080)

    def sync_visibility(self) -> None:
        """Auto-show on active cursors/annotations; auto-hide the instant we are idle."""
        if self.has_visual_content():
            if not self.isVisible():
                self.sync_to_screen()
                self.show()
            if self._owns_physics:
                self._wake_timer()
            self.update()
        else:
            if self._timer.isActive():
                self._timer.stop()
            if self.isVisible():
                self.hide()

    def set_status(self, state: str, detail: str = "") -> None:
        self._run_state = (state or "idle").lower()
        self._status_detail = detail or ""
        if self._run_state in ("idle", "stopped", "paused") and not self.has_visual_content():
            if self._timer.isActive():
                self._timer.stop()
            if self.isVisible():
                self.hide()
            return
        self.sync_visibility()

    def update_cursors(
        self,
        snapshots: list[CursorSnapshot],
        dock_anchor: tuple[float, float] | None = None,
    ) -> None:
        """Ingest cursor snapshots; auto-show when active, auto-hide when all docked."""
        slot_fn = self._dock_slot_provider
        if slot_fn is None and dock_anchor is not None:
            ax, ay = float(dock_anchor[0]), float(dock_anchor[1])
            slot_fn = lambda slot: (ax, ay + slot * 34.0)

        if self._owns_physics:
            self._physics.sync_snapshots(snapshots, slot_pos_fn=slot_fn)
        self.sync_visibility()

    def add_annotation(self, mark: AnnotationMark) -> None:
        """Add or replace a minimal visual annotation and reveal the overlay."""
        now = time.monotonic()
        self._annotations = [a for a in self._annotations if a.mark.id != mark.id]
        self._annotations.append(_ActiveAnnotation(mark=mark, created_monotonic=now))
        if not self.isVisible():
            self.sync_to_screen()
            self.show()
        self._wake_timer()
        self.update()

    def clear_annotations(self) -> None:
        self._annotations.clear()
        self.sync_visibility()

    def trigger_kill_flash(self) -> None:
        """Flash brief crimson edge pulse and swiftly recall all cursors to dock."""
        if self._owns_physics:
            self._physics.trigger_kill_flash()
        if not self.isVisible():
            self.sync_to_screen()
            self.show()
        self._wake_timer()
        self.update()

    def force_hide_idle(self) -> None:
        """Immediately stop rendering, clear annotations, and hide the overlay."""
        self._annotations.clear()
        if self._owns_physics:
            self._physics.snap_all_to_dock()
        if self._timer.isActive():
            self._timer.stop()
        if self.isVisible():
            self.hide()

    def is_animating(self) -> bool:
        return self._timer.isActive()

    # -- Win11 Click/Scroll-Through Enforcement -----------------------------

    def showEvent(self, event) -> None:
        super().showEvent(event)
        # Re-apply WS_EX_LAYERED | WS_EX_TRANSPARENT on EVERY showEvent so Qt never
        # drops Win32 click/scroll pass-through across hide()/show() cycles!
        if sys.platform == "win32":
            apply_overlay_win11_glass(int(self.winId()), exclude_capture=True)

    # -- 60fps Loop with Auto-Hide & 0% Idle CPU ----------------------------

    def _wake_timer(self) -> None:
        if not self._timer.isActive():
            self._elapsed.start()
            self._timer.start()

    def _on_frame(self) -> None:
        dt = max(0.001, min(self._elapsed.nsecsElapsed() * 1e-9, 0.05))
        self._elapsed.restart()
        if self._owns_physics:
            self._physics.step(dt, animate_breathing=False)

        now = time.monotonic()
        if self._annotations:
            self._annotations = [a for a in self._annotations if not a.is_expired(now)]

        has_work = self.has_visual_content()

        if has_work:
            self.update()
        else:
            # Auto-hide the instant every cursor is DOCKED and transient effects finish
            self._timer.stop()
            if self.isVisible():
                self.hide()

    # -- Coordinate Conversion (Global Screen -> Local Overlay Widget) ------

    def _to_local(self, gx: float, gy: float) -> QPointF:
        geo = self.geometry()
        return QPointF(gx - geo.left(), gy - geo.top())

    # -- QPainter 60fps Render Pipeline -------------------------------------

    def paintEvent(self, event) -> None:
        painter = QPainter(self)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing, True)
        painter.setRenderHint(QPainter.RenderHint.TextAntialiasing, True)

        # Clear backing store to full alpha=0 every frame
        painter.setCompositionMode(QPainter.CompositionMode.CompositionMode_Clear)
        painter.fillRect(self.rect(), Qt.GlobalColor.transparent)
        painter.setCompositionMode(QPainter.CompositionMode.CompositionMode_SourceOver)

        now = time.monotonic()

        # 1. Visual annotations (underneath cursors)
        for active in self._annotations:
            alpha = active.opacity(now)
            if alpha > 0.01:
                self._paint_annotation(painter, active.mark, alpha, now - active.created_monotonic)

        # 2. Minimal 200ms click ripples
        for ripple in self._physics.ripples:
            self._paint_ripple(painter, ripple)

        # 3. Active (non-docked) cursors
        active_count = 0
        for vis in self._physics.cursors.values():
            if not vis.is_visible_on_overlay:
                continue
            if vis.state != CursorState.RETURNING:
                active_count += 1
            self._paint_cursor(painter, vis)

        # 4. Ultra-minimal top-center pill ONLY while cursors are actively out
        if self._show_top_pill and active_count > 0:
            self._paint_top_status_pill(painter, active_count)

        # 5. Brief crimson edge pulse on Esc x2 kill switch
        kf = self._physics.kill_flash_progress
        if kf >= 0.0:
            self._paint_kill_flash(painter, kf)

        painter.end()

    def _paint_ripple(self, painter: QPainter, ripple: ClickRipple) -> None:
        pt = self._to_local(ripple.x, ripple.y)
        t = max(0.0, min(1.0, ripple.progress))
        ease = 1.0 - (1.0 - t) ** 3
        radius = 4.0 + 20.0 * ease
        stroke_w = max(0.6, 1.8 * (1.0 - t))

        color = QColor(ripple.color_hex)
        color.setAlpha(int(round(185 * (1.0 - t))))

        painter.setPen(QPen(color, stroke_w))
        painter.setBrush(Qt.BrushStyle.NoBrush)
        painter.drawEllipse(pt, radius, radius)

        if t < 0.30:
            core_alpha = int(round(190 * (1.0 - t / 0.30)))
            painter.setPen(Qt.PenStyle.NoPen)
            painter.setBrush(QColor(255, 255, 255, core_alpha))
            painter.drawEllipse(pt, 2.6 * (1.0 - t), 2.6 * (1.0 - t))

    def _paint_cursor(self, painter: QPainter, vis: CursorVisualState) -> None:
        pt = self._to_local(vis.x, vis.y)
        accent = QColor(vis.color_hex)
        base_opacity = max(0.0, min(1.0, vis.opacity))
        if base_opacity <= 0.01:
            return

        # 1. Crisp, whisper-short motion trail during rapid Skydive flights
        if len(vis.trail) >= 2:
            painter.save()
            for i in range(1, len(vis.trail)):
                x0, y0, _ = vis.trail[i - 1]
                x1, y1, age1 = vis.trail[i]
                frac = max(0.0, 1.0 - (age1 / 0.11))
                c = QColor(accent)
                c.setAlpha(int(round(48 * frac * base_opacity)))
                pen = QPen(c, max(0.7, 2.0 * frac), Qt.PenStyle.SolidLine, Qt.PenCapStyle.RoundCap)
                painter.setPen(pen)
                painter.drawLine(self._to_local(x0, y0), self._to_local(x1, y1))
            painter.restore()

        # 2. Crisp vector pointer with clean drop shadow & 1.4px white contour
        painter.save()
        painter.setOpacity(base_opacity)
        painter.translate(pt)
        if abs(vis.tilt_deg) > 0.05:
            painter.rotate(vis.tilt_deg)
        if abs(vis.scale - 1.0) > 0.002:
            painter.scale(vis.scale, vis.scale)

        ptr = QPainterPath()
        ptr.moveTo(0.0, 0.0)
        ptr.lineTo(0.0, 17.0)
        ptr.lineTo(4.4, 13.3)
        ptr.lineTo(7.6, 19.0)
        ptr.lineTo(10.0, 17.7)
        ptr.lineTo(7.0, 12.0)
        ptr.lineTo(13.2, 11.4)
        ptr.closeSubpath()

        # Crisp soft drop shadow
        painter.save()
        painter.translate(1.0, 2.0)
        painter.setPen(Qt.PenStyle.NoPen)
        painter.setBrush(QColor(0, 0, 0, 105))
        painter.drawPath(ptr)
        painter.restore()

        grad = QLinearGradient(0.0, 0.0, 11.0, 18.0)
        grad.setColorAt(0.0, QColor(accent).lighter(118))
        grad.setColorAt(0.6, accent)
        grad.setColorAt(1.0, QColor(accent).darker(115))

        painter.setPen(
            QPen(
                QColor(255, 255, 255, 240),
                1.4,
                Qt.PenStyle.SolidLine,
                Qt.PenCapStyle.RoundCap,
                Qt.PenJoinStyle.RoundJoin,
            )
        )
        painter.setBrush(grad)
        painter.drawPath(ptr)
        painter.restore()

        # 3. Clean obsidian label pill beside pointer
        self._paint_cursor_pill(painter, pt, vis, base_opacity)

    def _paint_cursor_pill(
        self,
        painter: QPainter,
        pt: QPointF,
        vis: CursorVisualState,
        opacity: float,
    ) -> None:
        name = vis.name or "Aether"
        status = (vis.status_text or "").strip()
        if len(status) > 30:
            status = status[:29] + "…"

        fm_name = QFontMetricsF(self._pill_name_font)
        fm_status = QFontMetricsF(self._pill_status_font)

        name_w = fm_name.horizontalAdvance(name)
        sep_w = fm_status.horizontalAdvance(" · ") if status else 0.0
        status_w = fm_status.horizontalAdvance(status) if status else 0.0

        dot_space = 12.0
        pad_x = 9.0
        pill_w = pad_x + dot_space + name_w + sep_w + status_w + pad_x
        pill_h = 22.0

        px = pt.x() + 14.0
        py = pt.y() + 16.0
        if px + pill_w > self.width() - 10.0:
            px = max(10.0, pt.x() - pill_w - 8.0)
        if py + pill_h > self.height() - 10.0:
            py = max(10.0, pt.y() - pill_h - 6.0)

        rect = QRectF(px, py, pill_w, pill_h)
        accent = QColor(vis.color_hex)

        painter.save()
        painter.setOpacity(opacity)

        path = QPainterPath()
        path.addRoundedRect(rect, pill_h * 0.5, pill_h * 0.5)
        painter.setBrush(QColor(14, 16, 22, 224))
        painter.setPen(QPen(QColor(255, 255, 255, 40), 1.0))
        painter.drawPath(path)

        dot_center = QPointF(rect.left() + pad_x + 3.0, rect.center().y())
        painter.setPen(Qt.PenStyle.NoPen)
        painter.setBrush(accent)
        painter.drawEllipse(dot_center, 2.8, 2.8)
        if vis.role == CursorRole.AUDITOR:
            ring_c = QColor(accent)
            ring_c.setAlpha(130)
            painter.setPen(QPen(ring_c, 1.0))
            painter.setBrush(Qt.BrushStyle.NoBrush)
            painter.drawEllipse(dot_center, 4.8, 4.8)

        text_x = rect.left() + pad_x + dot_space
        baseline = rect.top() + (pill_h + fm_name.ascent() - fm_name.descent()) * 0.5 - 0.5

        painter.setFont(self._pill_name_font)
        painter.setPen(QColor("#F4F5F7"))
        painter.drawText(QPointF(text_x, baseline), name)

        if status:
            painter.setFont(self._pill_status_font)
            painter.setPen(QColor("#9A9FA8"))
            painter.drawText(QPointF(text_x + name_w, baseline), f" · {status}")

        painter.restore()

    def _paint_annotation(
        self,
        painter: QPainter,
        mark: AnnotationMark,
        alpha: float,
        age_s: float,
    ) -> None:
        accent = QColor(mark.color_hex or TOKENS["accent.active"])
        pt = self._to_local(mark.x, mark.y)

        painter.save()
        painter.setOpacity(alpha)

        if mark.kind == "box":
            w = max(24.0, float(mark.w))
            h = max(24.0, float(mark.h))
            box = QRectF(pt.x(), pt.y(), w, h)
            fill = QColor(accent)
            fill.setAlpha(20)
            rim = QColor(accent)
            rim.setAlpha(200)
            painter.setBrush(fill)
            painter.setPen(QPen(rim, 1.5))
            painter.drawRoundedRect(box, 9.0, 9.0)
            if mark.text:
                self._paint_callout_badge(
                    painter, QPointF(box.left(), max(12.0, box.top() - 30.0)), mark.text, accent
                )

        elif mark.kind == "ring":
            pulse = 1.0 + 0.06 * math.sin(age_s * 7.5)
            r = max(14.0, float(mark.w or 34.0) * 0.5) * pulse
            fill = QColor(accent)
            fill.setAlpha(18)
            rim = QColor(accent)
            rim.setAlpha(210)
            painter.setBrush(fill)
            painter.setPen(QPen(rim, 1.6))
            painter.drawEllipse(pt, r, r)
            if mark.text:
                self._paint_callout_badge(
                    painter, QPointF(pt.x() + r + 8.0, pt.y() - 12.0), mark.text, accent
                )

        elif mark.kind == "arrow":
            start = QPointF(pt.x() - 42.0, pt.y() - 32.0)
            pen = QPen(accent, 1.8, Qt.PenStyle.SolidLine, Qt.PenCapStyle.RoundCap)
            painter.setPen(pen)
            painter.drawLine(start, pt)
            angle = math.atan2(pt.y() - start.y(), pt.x() - start.x())
            head_len = 8.5
            a1 = QPointF(
                pt.x() - head_len * math.cos(angle - 0.52),
                pt.y() - head_len * math.sin(angle - 0.52),
            )
            a2 = QPointF(
                pt.x() - head_len * math.cos(angle + 0.52),
                pt.y() - head_len * math.sin(angle + 0.52),
            )
            painter.drawLine(pt, a1)
            painter.drawLine(pt, a2)
            if mark.text:
                self._paint_callout_badge(
                    painter, QPointF(start.x() - 10.0, start.y() - 28.0), mark.text, accent
                )

        else:  # "callout"
            painter.setPen(Qt.PenStyle.NoPen)
            painter.setBrush(accent)
            painter.drawEllipse(pt, 3.6, 3.6)
            if mark.text:
                self._paint_callout_badge(
                    painter, QPointF(pt.x() + 10.0, pt.y() - 13.0), mark.text, accent
                )

        painter.restore()

    def _paint_callout_badge(
        self,
        painter: QPainter,
        origin: QPointF,
        text: str,
        accent: QColor,
    ) -> None:
        fm = QFontMetricsF(self._callout_font)
        tw = fm.horizontalAdvance(text)
        pad_x = 10.0
        w = tw + pad_x * 2.0
        h = 25.0
        x = max(10.0, min(self.width() - w - 10.0, origin.x()))
        y = max(10.0, min(self.height() - h - 10.0, origin.y()))
        rect = QRectF(x, y, w, h)

        path = QPainterPath()
        path.addRoundedRect(rect, 10.0, 10.0)
        painter.setBrush(QColor(14, 16, 22, 228))
        painter.setPen(QPen(QColor(255, 255, 255, 42), 1.0))
        painter.drawPath(path)

        baseline = rect.top() + (h + fm.ascent() - fm.descent()) * 0.5 - 0.5
        painter.setFont(self._callout_font)
        painter.setPen(QColor("#F4F5F7"))
        painter.drawText(QPointF(rect.left() + pad_x, baseline), text)

    def _paint_top_status_pill(self, painter: QPainter, active_count: int) -> None:
        label = f"Aether · {active_count} active · Esc ×2 to stop"
        dot_color = QColor(TOKENS["accent.active"])

        fm = QFontMetricsF(self._top_pill_font)
        tw = fm.horizontalAdvance(label)
        pill_w = tw + 32.0
        pill_h = 25.0
        rect = QRectF((self.width() - pill_w) * 0.5, 12.0, pill_w, pill_h)

        path = QPainterPath()
        path.addRoundedRect(rect, pill_h * 0.5, pill_h * 0.5)
        painter.setBrush(QColor(14, 16, 22, 214))
        painter.setPen(QPen(QColor(255, 255, 255, 36), 1.0))
        painter.drawPath(path)

        painter.setPen(Qt.PenStyle.NoPen)
        painter.setBrush(dot_color)
        painter.drawEllipse(QPointF(rect.left() + 12.0, rect.center().y()), 2.8, 2.8)

        baseline = rect.top() + (pill_h + fm.ascent() - fm.descent()) * 0.5 - 0.5
        painter.setFont(self._top_pill_font)
        painter.setPen(QColor("#E5E7EB"))
        painter.drawText(QPointF(rect.left() + 21.0, baseline), label)

    def _paint_kill_flash(self, painter: QPainter, progress: float) -> None:
        alpha = int(round(110 * (1.0 - max(0.0, min(1.0, progress)))))
        if alpha <= 0:
            return
        pen = QPen(QColor(239, 68, 68, alpha), 2.5)
        painter.setPen(pen)
        painter.setBrush(Qt.BrushStyle.NoBrush)
        painter.drawRect(QRectF(self.rect()).adjusted(1.5, 1.5, -1.5, -1.5))


class MultiCursorOverlayManager(QObject):
    """Manages one per-screen click-through `MultiCursorOverlay` with auto-hide."""

    def __init__(
        self,
        *,
        dock_slot_provider: Callable[[int], tuple[float, float]] | None = None,
        parent: QObject | None = None,
    ) -> None:
        super().__init__(parent)
        self._physics = CursorPhysicsEngine()
        self._dock_slot_provider = dock_slot_provider
        self._overlays: list[MultiCursorOverlay] = []

        self._elapsed = QElapsedTimer()
        self._timer = QTimer(self)
        self._timer.setTimerType(Qt.TimerType.PreciseTimer)
        self._timer.setInterval(16)
        self._timer.timeout.connect(self._on_tick)

        self.rebuild_screens()

    @property
    def overlays(self) -> list[MultiCursorOverlay]:
        return list(self._overlays)

    @property
    def primary_overlay(self) -> MultiCursorOverlay | None:
        return self._overlays[0] if self._overlays else None

    def _has_any_content(self) -> bool:
        return (
            self._physics.has_active_cursors()
            or bool(self._physics.ripples)
            or self._physics.kill_flash_progress >= 0.0
            or any(ov.has_annotations() for ov in self._overlays)
        )

    def set_dock_slot_provider(
        self, provider: Callable[[int], tuple[float, float]] | None
    ) -> None:
        self._dock_slot_provider = provider
        for ov in self._overlays:
            ov.set_dock_slot_provider(provider)

    def rebuild_screens(self) -> None:
        self.close_all()
        screens = QGuiApplication.screens()
        primary = QGuiApplication.primaryScreen()
        if not screens:
            ov = MultiCursorOverlay(
                screen=None,
                physics=self._physics,
                dock_slot_provider=self._dock_slot_provider,
                show_top_pill=True,
            )
            self._overlays.append(ov)
            return

        for idx, scr in enumerate(screens):
            is_primary = (scr == primary) if primary is not None else (idx == 0)
            ov = MultiCursorOverlay(
                screen=scr,
                physics=self._physics,
                dock_slot_provider=self._dock_slot_provider,
                show_top_pill=is_primary,
            )
            self._overlays.append(ov)

    def show_all(self) -> None:
        """Sync screen geometries; only reveal overlays if active content exists."""
        has_content = self._has_any_content()
        for ov in self._overlays:
            ov.sync_to_screen()
            if has_content:
                if not ov.isVisible():
                    ov.show()
            elif ov.isVisible():
                ov.hide()

    def hide_all(self) -> None:
        """Immediately hide all overlays and reset idle state (100% user control)."""
        self._timer.stop()
        self._physics.snap_all_to_dock()
        for ov in self._overlays:
            ov.force_hide_idle()

    def set_status(self, state: str, detail: str = "") -> None:
        norm = (state or "idle").lower()
        for ov in self._overlays:
            ov.set_status(norm, detail)
        if norm in ("idle", "stopped", "paused") and not self._has_any_content():
            self._timer.stop()
            for ov in self._overlays:
                if ov.isVisible():
                    ov.hide()

    def update_cursors(
        self,
        snapshots: list[CursorSnapshot],
        dock_anchor: tuple[float, float] | None = None,
    ) -> None:
        slot_fn = self._dock_slot_provider
        if slot_fn is None and dock_anchor is not None:
            ax, ay = float(dock_anchor[0]), float(dock_anchor[1])
            slot_fn = lambda slot: (ax, ay + slot * 34.0)

        self._physics.sync_snapshots(snapshots, slot_pos_fn=slot_fn)
        if self._has_any_content():
            for ov in self._overlays:
                if not ov.isVisible():
                    ov.sync_to_screen()
                    ov.show()
                ov.update()
            if not self._timer.isActive():
                self._elapsed.start()
                self._timer.start()
        else:
            self._timer.stop()
            for ov in self._overlays:
                if ov.isVisible():
                    ov.hide()

    def add_annotation(self, mark: AnnotationMark) -> None:
        for ov in self._overlays:
            ov.add_annotation(mark)
        if not self._timer.isActive():
            self._elapsed.start()
            self._timer.start()

    def clear_annotations(self) -> None:
        for ov in self._overlays:
            ov.clear_annotations()
        if not self._has_any_content():
            self._timer.stop()
            for ov in self._overlays:
                if ov.isVisible():
                    ov.hide()

    def trigger_kill_flash(self) -> None:
        self._physics.trigger_kill_flash()
        for ov in self._overlays:
            if not ov.isVisible():
                ov.sync_to_screen()
                ov.show()
            ov.update()
        if not self._timer.isActive():
            self._elapsed.start()
            self._timer.start()

    def close_all(self) -> None:
        self._timer.stop()
        for ov in self._overlays:
            ov.close()
            ov.deleteLater()
        self._overlays.clear()

    def _on_tick(self) -> None:
        dt = max(0.001, min(self._elapsed.nsecsElapsed() * 1e-9, 0.05))
        self._elapsed.restart()
        self._physics.step(dt, animate_breathing=False)

        now = time.monotonic()
        for ov in self._overlays:
            if ov._annotations:
                ov._annotations = [a for a in ov._annotations if not a.is_expired(now)]

        if self._has_any_content():
            for ov in self._overlays:
                if not ov.isVisible():
                    ov.sync_to_screen()
                    ov.show()
                ov.update()
        else:
            self._timer.stop()
            for ov in self._overlays:
                if ov.isVisible():
                    ov.hide()


__all__ = ["MultiCursorOverlay", "MultiCursorOverlayManager"]
