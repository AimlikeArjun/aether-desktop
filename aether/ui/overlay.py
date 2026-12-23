"""Full-screen click-through 60fps multi-cursor canvas & Coach Mode annotation overlay.

Implements the strict Windows 11 composition rule from RESEARCH_WIN11_UI.md:
- On Windows 11 (`sys.platform == "win32"`), NEVER sets `Qt.WA_TranslucentBackground`!
  Uses `Qt.WA_NoSystemBackground`, `QPainter.CompositionMode_Clear`, and
  `apply_overlay_win11_glass(hwnd)` (`apply_sheet_of_glass` + `make_click_through_overlay`
  + `exclude_from_capture`) so `WDA_EXCLUDEFROMCAPTURE` succeeds without
  `ERROR_NOT_ENOUGH_MEMORY = 8` and cursors remain invisible to Gemini screenshots.
- On non-Windows (Linux headless tests, macOS), cleanly falls back to
  `Qt.WA_TranslucentBackground`.
- Runs its 60fps `QTimer` ONLY while cursors, ripples, trails, annotations, or a kill
  flash are active -> 0% CPU usage when completely idle!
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
    QRadialGradient,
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
        fade_in = min(1.0, age / 140.0)
        remaining = ttl - age
        fade_out = min(1.0, max(0.0, remaining / 360.0))
        return fade_in * fade_out


class MultiCursorOverlay(QWidget):
    """Per-screen or primary full-screen click-through 60fps multi-cursor canvas."""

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
        self._glass_applied = False

        # Fonts cached once (zero per-frame allocations)
        self._pill_name_font = make_font(11, QFont.Weight.DemiBold)
        self._pill_status_font = make_font(11, QFont.Weight.Normal)
        self._top_pill_font = make_font(11, QFont.Weight.Medium)
        self._callout_font = make_font(12, QFont.Weight.Medium)

        # Frameless topmost click-through non-activating overlay
        self.setWindowFlags(
            Qt.WindowType.FramelessWindowHint
            | Qt.WindowType.WindowStaysOnTopHint
            | Qt.WindowType.Tool
            | Qt.WindowType.WindowTransparentForInput
            | Qt.WindowType.WindowDoesNotAcceptFocus
        )
        self.setAttribute(Qt.WidgetAttribute.WA_TransparentForMouseEvents, True)
        self.setAttribute(Qt.WidgetAttribute.WA_ShowWithoutActivating, True)

        if sys.platform == "win32":
            # CRITICAL WIN11 RULE: Never WA_TranslucentBackground with WDA_EXCLUDEFROMCAPTURE
            self.setAttribute(Qt.WidgetAttribute.WA_NoSystemBackground, True)
            self.setAttribute(Qt.WidgetAttribute.WA_OpaquePaintEvent, False)
        else:
            self.setAttribute(Qt.WidgetAttribute.WA_TranslucentBackground, True)

        # 60fps PreciseTimer — automatically sleeps when idle (0% CPU)
        self._elapsed = QElapsedTimer()
        self._timer = QTimer(self)
        self._timer.setTimerType(Qt.TimerType.PreciseTimer)
        self._timer.setInterval(16)  # ~60fps
        self._timer.timeout.connect(self._on_frame)

        self.sync_to_screen()

    # -- Configuration & Public API -----------------------------------------

    @property
    def physics(self) -> CursorPhysicsEngine:
        return self._physics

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

    def set_status(self, state: str, detail: str = "") -> None:
        self._run_state = (state or "idle").lower()
        self._status_detail = detail or ""
        self._ensure_repaint_or_timer()

    def update_cursors(
        self,
        snapshots: list[CursorSnapshot],
        dock_anchor: tuple[float, float] | None = None,
    ) -> None:
        """Ingest new cursor snapshots and wake the 60fps physics loop."""
        slot_fn = self._dock_slot_provider
        if slot_fn is None and dock_anchor is not None:
            ax, ay = float(dock_anchor[0]), float(dock_anchor[1])
            slot_fn = lambda slot: (ax, ay + slot * 38.0)

        if self._owns_physics:
            self._physics.sync_snapshots(snapshots, slot_pos_fn=slot_fn)
        self._wake_timer()
        self.update()

    def add_annotation(self, mark: AnnotationMark) -> None:
        """Add or replace a Skydive-style Coach Mode visual annotation."""
        now = time.monotonic()
        self._annotations = [a for a in self._annotations if a.mark.id != mark.id]
        self._annotations.append(_ActiveAnnotation(mark=mark, created_monotonic=now))
        self._wake_timer()
        self.update()

    def clear_annotations(self) -> None:
        self._annotations.clear()
        self.update()

    def trigger_kill_flash(self) -> None:
        """Flash crimson emergency vignette and smoothly return all cursors to dock."""
        if self._owns_physics:
            self._physics.trigger_kill_flash()
        self._wake_timer()
        self.update()

    def is_animating(self) -> bool:
        return self._timer.isActive()

    # -- Win11 DWM activation -----------------------------------------------

    def showEvent(self, event) -> None:
        super().showEvent(event)
        if not self._glass_applied and sys.platform == "win32":
            apply_overlay_win11_glass(int(self.winId()), exclude_capture=True)
            self._glass_applied = True

    # -- 60fps Loop with 0% Idle CPU Hygiene --------------------------------

    def _wake_timer(self) -> None:
        if not self._timer.isActive():
            self._elapsed.start()
            self._timer.start()

    def _ensure_repaint_or_timer(self) -> None:
        if self._physics.has_active_cursors() or self._annotations or self._physics.kill_flash_progress >= 0.0:
            self._wake_timer()
        self.update()

    def _on_frame(self) -> None:
        dt = max(0.001, min(self._elapsed.restart() * 1e-9, 0.05))
        still_moving = False
        if self._owns_physics:
            still_moving = self._physics.step(dt, animate_breathing=False)

        now = time.monotonic()
        if self._annotations:
            self._annotations = [a for a in self._annotations if not a.is_expired(now)]

        has_work = (
            still_moving
            or bool(self._annotations)
            or bool(self._physics.ripples)
            or self._physics.kill_flash_progress >= 0.0
        )

        self.update()

        if not has_work:
            # 0% CPU when completely idle (all cursors docked, no ripples/annotations)
            self._timer.stop()

    # -- Coordinate conversion (global screen -> local overlay widget) ------

    def _to_local(self, gx: float, gy: float) -> QPointF:
        geo = self.geometry()
        return QPointF(gx - geo.left(), gy - geo.top())

    # -- QPainter 60fps Render Pipeline -------------------------------------

    def paintEvent(self, event) -> None:
        painter = QPainter(self)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing, True)
        painter.setRenderHint(QPainter.RenderHint.TextAntialiasing, True)

        # CRITICAL WIN11 RULE: Clear backing store to alpha=0 every frame
        painter.setCompositionMode(QPainter.CompositionMode.CompositionMode_Clear)
        painter.fillRect(self.rect(), Qt.GlobalColor.transparent)
        painter.setCompositionMode(QPainter.CompositionMode.CompositionMode_SourceOver)

        now = time.monotonic()

        # 1. Coach Mode Annotations (underneath cursors)
        for active in self._annotations:
            alpha = active.opacity(now)
            if alpha > 0.01:
                self._paint_annotation(painter, active.mark, alpha, now - active.created_monotonic)

        # 2. Click ripples
        for ripple in self._physics.ripples:
            self._paint_ripple(painter, ripple)

        # 3. Active (non-docked) cursors: motion trail -> shadow -> glass pointer -> pill
        active_count = 0
        for vis in self._physics.cursors.values():
            if not vis.is_visible_on_overlay:
                continue
            if vis.state != CursorState.RETURNING:
                active_count += 1
            self._paint_cursor(painter, vis)

        # 4. Razor-thin top-center minimal pill ONLY when agents are running/paused
        if self._show_top_pill and (
            self._run_state in ("running", "planning", "paused") or active_count > 0
        ):
            self._paint_top_status_pill(painter, active_count)

        # 5. Subtle crimson edge flash on Esc+Esc kill switch
        kf = self._physics.kill_flash_progress
        if kf >= 0.0:
            self._paint_kill_flash(painter, kf)

        painter.end()

    def _paint_ripple(self, painter: QPainter, ripple: ClickRipple) -> None:
        pt = self._to_local(ripple.x, ripple.y)
        t = max(0.0, min(1.0, ripple.progress))
        ease = 1.0 - (1.0 - t) ** 3
        radius = 4.0 + 25.0 * ease
        stroke_w = max(0.6, 2.2 * (1.0 - t))

        color = QColor(ripple.color_hex)
        color.setAlpha(int(round(170 * (1.0 - t))))

        # Soft translucent ring
        painter.setPen(QPen(color, stroke_w))
        fill = QColor(ripple.color_hex)
        fill.setAlpha(int(round(36 * (1.0 - t))))
        painter.setBrush(fill)
        painter.drawEllipse(pt, radius, radius)

        # Brief crisp white core flash at click start
        if t < 0.35:
            core_alpha = int(round(200 * (1.0 - t / 0.35)))
            painter.setPen(Qt.PenStyle.NoPen)
            painter.setBrush(QColor(255, 255, 255, core_alpha))
            painter.drawEllipse(pt, 3.2 * (1.0 - t), 3.2 * (1.0 - t))

    def _paint_cursor(self, painter: QPainter, vis: CursorVisualState) -> None:
        pt = self._to_local(vis.x, vis.y)
        accent = QColor(vis.color_hex)
        base_opacity = max(0.0, min(1.0, vis.opacity))
        if base_opacity <= 0.01:
            return

        # 1. Faint curved motion trail behind fast-moving cursors
        if len(vis.trail) >= 2:
            painter.save()
            for i in range(1, len(vis.trail)):
                x0, y0, age0 = vis.trail[i - 1]
                x1, y1, age1 = vis.trail[i]
                frac = max(0.0, 1.0 - (age1 / 0.22))
                c = QColor(accent)
                c.setAlpha(int(round(58 * frac * base_opacity)))
                pen = QPen(c, max(0.8, 2.4 * frac), Qt.PenStyle.SolidLine, Qt.PenCapStyle.RoundCap)
                painter.setPen(pen)
                painter.drawLine(self._to_local(x0, y0), self._to_local(x1, y1))
            painter.restore()

        # 2. Vector pointer with soft drop shadow, white outer contour, glass-tinted fill
        painter.save()
        painter.setOpacity(base_opacity)
        painter.translate(pt)
        if abs(vis.tilt_deg) > 0.05:
            painter.rotate(vis.tilt_deg)
        if abs(vis.scale - 1.0) > 0.002:
            painter.scale(vis.scale, vis.scale)

        # Subtle ambient glow strictly around active cursor tip
        glow = QRadialGradient(QPointF(5.0, 7.0), 18.0)
        g0 = QColor(accent)
        g0.setAlpha(42)
        g1 = QColor(accent)
        g1.setAlpha(0)
        glow.setColorAt(0.0, g0)
        glow.setColorAt(1.0, g1)
        painter.setPen(Qt.PenStyle.NoPen)
        painter.setBrush(glow)
        painter.drawEllipse(QPointF(5.0, 7.0), 18.0, 18.0)

        # Sleek 20x20 pointer vector (hotspot at exact 0,0)
        ptr = QPainterPath()
        ptr.moveTo(0.0, 0.0)
        ptr.lineTo(0.0, 17.6)
        ptr.lineTo(4.6, 13.7)
        ptr.lineTo(7.9, 19.6)
        ptr.lineTo(10.5, 18.2)
        ptr.lineTo(7.3, 12.4)
        ptr.lineTo(13.6, 11.8)
        ptr.closeSubpath()

        # Soft drop shadow
        painter.save()
        painter.translate(1.2, 2.2)
        painter.setPen(Qt.PenStyle.NoPen)
        painter.setBrush(QColor(0, 0, 0, 95))
        painter.drawPath(ptr)
        painter.restore()

        # Glass-tinted gradient fill + 1.5px crisp white outer contour
        grad = QLinearGradient(0.0, 0.0, 12.0, 18.0)
        grad.setColorAt(0.0, QColor(accent).lighter(126))
        grad.setColorAt(0.55, accent)
        grad.setColorAt(1.0, QColor(accent).darker(118))

        painter.setPen(
            QPen(
                QColor(255, 255, 255, 238),
                1.5,
                Qt.PenStyle.SolidLine,
                Qt.PenCapStyle.RoundCap,
                Qt.PenJoinStyle.RoundJoin,
            )
        )
        painter.setBrush(grad)
        painter.drawPath(ptr)
        painter.restore()

        # 3. Rounded liquid-glass name / status pill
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
        if len(status) > 34:
            status = status[:33] + "…"

        fm_name = QFontMetricsF(self._pill_name_font)
        fm_status = QFontMetricsF(self._pill_status_font)

        name_w = fm_name.horizontalAdvance(name)
        sep_w = fm_status.horizontalAdvance(" · ") if status else 0.0
        status_w = fm_status.horizontalAdvance(status) if status else 0.0

        dot_space = 13.0
        pad_x = 9.0
        pill_w = pad_x + dot_space + name_w + sep_w + status_w + pad_x
        pill_h = 23.0

        # Position gracefully beside pointer, keeping inside screen bounds
        px = pt.x() + 15.0
        py = pt.y() + 17.0
        if px + pill_w > self.width() - 10.0:
            px = max(10.0, pt.x() - pill_w - 8.0)
        if py + pill_h > self.height() - 10.0:
            py = max(10.0, pt.y() - pill_h - 6.0)

        rect = QRectF(px, py, pill_w, pill_h)
        accent = QColor(vis.color_hex)

        painter.save()
        painter.setOpacity(opacity)

        # Liquid obsidian pill body
        path = QPainterPath()
        path.addRoundedRect(rect, pill_h * 0.5, pill_h * 0.5)
        bg_grad = QLinearGradient(rect.left(), rect.top(), rect.right(), rect.bottom())
        bg_grad.setColorAt(0.0, QColor(20, 24, 34, 224))
        bg_grad.setColorAt(1.0, QColor(12, 15, 22, 232))
        painter.setBrush(bg_grad)

        rim_grad = QLinearGradient(rect.left(), rect.top(), rect.right(), rect.bottom())
        rim_c = QColor(accent)
        rim_c.setAlpha(150)
        rim_grad.setColorAt(0.0, QColor(255, 255, 255, 76))
        rim_grad.setColorAt(0.45, rim_c)
        rim_grad.setColorAt(1.0, QColor(255, 255, 255, 28))
        painter.setPen(QPen(rim_grad, 1.0))
        painter.drawPath(path)

        # Colored role dot (or tiny auditor ring)
        dot_center = QPointF(rect.left() + pad_x + 3.2, rect.center().y())
        painter.setPen(Qt.PenStyle.NoPen)
        painter.setBrush(accent)
        painter.drawEllipse(dot_center, 3.0, 3.0)
        if vis.role == CursorRole.AUDITOR:
            ring_c = QColor(accent)
            ring_c.setAlpha(120)
            painter.setPen(QPen(ring_c, 1.0))
            painter.setBrush(Qt.BrushStyle.NoBrush)
            painter.drawEllipse(dot_center, 5.0, 5.0)

        # Name + status text
        text_x = rect.left() + pad_x + dot_space
        baseline = rect.top() + (pill_h + fm_name.ascent() - fm_name.descent()) * 0.5 - 0.5

        painter.setFont(self._pill_name_font)
        painter.setPen(QColor("#F4F6FA"))
        painter.drawText(QPointF(text_x, baseline), name)

        if status:
            painter.setFont(self._pill_status_font)
            painter.setPen(QColor("#9CA3B4"))
            painter.drawText(QPointF(text_x + name_w, baseline), f" · {status}")

        painter.restore()

    def _paint_annotation(
        self,
        painter: QPainter,
        mark: AnnotationMark,
        alpha: float,
        age_s: float,
    ) -> None:
        """Render Skydive-style Coach Mode annotations (box, ring, callout, arrow)."""
        accent = QColor(mark.color_hex or TOKENS["accent.primary"])
        pt = self._to_local(mark.x, mark.y)

        painter.save()
        painter.setOpacity(alpha)

        if mark.kind == "box":
            w = max(24.0, float(mark.w))
            h = max(24.0, float(mark.h))
            box = QRectF(pt.x(), pt.y(), w, h)
            fill = QColor(accent)
            fill.setAlpha(28)
            rim = QColor(accent)
            rim.setAlpha(210)
            painter.setBrush(fill)
            painter.setPen(QPen(rim, 1.6))
            painter.drawRoundedRect(box, 10.0, 10.0)
            if mark.text:
                self._paint_callout_badge(painter, QPointF(box.left(), max(12.0, box.top() - 32.0)), mark.text, accent)

        elif mark.kind == "ring":
            pulse = 1.0 + 0.08 * math.sin(age_s * 7.5)
            r = max(14.0, float(mark.w or 36.0) * 0.5) * pulse
            fill = QColor(accent)
            fill.setAlpha(24)
            rim = QColor(accent)
            rim.setAlpha(220)
            painter.setBrush(fill)
            painter.setPen(QPen(rim, 1.8))
            painter.drawEllipse(pt, r, r)
            if mark.text:
                self._paint_callout_badge(painter, QPointF(pt.x() + r + 8.0, pt.y() - 13.0), mark.text, accent)

        elif mark.kind == "arrow":
            start = QPointF(pt.x() - 44.0, pt.y() - 34.0)
            pen = QPen(accent, 2.0, Qt.PenStyle.SolidLine, Qt.PenCapStyle.RoundCap)
            painter.setPen(pen)
            painter.drawLine(start, pt)
            # Crisp arrowhead
            angle = math.atan2(pt.y() - start.y(), pt.x() - start.x())
            head_len = 9.0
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
                self._paint_callout_badge(painter, QPointF(start.x() - 12.0, start.y() - 30.0), mark.text, accent)

        else:  # "callout"
            painter.setPen(Qt.PenStyle.NoPen)
            painter.setBrush(accent)
            painter.drawEllipse(pt, 4.0, 4.0)
            if mark.text:
                self._paint_callout_badge(painter, QPointF(pt.x() + 10.0, pt.y() - 14.0), mark.text, accent)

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
        pad_x = 11.0
        w = tw + pad_x * 2.0
        h = 26.0
        x = max(10.0, min(self.width() - w - 10.0, origin.x()))
        y = max(10.0, min(self.height() - h - 10.0, origin.y()))
        rect = QRectF(x, y, w, h)

        path = QPainterPath()
        path.addRoundedRect(rect, 11.0, 11.0)
        painter.setBrush(QColor(16, 19, 26, 226))
        rim = QColor(accent)
        rim.setAlpha(170)
        painter.setPen(QPen(rim, 1.0))
        painter.drawPath(path)

        baseline = rect.top() + (h + fm.ascent() - fm.descent()) * 0.5 - 0.5
        painter.setFont(self._callout_font)
        painter.setPen(QColor("#F4F6FA"))
        painter.drawText(QPointF(rect.left() + pad_x, baseline), text)

    def _paint_top_status_pill(self, painter: QPainter, active_count: int) -> None:
        if self._run_state == "paused":
            label = "Paused · click dock to resume · Esc ×2 to stop"
            dot_color = QColor(TOKENS["state.yield"])
        elif self._run_state == "planning" and active_count == 0:
            label = "Planning · Esc ×2 to stop"
            dot_color = QColor(TOKENS["accent.violet"])
        else:
            count_txt = f"{active_count} active" if active_count > 0 else "Running"
            label = f"{count_txt} · Esc ×2 to stop"
            dot_color = QColor(TOKENS["accent.primary"])

        fm = QFontMetricsF(self._top_pill_font)
        tw = fm.horizontalAdvance(label)
        pill_w = tw + 34.0
        pill_h = 26.0
        rect = QRectF((self.width() - pill_w) * 0.5, 12.0, pill_w, pill_h)

        path = QPainterPath()
        path.addRoundedRect(rect, pill_h * 0.5, pill_h * 0.5)
        painter.setBrush(QColor(16, 19, 26, 206))

        rim = QLinearGradient(rect.left(), rect.top(), rect.right(), rect.bottom())
        rim.setColorAt(0.0, QColor(255, 255, 255, 58))
        rim.setColorAt(1.0, QColor(255, 255, 255, 16))
        painter.setPen(QPen(rim, 1.0))
        painter.drawPath(path)

        painter.setPen(Qt.PenStyle.NoPen)
        painter.setBrush(dot_color)
        painter.drawEllipse(QPointF(rect.left() + 13.0, rect.center().y()), 3.2, 3.2)

        baseline = rect.top() + (pill_h + fm.ascent() - fm.descent()) * 0.5 - 0.5
        painter.setFont(self._top_pill_font)
        painter.setPen(QColor("#E6ECF7"))
        painter.drawText(QPointF(rect.left() + 23.0, baseline), label)

    def _paint_kill_flash(self, painter: QPainter, progress: float) -> None:
        alpha = int(round(125 * (1.0 - max(0.0, min(1.0, progress)))))
        if alpha <= 0:
            return
        pen = QPen(QColor(248, 113, 113, alpha), 3.0)
        painter.setPen(pen)
        painter.setBrush(Qt.BrushStyle.NoBrush)
        painter.drawRect(QRectF(self.rect()).adjusted(1.5, 1.5, -1.5, -1.5))


class MultiCursorOverlayManager(QObject):
    """Manages one per-screen `MultiCursorOverlay` per monitor (mixed-DPI Win11 safe)."""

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
        for ov in self._overlays:
            ov.sync_to_screen()
            ov.show()

    def set_status(self, state: str, detail: str = "") -> None:
        for ov in self._overlays:
            ov.set_status(state, detail)

    def update_cursors(
        self,
        snapshots: list[CursorSnapshot],
        dock_anchor: tuple[float, float] | None = None,
    ) -> None:
        slot_fn = self._dock_slot_provider
        if slot_fn is None and dock_anchor is not None:
            ax, ay = float(dock_anchor[0]), float(dock_anchor[1])
            slot_fn = lambda slot: (ax, ay + slot * 38.0)

        self._physics.sync_snapshots(snapshots, slot_pos_fn=slot_fn)
        if not self._timer.isActive():
            self._elapsed.start()
            self._timer.start()
        for ov in self._overlays:
            ov.update()

    def add_annotation(self, mark: AnnotationMark) -> None:
        for ov in self._overlays:
            ov.add_annotation(mark)

    def clear_annotations(self) -> None:
        for ov in self._overlays:
            ov.clear_annotations()

    def trigger_kill_flash(self) -> None:
        self._physics.trigger_kill_flash()
        if not self._timer.isActive():
            self._elapsed.start()
            self._timer.start()
        for ov in self._overlays:
            ov.update()

    def close_all(self) -> None:
        self._timer.stop()
        for ov in self._overlays:
            ov.close()
            ov.deleteLater()
        self._overlays.clear()

    def _on_tick(self) -> None:
        dt = max(0.001, min(self._elapsed.restart() * 1e-9, 0.05))
        still_moving = self._physics.step(dt, animate_breathing=False)
        for ov in self._overlays:
            ov.update()
        if not still_moving and not self._physics.ripples and self._physics.kill_flash_progress < 0.0:
            self._timer.stop()


__all__ = ["MultiCursorOverlay", "MultiCursorOverlayManager"]
