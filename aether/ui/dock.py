"""Aether's signature right-side liquid glass capsule (`RightCursorDock`).

An ultra-sleek `48px` wide, `24px` radius frosted obsidian liquid-glass vertical
capsule docked flush (`12px` margin) on the right edge of the primary monitor:
- Resting mini-cursors gently breathe inside frosted circular slots when idle.
- Active cursors leave crisp hollow indicator rings while out working.
- Returning cursors trigger a brief `260ms` glass settle shimmer.
- Clean bottom controls: Chat toggle, Settings, and Stop (ONLY when active).
  Zero Demo buttons or clutter!
- Right-click context menu: Open Aether, Settings, Quit Aether (`quit_requested`).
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
    QAction,
    QColor,
    QContextMenuEvent,
    QGuiApplication,
    QLinearGradient,
    QPainter,
    QPainterPath,
    QPen,
)
from PySide6.QtWidgets import QMenu, QToolTip, QWidget

from aether.models import CURSOR_PALETTE, CursorRole, CursorSnapshot, CursorState
from aether.ui.icons import render_svg_pixmap
from aether.ui.physics import ACTIVE_OVERLAY_STATES
from aether.ui.theme import LiquidGlassPanel, TOKENS

_DOCK_WIDTH = 48
_DOCK_RADIUS = 24.0
_EDGE_MARGIN = 12
_TOP_PADDING = 12
_SLOT_SIZE = 28
_SLOT_GAP = 6
_DIVIDER_HEIGHT = 12
_CTRL_SIZE = 28
_CTRL_GAP = 5
_BOTTOM_PADDING = 10

_AUDITOR_COLOR = "#818CF8"


@dataclass
class _SlotVisual:
    slot_index: int
    role: CursorRole
    color_hex: str
    name: str = ""
    status_text: str = ""
    state: CursorState = CursorState.DOCKED
    shimmer_t: float = -1.0  # 0..1 crisp settle shimmer on dock arrival
    breath_offset: float = 0.0


class RightCursorDock(LiquidGlassPanel):
    """Right-edge frosted obsidian liquid-glass vertical cursor capsule."""

    command_bar_requested = Signal()
    spotlight_requested = Signal()
    settings_requested = Signal()
    pause_requested = Signal()
    resume_requested = Signal()
    stop_requested = Signal()
    quit_requested = Signal()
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
        self._run_state: str = "idle"
        self._status_detail: str = ""
        self._slots: list[_SlotVisual] = []
        self._slot_rects: dict[int, QRect] = {}
        self._ctrl_rects: dict[str, QRect] = {}
        self._hovered_id: str | None = None

        # Subtle animation clock (ONLY runs during active swarm, shimmer, or kill pulse)
        self._phase: float = 0.0
        self._kill_pulse_t: float = -1.0
        self._elapsed = QElapsedTimer()
        self._timer = QTimer(self)
        self._timer.setTimerType(Qt.TimerType.PreciseTimer)
        self._timer.setInterval(33)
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

            # Crisp glass settle shimmer when a cursor returns home
            if (
                prev_state in ACTIVE_OVERLAY_STATES or prev_state == CursorState.RETURNING
            ) and slot_vis.state == CursorState.DOCKED:
                slot_vis.shimmer_t = 0.0

        self._sync_timer_state()
        self.update()

    def pulse_kill(self) -> None:
        """Flash a brief 180ms crimson glass rim pulse on Esc x2 stop."""
        self._kill_pulse_t = 0.0
        self.set_accent_rim(TOKENS["state.danger"], 0.90)
        self._sync_timer_state()
        self.update()

    def get_slot_global_pos(self, slot_index: int) -> tuple[int, int]:
        """Return exact global screen (x, y) pixel center of the requested dock slot."""
        if not self._slot_rects:
            self._recompute_layout_and_position()

        if slot_index in self._slot_rects:
            local_center = self._slot_rects[slot_index].center()
        else:
            valid_keys = sorted(self._slot_rects.keys())
            if not valid_keys:
                return (self.x() + self.width() // 2, self.y() + self.height() // 2)
            nearest = valid_keys[min(max(0, slot_index), len(valid_keys) - 1)]
            local_center = self._slot_rects[nearest].center()

        global_pt = self.mapToGlobal(local_center)
        return int(global_pt.x()), int(global_pt.y())

    def get_slot_anchor(self, slot: int) -> tuple[float, float]:
        """Float-returning alias of `get_slot_global_pos`."""
        gx, gy = self.get_slot_global_pos(slot)
        return float(gx), float(gy)

    def position_on_right_edge(self) -> None:
        """Pin capsule 12px inward from primary monitor's right work-area edge, centered."""
        screen = QGuiApplication.primaryScreen()
        if screen is None:
            return
        avail = screen.availableGeometry()
        x = avail.right() - self.width() - _EDGE_MARGIN + 1
        y = avail.top() + (avail.height() - self.height()) // 2
        self.move(x, y)

    # -- Internal Layout & Animation ----------------------------------------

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
                    name=prev.name if prev else (f"Worker {idx}" if idx > 0 else "Navigator"),
                    status_text=prev.status_text if prev else "",
                    state=prev.state if prev else CursorState.DOCKED,
                    breath_offset=idx * 0.72,
                )
            )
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

        for slot in self._slots:
            if slot.role == CursorRole.AUDITOR:
                y += 3
            rect = QRect(cx - _SLOT_SIZE // 2, y, _SLOT_SIZE, _SLOT_SIZE)
            self._slot_rects[slot.slot_index] = rect
            y += _SLOT_SIZE + _SLOT_GAP

        y += _DIVIDER_HEIGHT

        # Clean minimal bottom controls: Chat toggle, Settings, and Stop ONLY when active
        controls = ["chat", "settings"]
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
        should_run = (
            self._is_active_run()
            or has_shimmer
            or has_active_cursor
            or self._kill_pulse_t >= 0.0
        )
        if should_run:
            if not self._timer.isActive():
                self._elapsed.start()
                self._timer.start()
        else:
            if self._timer.isActive():
                self._timer.stop()

    def _on_tick(self) -> None:
        dt = max(0.001, min(self._elapsed.restart() * 1e-3, 0.08))
        self._phase = (self._phase + dt * (2.0 * math.pi / 2.8)) % (2.0 * math.pi)

        for slot in self._slots:
            if slot.shimmer_t >= 0.0:
                slot.shimmer_t += dt / 0.26
                if slot.shimmer_t >= 1.0:
                    slot.shimmer_t = -1.0

        if self._kill_pulse_t >= 0.0:
            self._kill_pulse_t += dt / 0.18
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

        # 1. Resting cursor slots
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
            painter.setPen(QPen(QColor(255, 255, 255, 22), 1.0))
            painter.drawLine(QPointF(12.0, div_y), QPointF(self.width() - 12.0, div_y))

        # 3. Bottom controls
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
            breath = (
                0.82 + 0.18 * math.sin(self._phase + slot.breath_offset)
                if self._is_active_run()
                else 0.80
            )

            # Frosted recessed glass slot well
            painter.setPen(QPen(QColor(255, 255, 255, 36 if hovered else 18), 1.0))
            painter.setBrush(QColor(255, 255, 255, 22 if hovered else 10))
            painter.drawEllipse(rect.adjusted(1.5, 1.5, -1.5, -1.5))

            if is_auditor:
                pm = render_svg_pixmap("shield", size=13, color="#C8CDD6", dpr=dpr, stroke_width=1.65)
                painter.save()
                painter.setOpacity(breath)
                painter.drawPixmap(int(center.x() - 6.5), int(center.y() - 6.5), pm)
                painter.restore()
            else:
                self._paint_mini_cursor(painter, center, accent, alpha=breath)

            # Brief subtle glass settle shimmer on return
            if slot.shimmer_t >= 0.0:
                t = slot.shimmer_t
                ring_r = 9.0 + 6.0 * (1.0 - (1.0 - t) ** 3)
                ring_c = QColor(255, 255, 255, int(round(140 * (1.0 - t))))
                painter.setPen(QPen(ring_c, 1.2))
                painter.setBrush(Qt.BrushStyle.NoBrush)
                painter.drawEllipse(center, ring_r, ring_r)
        else:
            # Crisp hollow "out working" ring + tiny live indicator dot
            pulse = 0.60 + 0.40 * math.sin(self._phase * 1.8 + slot.breath_offset)
            ring_c = QColor(accent)
            ring_c.setAlpha(int(round(135 * pulse)))
            painter.setPen(QPen(ring_c, 1.2))
            painter.setBrush(Qt.BrushStyle.NoBrush)
            painter.drawEllipse(rect.adjusted(4.0, 4.0, -4.0, -4.0))

            dot_c = QColor(accent)
            dot_c.setAlpha(int(round(215 * pulse)))
            painter.setPen(Qt.PenStyle.NoPen)
            painter.setBrush(dot_c)
            painter.drawEllipse(center, 2.3, 2.3)

    def _paint_mini_cursor(
        self,
        painter: QPainter,
        center: QPointF,
        accent: QColor,
        *,
        alpha: float = 0.88,
    ) -> None:
        """Draw a crisp minimal vector mini-cursor resting inside its frosted slot."""
        painter.save()
        painter.setOpacity(max(0.25, min(1.0, alpha)))
        painter.translate(center.x() - 4.5, center.y() - 5.5)

        path = QPainterPath()
        path.moveTo(0.8, 0.8)
        path.lineTo(0.8, 10.6)
        path.lineTo(3.5, 8.3)
        path.lineTo(5.5, 11.7)
        path.lineTo(7.1, 10.8)
        path.lineTo(5.2, 7.5)
        path.lineTo(8.8, 7.1)
        path.closeSubpath()

        fill_grad = QLinearGradient(0.0, 0.0, 9.0, 11.5)
        fill_grad.setColorAt(0.0, QColor(accent).lighter(118))
        fill_grad.setColorAt(1.0, accent)

        painter.setPen(
            QPen(
                QColor(255, 255, 255, 215),
                1.0,
                Qt.PenStyle.SolidLine,
                Qt.PenCapStyle.RoundCap,
                Qt.PenJoinStyle.RoundJoin,
            )
        )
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
            bg = QColor(239, 68, 68, 60 if hovered else 32)
            rim = QColor(239, 68, 68, 165 if hovered else 92)
            painter.setPen(QPen(rim, 1.0))
            painter.setBrush(bg)
            painter.drawEllipse(rect.adjusted(2.0, 2.0, -2.0, -2.0))

            painter.setPen(Qt.PenStyle.NoPen)
            painter.setBrush(QColor("#EF4444"))
            painter.drawRoundedRect(
                QRectF(center.x() - 3.8, center.y() - 3.8, 7.6, 7.6), 1.8, 1.8
            )
            return

        if hovered:
            painter.setPen(QPen(QColor(255, 255, 255, 34), 1.0))
            painter.setBrush(QColor(255, 255, 255, 22))
            painter.drawEllipse(rect.adjusted(1.0, 1.0, -1.0, -1.0))

        if cid == "chat":
            icon_name = "chat"
            color = "#FFFFFF" if hovered else "#C8CDD6"
        else:  # settings
            icon_name = "sliders"
            color = "#FFFFFF" if hovered else "#8B92A0"

        pm = render_svg_pixmap(icon_name, size=14, color=color, dpr=dpr, stroke_width=1.65)
        painter.drawPixmap(int(center.x() - 7.0), int(center.y() - 7.0), pm)

    # -- Pointer Interaction & Right-Click Context Menu ---------------------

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
                    state_lbl = (
                        "Docked"
                        if s.state == CursorState.DOCKED
                        else (s.status_text or s.state.value)
                    )
                    return f"{s.name} · {state_lbl}"
        if hit == "ctrl:chat":
            return "Toggle Aether (Ctrl+Space)"
        if hit == "ctrl:settings":
            return "Settings"
        if hit == "ctrl:stop":
            return "Stop Aether (Esc ×2)"
        return ""

    def mouseMoveEvent(self, event) -> None:
        hit = self._hit_test(event.position().toPoint())
        if hit != self._hovered_id:
            self._hovered_id = hit
            self.setCursor(
                Qt.CursorShape.PointingHandCursor if hit else Qt.CursorShape.ArrowCursor
            )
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
        if hit is None or hit.startswith("slot:") or hit == "ctrl:chat":
            self.command_bar_requested.emit()
            self.spotlight_requested.emit()
        elif hit == "ctrl:settings":
            self.settings_requested.emit()
        elif hit == "ctrl:stop":
            self.pulse_kill()
            self.stop_requested.emit()
        event.accept()

    def contextMenuEvent(self, event: QContextMenuEvent) -> None:
        menu = QMenu(self)

        act_open = QAction("Open Aether", menu)
        act_open.triggered.connect(self._emit_open_chat)
        menu.addAction(act_open)

        act_settings = QAction("Settings", menu)
        act_settings.triggered.connect(self.settings_requested.emit)
        menu.addAction(act_settings)

        menu.addSeparator()

        act_quit = QAction("Quit Aether", menu)
        act_quit.triggered.connect(self.quit_requested.emit)
        menu.addAction(act_quit)

        menu.exec(event.globalPos())

    def _emit_open_chat(self) -> None:
        self.command_bar_requested.emit()
        self.spotlight_requested.emit()


# Compatibility alias
FloatingGlassDock = RightCursorDock

__all__ = ["FloatingGlassDock", "RightCursorDock"]
