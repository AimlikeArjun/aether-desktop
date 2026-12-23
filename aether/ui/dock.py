"""Aether's signature right-side liquid transparent resting dock (`RightCursorDock`).

A sleek, ultra-minimal vertical obsidian liquid-glass capsule (`54px` wide, `27px`
radius) pinned to the right edge of the primary monitor (`14px` margin, vertically
centered). Cursors gently rest/breathe inside their slots while `DOCKED`, dim into
hollow "out working" rings when flying on `MultiCursorOverlay`, and shimmer softly
upon landing back in the dock.

Exposes `get_slot_global_pos(slot_index) -> tuple[int, int]` (and alias
`get_slot_anchor(slot) -> tuple[float, float]`) so `MultiCursorOverlay` and
`CursorPhysicsEngine` launch and land cursors at exact slot pixel centers.
"""

from __future__ import annotations

import math
from dataclasses import dataclass

from PySide6.QtCore import (
    QElapsedTimer,
    QPoint,
    QPointF,
    QRect,
    QRectF,
    Qt,
    QTimer,
    Signal,
)
from PySide6.QtGui import (
    QColor,
    QGuiApplication,
    QLinearGradient,
    QPainter,
    QPainterPath,
    QPen,
    QRadialGradient,
)
from PySide6.QtWidgets import QToolTip, QWidget

from aether.models import CURSOR_PALETTE, CursorRole, CursorSnapshot, CursorState
from aether.ui.icons import render_svg_pixmap
from aether.ui.physics import ACTIVE_OVERLAY_STATES
from aether.ui.theme import LiquidGlassPanel, TOKENS

_DOCK_WIDTH = 54
_DOCK_RADIUS = 27.0
_EDGE_MARGIN = 14
_TOP_PADDING = 14
_SLOT_SIZE = 32
_SLOT_GAP = 6
_DIVIDER_HEIGHT = 12
_CTRL_SIZE = 30
_CTRL_GAP = 6
_BOTTOM_PADDING = 12

_AUDITOR_COLOR = "#818CF8"


@dataclass
class _SlotVisual:
    slot_index: int
    role: CursorRole
    color_hex: str
    name: str = ""
    status_text: str = ""
    state: CursorState = CursorState.DOCKED
    shimmer_t: float = -1.0  # 0..1 liquid settle shimmer on dock arrival
    breath_offset: float = 0.0


class RightCursorDock(LiquidGlassPanel):
    """Right-edge liquid translucent vertical cursor resting capsule."""

    command_bar_requested = Signal()
    spotlight_requested = Signal()
    demo_requested = Signal()
    settings_requested = Signal()
    pause_requested = Signal()
    resume_requested = Signal()
    stop_requested = Signal()
    speed_changed = Signal(object, object)  # (ModelEffort, ActionPace)

    def __init__(
        self,
        *,
        max_cursors: int = 5,
        opacity: float = 0.88,
        parent: QWidget | None = None,
    ) -> None:
        super().__init__(
            radius=_DOCK_RADIUS,
            backdrop=TOKENS["dwm.acrylic"],
            opacity=opacity,
            exclude_from_capture=True,
            no_activate=True,
            draggable=False,
            stay_on_top=True,
            tool_window=True,
            parent=parent,
        )
        self.setObjectName("RightCursorDock")
        self.setMouseTracking(True)

        self._max_cursors = max(1, min(8, int(max_cursors)))
        self._run_state: str = "idle"  # idle | planning | running | paused | stopping | error
        self._status_detail: str = ""
        self._slots: list[_SlotVisual] = []
        self._slot_rects: dict[int, QRect] = {}
        self._ctrl_rects: dict[str, QRect] = {}
        self._hovered_id: str | None = None

        # Subtle animation clock (ONLY runs during active swarm, shimmer, or kill pulse -> 0% idle CPU)
        self._phase: float = 0.0
        self._kill_pulse_t: float = -1.0
        self._elapsed = QElapsedTimer()
        self._timer = QTimer(self)
        self._timer.setTimerType(Qt.TimerType.PreciseTimer)
        self._timer.setInterval(33)  # ~30fps is silky for gentle dock breathing/shimmer
        self._timer.timeout.connect(self._on_tick)

        self._rebuild_slots()
        self._recompute_layout_and_position()

    # -- Public API ---------------------------------------------------------

    def set_max_cursors(self, max_cursors: int) -> None:
        clamped = max(1, min(8, int(max_cursors)))
        if clamped != self._max_cursors:
            self._max_cursors = clamped
            self._rebuild_slots()
            self._recompute_layout_and_position()
            self.update()

    def set_opacity(self, opacity: float) -> None:
        self.set_glass_opacity(opacity)

    def set_status(self, state: str, detail: str = "") -> None:
        prev = self._run_state
        self._run_state = (state or "idle").lower()
        self._status_detail = detail or ""
        if self._run_state in ("running", "planning"):
            self.set_ambient_glow(TOKENS["accent.primary"], 0.65)
        elif self._run_state == "paused":
            self.set_ambient_glow(TOKENS["state.yield"], 0.55)
        elif self._run_state == "error":
            self.set_ambient_glow(TOKENS["state.danger"], 0.55)
        else:
            self.set_ambient_glow(None, 0.0)

        if (prev in ("running", "paused", "planning")) != (
            self._run_state in ("running", "paused", "planning")
        ):
            self._recompute_layout_and_position()

        self._sync_timer_state()
        self.update()

    def set_cursors(self, snapshots: list[CursorSnapshot]) -> None:
        """Update docked / out-working visuals for every slot."""
        by_slot: dict[int, CursorSnapshot] = {}
        auditor_snap: CursorSnapshot | None = None

        for snap in snapshots:
            if snap.role == CursorRole.AUDITOR:
                auditor_snap = snap
            else:
                by_slot[snap.dock_slot] = snap

        for slot_vis in self._slots:
            prev_state = slot_vis.state
            if slot_vis.role == CursorRole.AUDITOR:
                snap = auditor_snap or by_slot.get(slot_vis.slot_index)
            else:
                snap = by_slot.get(slot_vis.slot_index)

            if snap is not None:
                slot_vis.name = snap.name
                slot_vis.status_text = snap.status_text
                slot_vis.color_hex = snap.color_hex or slot_vis.color_hex
                slot_vis.state = snap.state
            else:
                slot_vis.status_text = ""
                slot_vis.state = CursorState.DOCKED

            # Trigger subtle liquid shimmer right when a cursor returns to its slot
            if (
                prev_state in ACTIVE_OVERLAY_STATES or prev_state == CursorState.RETURNING
            ) and slot_vis.state == CursorState.DOCKED:
                slot_vis.shimmer_t = 0.0

        self._sync_timer_state()
        self.update()

    def pulse_kill(self) -> None:
        """Flash a 200ms crimson glass rim pulse on Esc+Esc emergency stop."""
        self._kill_pulse_t = 0.0
        self.set_accent_rim(TOKENS["state.danger"], 0.95)
        self._sync_timer_state()
        self.update()

    def get_slot_global_pos(self, slot_index: int) -> tuple[int, int]:
        """Return exact global screen (x, y) pixel center of the requested dock slot."""
        if not self._slot_rects:
            self._recompute_layout_and_position()

        if slot_index in self._slot_rects:
            local_center = self._slot_rects[slot_index].center()
        else:
            # Clamp cleanly into valid slot range
            valid_keys = sorted(self._slot_rects.keys())
            if not valid_keys:
                return (self.x() + self.width() // 2, self.y() + self.height() // 2)
            nearest = valid_keys[min(max(0, slot_index), len(valid_keys) - 1)]
            local_center = self._slot_rects[nearest].center()

        global_pt = self.mapToGlobal(local_center)
        return int(global_pt.x()), int(global_pt.y())

    def get_slot_anchor(self, slot: int) -> tuple[float, float]:
        """Float-returning alias of `get_slot_global_pos` (ARCHITECTURE.md contract)."""
        gx, gy = self.get_slot_global_pos(slot)
        return float(gx), float(gy)

    def position_on_right_edge(self) -> None:
        """Pin dock 14px inward from primary screen's right work-area edge, centered."""
        screen = QGuiApplication.primaryScreen()
        if screen is None:
            return
        avail = screen.availableGeometry()
        x = avail.right() - self.width() - _EDGE_MARGIN + 1
        y = avail.top() + (avail.height() - self.height()) // 2
        self.move(x, y)

    # -- Internal layout & animation ----------------------------------------

    def _rebuild_slots(self) -> None:
        old_by_idx = {s.slot_index: s for s in self._slots}
        new_slots: list[_SlotVisual] = []
        for idx in range(self._max_cursors):
            prev = old_by_idx.get(idx)
            color = CURSOR_PALETTE[idx % len(CURSOR_PALETTE)]
            new_slots.append(
                _SlotVisual(
                    slot_index=idx,
                    role=CursorRole.NAVIGATOR if idx == 0 else CursorRole.WORKER,
                    color_hex=prev.color_hex if prev else color,
                    name=prev.name if prev else (f"Cursor {idx + 1}" if idx > 0 else "Navigator"),
                    status_text=prev.status_text if prev else "",
                    state=prev.state if prev else CursorState.DOCKED,
                    breath_offset=idx * 0.72,
                )
            )
        # Dedicated Auditor slot (always at slot_index = max_cursors)
        aud_idx = self._max_cursors
        prev_aud = old_by_idx.get(aud_idx)
        new_slots.append(
            _SlotVisual(
                slot_index=aud_idx,
                role=CursorRole.AUDITOR,
                color_hex=prev_aud.color_hex if prev_aud else _AUDITOR_COLOR,
                name=prev_aud.name if prev_aud else "Auditor",
                status_text=prev_aud.status_text if prev_aud else "",
                state=prev_aud.state if prev_aud else CursorState.DOCKED,
                breath_offset=aud_idx * 0.72,
            )
        )
        self._slots = new_slots

    def _is_active_run(self) -> bool:
        return self._run_state in ("running", "planning", "paused")

    def _recompute_layout_and_position(self) -> None:
        self._slot_rects.clear()
        self._ctrl_rects.clear()

        y = _TOP_PADDING
        cx = _DOCK_WIDTH // 2

        # Regular cursor slots
        for slot in self._slots:
            if slot.role == CursorRole.AUDITOR:
                y += 4  # Subtle visual separation above Auditor slot
            rect = QRect(cx - _SLOT_SIZE // 2, y, _SLOT_SIZE, _SLOT_SIZE)
            self._slot_rects[slot.slot_index] = rect
            y += _SLOT_SIZE + _SLOT_GAP

        # Divider + compact controls
        y += _DIVIDER_HEIGHT

        controls = ["command", "play_pause", "settings"]
        if self._is_active_run():
            controls.append("stop")

        for cid in controls:
            rect = QRect(cx - _CTRL_SIZE // 2, y, _CTRL_SIZE, _CTRL_SIZE)
            self._ctrl_rects[cid] = rect
            y += _CTRL_SIZE + _CTRL_GAP

        total_h = y - _CTRL_GAP + _BOTTOM_PADDING
        self.setFixedSize(_DOCK_WIDTH, total_h)
        self.position_on_right_edge()

    def _sync_timer_state(self) -> None:
        has_shimmer = any(s.shimmer_t >= 0.0 for s in self._slots)
        has_active_cursor = any(s.state != CursorState.DOCKED for s in self._slots)
        should_run = self._is_active_run() or has_shimmer or has_active_cursor or self._kill_pulse_t >= 0.0
        if should_run:
            if not self._timer.isActive():
                self._elapsed.start()
                self._timer.start()
        else:
            if self._timer.isActive():
                self._timer.stop()

    def _on_tick(self) -> None:
        dt = max(0.001, min(self._elapsed.restart() * 1e-3, 0.08))
        self._phase = (self._phase + dt * (2.0 * math.pi / 2.6)) % (2.0 * math.pi)

        for slot in self._slots:
            if slot.shimmer_t >= 0.0:
                slot.shimmer_t += dt / 0.48
                if slot.shimmer_t >= 1.0:
                    slot.shimmer_t = -1.0

        if self._kill_pulse_t >= 0.0:
            self._kill_pulse_t += dt / 0.22
            if self._kill_pulse_t >= 1.0:
                self._kill_pulse_t = -1.0
                self.set_accent_rim(None, 0.0)
            else:
                self.set_accent_rim(TOKENS["state.danger"], 1.0 - self._kill_pulse_t)

        self._sync_timer_state()
        self.update()

    # -- Painting -----------------------------------------------------------

    def paintEvent(self, event) -> None:
        painter = QPainter(self)
        self.paint_glass_surface(painter)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing, True)

        dpr = self.devicePixelRatioF()

        # 1. Draw cursor & Auditor resting slots
        for slot in self._slots:
            rect = self._slot_rects.get(slot.slot_index)
            if rect is None:
                continue
            hovered = self._hovered_id == f"slot:{slot.slot_index}"
            self._paint_slot(painter, QRectF(rect), slot, hovered=hovered, dpr=dpr)

        # 2. Whisper-thin horizontal hairline divider above controls
        if self._ctrl_rects:
            first_ctrl = next(iter(self._ctrl_rects.values()))
            div_y = first_ctrl.top() - _DIVIDER_HEIGHT / 2.0
            painter.setPen(QPen(QColor(255, 255, 255, 20), 1.0))
            painter.drawLine(QPointF(14.0, div_y), QPointF(self.width() - 14.0, div_y))

        # 3. Draw minimal icon controls
        for cid, rect in self._ctrl_rects.items():
            hovered = self._hovered_id == f"ctrl:{cid}"
            self._paint_control(painter, QRectF(rect), cid, hovered=hovered, dpr=dpr)

        painter.end()

    def _paint_slot(
        self,
        painter: QPainter,
        rect: QRectF,
        slot: _SlotVisual,
        *,
        hovered: bool,
        dpr: float,
    ) -> None:
        accent = QColor(slot.color_hex)
        center = rect.center()
        is_docked = slot.state == CursorState.DOCKED
        is_auditor = slot.role == CursorRole.AUDITOR

        if is_docked:
            # Gentle sinusoidal breathing glow when active, calm sheen when idle
            breath = (
                0.78 + 0.22 * math.sin(self._phase + slot.breath_offset)
                if self._is_active_run()
                else 0.72
            )

            # Subtle recessed glass slot well
            well_alpha = 26 if hovered else 14
            painter.setPen(QPen(QColor(255, 255, 255, 34 if hovered else 18), 1.0))
            painter.setBrush(QColor(255, 255, 255, well_alpha))
            painter.drawEllipse(rect.adjusted(1.5, 1.5, -1.5, -1.5))

            # Soft ambient halo behind docked mini-cursor
            halo = QRadialGradient(center, rect.width() * 0.56)
            glow_c = QColor(accent)
            glow_c.setAlpha(int(round((68 if hovered else 46) * breath)))
            glow_end = QColor(accent)
            glow_end.setAlpha(0)
            halo.setColorAt(0.0, glow_c)
            halo.setColorAt(1.0, glow_end)
            painter.setPen(Qt.PenStyle.NoPen)
            painter.setBrush(halo)
            painter.drawEllipse(rect)

            if is_auditor:
                pm = render_svg_pixmap("shield", size=15, color=accent.name(), dpr=dpr, stroke_width=1.8)
                painter.save()
                painter.setOpacity(breath)
                painter.drawPixmap(int(center.x() - 7.5), int(center.y() - 7.5), pm)
                painter.restore()
            else:
                self._paint_mini_cursor(painter, center, accent, alpha=breath)

            # Subtle liquid shimmer ring right after returning to dock
            if slot.shimmer_t >= 0.0:
                t = slot.shimmer_t
                ring_r = 10.0 + 9.0 * (1.0 - (1.0 - t) ** 3)
                ring_c = QColor(accent)
                ring_c.setAlpha(int(round(165 * (1.0 - t))))
                painter.setPen(QPen(ring_c, 1.4))
                painter.setBrush(Qt.BrushStyle.NoBrush)
                painter.drawEllipse(center, ring_r, ring_r)
        else:
            # Hollow "out working" indicator ring + tiny breathing core dot
            pulse = 0.55 + 0.45 * math.sin(self._phase * 1.6 + slot.breath_offset)
            ring_c = QColor(accent)
            ring_c.setAlpha(int(round(92 * pulse)))
            painter.setPen(QPen(ring_c, 1.15, Qt.PenStyle.DashLine))
            painter.setBrush(QColor(255, 255, 255, 7))
            painter.drawEllipse(rect.adjusted(4.0, 4.0, -4.0, -4.0))

            dot_c = QColor(accent)
            dot_c.setAlpha(int(round(190 * pulse)))
            painter.setPen(Qt.PenStyle.NoPen)
            painter.setBrush(dot_c)
            painter.drawEllipse(center, 2.8, 2.8)

    def _paint_mini_cursor(
        self,
        painter: QPainter,
        center: QPointF,
        accent: QColor,
        *,
        alpha: float = 0.9,
    ) -> None:
        """Draw a sleek custom vector mini-cursor resting inside its dock slot."""
        painter.save()
        painter.setOpacity(max(0.2, min(1.0, alpha)))
        painter.translate(center.x() - 5.2, center.y() - 6.2)

        path = QPainterPath()
        path.moveTo(0.8, 0.8)
        path.lineTo(0.8, 12.2)
        path.lineTo(3.9, 9.5)
        path.lineTo(6.2, 13.4)
        path.lineTo(8.0, 12.4)
        path.lineTo(5.8, 8.6)
        path.lineTo(10.0, 8.2)
        path.closeSubpath()

        fill_grad = QLinearGradient(0.0, 0.0, 10.0, 13.0)
        hi = QColor(accent).lighter(128)
        fill_grad.setColorAt(0.0, hi)
        fill_grad.setColorAt(1.0, accent)

        painter.setPen(QPen(QColor(255, 255, 255, 215), 1.1, Qt.PenStyle.SolidLine, Qt.PenCapStyle.RoundCap, Qt.PenJoinStyle.RoundJoin))
        painter.setBrush(fill_grad)
        painter.drawPath(path)
        painter.restore()

    def _paint_control(
        self,
        painter: QPainter,
        rect: QRectF,
        cid: str,
        *,
        hovered: bool,
        dpr: float,
    ) -> None:
        center = rect.center()

        if cid == "stop":
            bg = QColor(248, 113, 113, 56 if hovered else 30)
            rim = QColor(248, 113, 113, 155 if hovered else 88)
            painter.setPen(QPen(rim, 1.0))
            painter.setBrush(bg)
            painter.drawEllipse(rect.adjusted(2.0, 2.0, -2.0, -2.0))

            painter.setPen(Qt.PenStyle.NoPen)
            painter.setBrush(QColor("#F87171"))
            painter.drawRoundedRect(QRectF(center.x() - 4.2, center.y() - 4.2, 8.4, 8.4), 2.2, 2.2)
            return

        if hovered:
            painter.setPen(QPen(QColor(255, 255, 255, 34), 1.0))
            painter.setBrush(QColor(255, 255, 255, 24))
            painter.drawEllipse(rect.adjusted(1.0, 1.0, -1.0, -1.0))

        if cid == "command":
            icon_name = "sparkles"
            color = TOKENS["accent.primary"] if (hovered or self._is_active_run()) else "#D8DEEA"
        elif cid == "play_pause":
            if self._run_state in ("running", "planning"):
                icon_name = "pause"
                color = TOKENS["state.yield"] if hovered else "#E6ECF7"
            elif self._run_state == "paused":
                icon_name = "play"
                color = TOKENS["state.success"]
            else:
                icon_name = "play"
                color = "#D8DEEA" if hovered else "#9CA3B4"
        else:  # settings
            icon_name = "sliders"
            color = "#F4F6FA" if hovered else "#9CA3B4"

        pm = render_svg_pixmap(icon_name, size=15, color=color, dpr=dpr, stroke_width=1.75)
        painter.drawPixmap(int(center.x() - 7.5), int(center.y() - 7.5), pm)

    # -- Pointer interaction (never steals focus) ---------------------------

    def _hit_test(self, pos: QPoint) -> str | None:
        for slot_idx, rect in self._slot_rects.items():
            if rect.contains(pos):
                return f"slot:{slot_idx}"
        for cid, rect in self._ctrl_rects.items():
            if rect.contains(pos):
                return f"ctrl:{cid}"
        return None

    def _tooltip_for_hit(self, hit: str | None) -> str:
        if not hit:
            return ""
        if hit.startswith("slot:"):
            idx = int(hit.split(":", 1)[1])
            for s in self._slots:
                if s.slot_index == idx:
                    state_lbl = "Resting in dock" if s.state == CursorState.DOCKED else (s.status_text or s.state.value)
                    return f"{s.name} · {state_lbl}"
        if hit == "ctrl:command":
            return "Toggle Aether Command Bar (Ctrl+Space)"
        if hit == "ctrl:play_pause":
            if self._run_state in ("running", "planning"):
                return "Pause Swarm"
            if self._run_state == "paused":
                return "Resume Swarm"
            return "Run Live Multi-Cursor Demo"
        if hit == "ctrl:settings":
            return "Settings · Keys, Swarm & Expert Packs"
        if hit == "ctrl:stop":
            return "Emergency Stop (Esc ×2)"
        return ""

    def mouseMoveEvent(self, event) -> None:
        hit = self._hit_test(event.position().toPoint())
        if hit != self._hovered_id:
            self._hovered_id = hit
            self.setCursor(Qt.CursorShape.PointingHandCursor if hit else Qt.CursorShape.ArrowCursor)
            tip = self._tooltip_for_hit(hit)
            if tip:
                QToolTip.showText(event.globalPosition().toPoint(), tip, self)
            else:
                QToolTip.hideText()
            self.update()
        event.accept()

    def leaveEvent(self, event) -> None:
        if self._hovered_id is not None:
            self._hovered_id = None
            self.setCursor(Qt.CursorShape.ArrowCursor)
            self.update()
        super().leaveEvent(event)

    def mouseReleaseEvent(self, event) -> None:
        if event.button() != Qt.MouseButton.LeftButton:
            return
        hit = self._hit_test(event.position().toPoint())
        if hit is None or hit.startswith("slot:"):
            self.command_bar_requested.emit()
            self.spotlight_requested.emit()
        elif hit == "ctrl:command":
            self.command_bar_requested.emit()
            self.spotlight_requested.emit()
        elif hit == "ctrl:play_pause":
            if self._run_state in ("running", "planning"):
                self.pause_requested.emit()
            elif self._run_state == "paused":
                self.resume_requested.emit()
            else:
                self.demo_requested.emit()
        elif hit == "ctrl:settings":
            self.settings_requested.emit()
        elif hit == "ctrl:stop":
            self.pulse_kill()
            self.stop_requested.emit()
        event.accept()


# Architecture compatibility alias
FloatingGlassDock = RightCursorDock

__all__ = ["FloatingGlassDock", "RightCursorDock"]
