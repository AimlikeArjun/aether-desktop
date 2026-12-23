"""Floating bottom-center minimal liquid translucent Command Bar (`LiquidCommandBar`).

Summonable via `Ctrl+Space` or clicking the right-side dock. Provides:
- Single sleek text input that starts a new goal when idle OR seamlessly injects
  live mid-run steering instructions while Aether is already working.
- Ultra-minimal controls row: segmented Effort (`Fast` / `Bal` / `Deep`) & Pace
  (`Calm` / `Smooth` / `Turbo`) pills, clickable 1-line live task ticker expanding
  into a minimal Live DAG & activity drawer, Demo trigger, Pause/Stop, and Settings.
"""

from __future__ import annotations

from PySide6.QtCore import (
    QEasingCurve,
    QPoint,
    QPropertyAnimation,
    QSize,
    Qt,
    Signal,
)
from PySide6.QtGui import QFont, QGuiApplication, QKeyEvent
from PySide6.QtWidgets import (
    QFrame,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QPushButton,
    QScrollArea,
    QSizePolicy,
    QVBoxLayout,
    QWidget,
)

from aether.models import (
    ActionPace,
    CursorSnapshot,
    ModelEffort,
    SafetyPromptRequest,
    SubTask,
    TaskPlan,
    TaskStatus,
)
from aether.ui.icons import make_icon, render_svg_pixmap
from aether.ui.theme import LiquidGlassPanel, TOKENS, make_font

_BAR_WIDTH = 650
_BOTTOM_MARGIN = 34

_STATUS_DOT_COLORS: dict[TaskStatus, str] = {
    TaskStatus.PENDING: "#646C7E",
    TaskStatus.READY: "#94A3B8",
    TaskStatus.RUNNING: "#38BDF8",
    TaskStatus.AUDIT_PENDING: "#A78BFA",
    TaskStatus.DONE: "#34D399",
    TaskStatus.FAILED: "#F87171",
    TaskStatus.CANCELLED: "#475569",
}


class _SegmentedPill(QFrame):
    """Ultra-minimal frosted segmented pill selector."""

    changed = Signal(object)

    def __init__(self, options: list[tuple[str, object]], parent: QWidget | None = None) -> None:
        super().__init__(parent)
        self._options = options
        self._buttons: dict[object, QPushButton] = {}
        self._value = options[0][1]
        self.setSizePolicy(QSizePolicy.Policy.Fixed, QSizePolicy.Policy.Fixed)

        self.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.045);"
            "  border: 1px solid rgba(255, 255, 255, 0.08);"
            "  border-radius: 9px;"
            "}"
        )
        lay = QHBoxLayout(self)
        lay.setContentsMargins(2, 2, 2, 2)
        lay.setSpacing(1)

        for label, val in options:
            btn = QPushButton(label)
            btn.setCheckable(True)
            btn.setCursor(Qt.CursorShape.PointingHandCursor)
            btn.setFont(make_font(11, QFont.Weight.Medium))
            btn.setFixedHeight(22)
            btn.setSizePolicy(QSizePolicy.Policy.Fixed, QSizePolicy.Policy.Fixed)
            btn.clicked.connect(lambda _checked=False, v=val: self._select(v, emit=True))
            lay.addWidget(btn)
            self._buttons[val] = btn

        self._apply_styles()

    def set_value(self, value: object) -> None:
        if value in self._buttons:
            self._value = value
            self._apply_styles()

    def value(self) -> object:
        return self._value

    def _select(self, value: object, *, emit: bool) -> None:
        if value == self._value:
            self._apply_styles()
            return
        self._value = value
        self._apply_styles()
        if emit:
            self.changed.emit(value)

    def _apply_styles(self) -> None:
        for val, btn in self._buttons.items():
            active = val == self._value
            btn.setChecked(active)
            if active:
                btn.setStyleSheet(
                    "QPushButton {"
                    "  background: rgba(56, 189, 248, 0.22);"
                    "  border: 1px solid rgba(56, 189, 248, 0.42);"
                    "  border-radius: 7px;"
                    "  padding: 0 8px;"
                    "  color: #F0F9FF;"
                    "  font-weight: 600;"
                    "}"
                )
            else:
                btn.setStyleSheet(
                    "QPushButton {"
                    "  background: transparent;"
                    "  border: 1px solid transparent;"
                    "  border-radius: 7px;"
                    "  padding: 0 8px;"
                    "  color: #8C95A8;"
                    "}"
                    "QPushButton:hover {"
                    "  color: #E2E8F0;"
                    "  background: rgba(255, 255, 255, 0.05);"
                    "}"
                )


class LiquidCommandBar(LiquidGlassPanel):
    """Floating bottom-center liquid translucent command & live-steering pill."""

    goal_submitted = Signal(str)
    steer_submitted = Signal(str)
    effort_changed = Signal(object)       # ModelEffort
    pace_changed = Signal(object)         # ActionPace
    speed_changed = Signal(object, object)  # (ModelEffort, ActionPace)
    demo_requested = Signal()
    pause_requested = Signal()
    resume_requested = Signal()
    stop_requested = Signal()
    settings_requested = Signal()
    safety_decided = Signal(str, bool)

    def __init__(
        self,
        *,
        effort: ModelEffort = ModelEffort.BALANCED,
        pace: ActionPace = ActionPace.SMOOTH,
        opacity: float = 0.88,
        parent: QWidget | None = None,
    ) -> None:
        super().__init__(
            radius=22.0,
            backdrop=TOKENS["dwm.acrylic"],
            opacity=opacity,
            exclude_from_capture=True,
            no_activate=False,
            draggable=True,
            stay_on_top=True,
            tool_window=True,
            parent=parent,
        )
        self.setObjectName("LiquidCommandBar")
        self.setFixedWidth(_BAR_WIDTH)

        self._run_state: str = "idle"
        self._status_detail: str = ""
        self._effort: ModelEffort = effort
        self._pace: ActionPace = pace
        self._plan: TaskPlan | None = None
        self._logs: list[tuple[str, str, str]] = []
        self._drawer_open: bool = False
        self._has_api_keys: bool = True
        self._active_cursors_count: int = 0
        self._anim: QPropertyAnimation | None = None

        self._build_ui()
        self._refresh_state_ui()
        self.reposition_bottom_center()

    # -- UI Construction ----------------------------------------------------

    def _build_ui(self) -> None:
        root = QVBoxLayout(self)
        root.setContentsMargins(16, 12, 16, 10)
        root.setSpacing(8)

        # 1. Expandable Minimal Live DAG / Activity Drawer (hidden until ticker clicked)
        self._drawer = QFrame()
        self._drawer.setVisible(False)
        self._drawer.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.032);"
            "  border: 1px solid rgba(255, 255, 255, 0.065);"
            "  border-radius: 14px;"
            "}"
        )
        drawer_lay = QVBoxLayout(self._drawer)
        drawer_lay.setContentsMargins(12, 10, 12, 10)
        drawer_lay.setSpacing(6)

        self._drawer_header = QLabel("Live Task Graph")
        self._drawer_header.setFont(make_font(11, QFont.Weight.DemiBold))
        self._drawer_header.setStyleSheet("color: #9CA3B4;")
        drawer_lay.addWidget(self._drawer_header)

        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setMaximumHeight(168)
        scroll.setFrameShape(QFrame.Shape.NoFrame)
        scroll.setStyleSheet("background: transparent;")

        self._drawer_content = QWidget()
        self._drawer_content.setStyleSheet("background: transparent;")
        self._drawer_rows = QVBoxLayout(self._drawer_content)
        self._drawer_rows.setContentsMargins(0, 0, 0, 0)
        self._drawer_rows.setSpacing(5)
        scroll.setWidget(self._drawer_content)
        drawer_lay.addWidget(scroll)

        root.addWidget(self._drawer)

        # 2. Optional subtle zero-key onboarding hint (hidden once keys configured)
        self._nokey_strip = QFrame()
        self._nokey_strip.setVisible(False)
        self._nokey_strip.setStyleSheet(
            "QFrame {"
            "  background: rgba(56, 189, 248, 0.08);"
            "  border: 1px solid rgba(56, 189, 248, 0.22);"
            "  border-radius: 10px;"
            "}"
        )
        nk_lay = QHBoxLayout(self._nokey_strip)
        nk_lay.setContentsMargins(10, 5, 8, 5)
        nk_lay.setSpacing(8)
        nk_lbl = QLabel("Add a free Google AI Studio key in Settings to run live — or try Demo.")
        nk_lbl.setFont(make_font(11, QFont.Weight.Normal))
        nk_lbl.setStyleSheet("color: #BAE6FD;")
        nk_lay.addWidget(nk_lbl, 1)

        nk_btn = QPushButton("Add Key")
        nk_btn.setProperty("variant", "primary")
        nk_btn.setFixedHeight(22)
        nk_btn.setFont(make_font(11, QFont.Weight.DemiBold))
        nk_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        nk_btn.clicked.connect(self.settings_requested.emit)
        nk_lay.addWidget(nk_btn)
        root.addWidget(self._nokey_strip)

        # 3. Single Sleek Input Row
        input_row = QHBoxLayout()
        input_row.setSpacing(10)

        self._glyph_lbl = QLabel()
        self._glyph_lbl.setFixedSize(20, 20)
        self._glyph_lbl.setPixmap(render_svg_pixmap("sparkles", size=18, color=TOKENS["accent.primary"]))
        input_row.addWidget(self._glyph_lbl)

        self._steer_badge = QLabel("STEER")
        self._steer_badge.setVisible(False)
        self._steer_badge.setFont(make_font(10, QFont.Weight.DemiBold, mono=True))
        self._steer_badge.setStyleSheet(
            "background: rgba(56, 189, 248, 0.18);"
            "border: 1px solid rgba(56, 189, 248, 0.42);"
            "border-radius: 6px;"
            "padding: 2px 6px;"
            "color: #7DD3FC;"
        )
        input_row.addWidget(self._steer_badge)

        self._input = QLineEdit()
        self._input.setFont(make_font(14, QFont.Weight.Normal))
        self._input.setPlaceholderText(
            "Ask Aether anything... e.g., Make a dark 140 BPM trap beat in FL Studio"
        )
        self._input.setStyleSheet(
            "QLineEdit {"
            "  background: transparent;"
            "  border: none;"
            "  padding: 4px 2px;"
            "  color: #F4F6FA;"
            "}"
        )
        self._input.returnPressed.connect(self._on_submit)
        input_row.addWidget(self._input, 1)

        self._send_btn = QPushButton()
        self._send_btn.setIcon(make_icon("arrow_up", size=15, color="#F0F9FF"))
        self._send_btn.setIconSize(QSize(15, 15))
        self._send_btn.setFixedSize(30, 30)
        self._send_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._send_btn.setToolTip("Send goal or live steering instruction (Enter)")
        self._send_btn.setStyleSheet(
            "QPushButton {"
            "  background: rgba(56, 189, 248, 0.24);"
            "  border: 1px solid rgba(56, 189, 248, 0.46);"
            "  border-radius: 15px;"
            "  padding: 0px;"
            "}"
            "QPushButton:hover {"
            "  background: rgba(56, 189, 248, 0.36);"
            "}"
        )
        self._send_btn.clicked.connect(self._on_submit)
        input_row.addWidget(self._send_btn)

        root.addLayout(input_row)

        # Whisper-thin hairline divider
        divider = QFrame()
        divider.setFixedHeight(1)
        divider.setStyleSheet("background: rgba(255, 255, 255, 0.065); border: none;")
        root.addWidget(divider)

        # 4. Ultra-Minimal Controls Row (Effort | Pace | Live Ticker | Actions)
        ctrl_row = QHBoxLayout()
        ctrl_row.setSpacing(7)

        self._effort_seg = _SegmentedPill(
            [
                ("Fast", ModelEffort.FAST),
                ("Bal", ModelEffort.BALANCED),
                ("Deep", ModelEffort.DEEP),
            ]
        )
        self._effort_seg.set_value(self._effort)
        self._effort_seg.setToolTip("Model Effort (AI thinking depth)")
        self._effort_seg.changed.connect(self._on_effort_changed)
        ctrl_row.addWidget(self._effort_seg)

        self._pace_seg = _SegmentedPill(
            [
                ("Calm", ActionPace.DELIBERATE),
                ("Smooth", ActionPace.SMOOTH),
                ("Turbo", ActionPace.TURBO),
            ]
        )
        self._pace_seg.set_value(self._pace)
        self._pace_seg.setToolTip("Action Pace (physical cursor cadence)")
        self._pace_seg.changed.connect(self._on_pace_changed)
        ctrl_row.addWidget(self._pace_seg)

        # Clickable 1-line live status ticker (expands Live DAG Drawer)
        self._ticker_btn = QPushButton("Ready · Ctrl+Space")
        self._ticker_btn.setProperty("variant", "ghost")
        self._ticker_btn.setFont(make_font(11, QFont.Weight.Normal))
        self._ticker_btn.setFixedHeight(26)
        self._ticker_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._ticker_btn.setToolTip("Toggle live task graph & activity drawer")
        self._ticker_btn.setStyleSheet(
            "QPushButton {"
            "  background: transparent;"
            "  border: none;"
            "  color: #9CA3B4;"
            "  text-align: left;"
            "  padding: 0 6px;"
            "}"
            "QPushButton:hover { color: #F4F6FA; }"
        )
        self._ticker_btn.clicked.connect(self._toggle_drawer)
        ctrl_row.addWidget(self._ticker_btn, 1)

        # Compact right-side icon buttons
        self._demo_btn = self._make_icon_btn("zap", "Preview Live Multi-Cursor Demo", "#9CA3B4")
        self._demo_btn.clicked.connect(self.demo_requested.emit)
        ctrl_row.addWidget(self._demo_btn)

        self._pause_btn = self._make_icon_btn("pause", "Pause / Resume Swarm", "#E6ECF7")
        self._pause_btn.setVisible(False)
        self._pause_btn.clicked.connect(self._on_pause_toggle)
        ctrl_row.addWidget(self._pause_btn)

        self._stop_btn = self._make_icon_btn("stop", "Emergency Stop (Esc ×2)", TOKENS["state.danger"])
        self._stop_btn.setVisible(False)
        self._stop_btn.clicked.connect(self.stop_requested.emit)
        ctrl_row.addWidget(self._stop_btn)

        self._settings_btn = self._make_icon_btn("sliders", "Settings · Keys, Swarm & Expert Packs", "#9CA3B4")
        self._settings_btn.clicked.connect(self.settings_requested.emit)
        ctrl_row.addWidget(self._settings_btn)

        root.addLayout(ctrl_row)

    def _make_icon_btn(self, icon_name: str, tooltip: str, color: str) -> QPushButton:
        btn = QPushButton()
        btn.setIcon(make_icon(icon_name, size=14, color=color))
        btn.setIconSize(QSize(14, 14))
        btn.setFixedSize(26, 26)
        btn.setCursor(Qt.CursorShape.PointingHandCursor)
        btn.setToolTip(tooltip)
        btn.setStyleSheet(
            "QPushButton {"
            "  background: transparent;"
            "  border: 1px solid transparent;"
            "  border-radius: 8px;"
            "  padding: 0px;"
            "}"
            "QPushButton:hover {"
            "  background: rgba(255, 255, 255, 0.09);"
            "  border-color: rgba(255, 255, 255, 0.12);"
            "}"
        )
        return btn

    # -- Public API ---------------------------------------------------------

    def reposition_bottom_center(self) -> None:
        """Anchor pill bottom-center above the primary monitor's taskbar."""
        self.adjustSize()
        screen = QGuiApplication.primaryScreen()
        if screen is None:
            return
        avail = screen.availableGeometry()
        x = avail.left() + (avail.width() - self.width()) // 2
        y = avail.bottom() - self.height() - _BOTTOM_MARGIN + 1
        self.move(x, y)

    def summon(self) -> None:
        """Smoothly reveal and focus the bottom-center liquid command pill."""
        self.reposition_bottom_center()
        target_pos = self.pos()
        self.move(QPoint(target_pos.x(), target_pos.y() + 10))
        self.setWindowOpacity(0.0)
        self.show()
        self.raise_()
        self.activateWindow()
        self._input.setFocus()

        # Subtle glide-in animation
        anim = QPropertyAnimation(self, b"windowOpacity", self)
        anim.setDuration(150)
        anim.setStartValue(0.0)
        anim.setEndValue(1.0)
        anim.setEasingCurve(QEasingCurve.Type.OutCubic)
        anim.start()
        self._anim = anim
        self.move(target_pos)

    def dismiss(self) -> None:
        self.hide()

    def toggle(self) -> None:
        if self.isVisible():
            self.dismiss()
        else:
            self.summon()

    def set_has_api_keys(self, has_keys: bool) -> None:
        self._has_api_keys = bool(has_keys)
        self._nokey_strip.setVisible(not self._has_api_keys)
        self.reposition_bottom_center()

    def set_speed(self, effort: ModelEffort, pace: ActionPace) -> None:
        self._effort = effort
        self._pace = pace
        self._effort_seg.set_value(effort)
        self._pace_seg.set_value(pace)

    def set_status(self, state: str, detail: str = "") -> None:
        self._run_state = (state or "idle").lower()
        self._status_detail = detail or ""
        self._refresh_state_ui()

    def set_cursors(self, snapshots: list[CursorSnapshot]) -> None:
        self._active_cursors_count = sum(1 for c in snapshots if c.state.value != "docked")
        self._refresh_ticker()

    def set_plan(self, plan: TaskPlan | None) -> None:
        self._plan = plan
        self._rebuild_drawer_rows()
        self._refresh_ticker()

    def append_log(self, level: str, source: str, message: str) -> None:
        self._logs.append((level, source, message))
        if len(self._logs) > 30:
            self._logs = self._logs[-30:]
        if self._drawer_open:
            self._rebuild_drawer_rows()

    def show_safety_prompt(self, req: SafetyPromptRequest) -> None:
        """Surface a concise ticker alert when SafetyModal is presented."""
        self._status_detail = f"Review required: {req.summary}"
        self._refresh_ticker()

    # -- Internal state & slots ---------------------------------------------

    def _is_running(self) -> bool:
        return self._run_state in ("planning", "running", "paused")

    def _refresh_state_ui(self) -> None:
        active = self._is_running()
        self._steer_badge.setVisible(active)
        self._pause_btn.setVisible(active)
        self._stop_btn.setVisible(active)
        self._demo_btn.setVisible(not active)

        if active:
            self._input.setPlaceholderText(
                "Steer Aether live... e.g., Make the 808 punchier or switch to 144 BPM"
            )
            if self._run_state == "paused":
                self._pause_btn.setIcon(make_icon("play", size=14, color=TOKENS["state.success"]))
                self._pause_btn.setToolTip("Resume Swarm")
                self.set_ambient_glow(TOKENS["state.yield"], 0.45)
            else:
                self._pause_btn.setIcon(make_icon("pause", size=14, color="#E6ECF7"))
                self._pause_btn.setToolTip("Pause Swarm")
                self.set_ambient_glow(TOKENS["accent.primary"], 0.55)
        else:
            self._input.setPlaceholderText(
                "Ask Aether anything... e.g., Make a dark 140 BPM trap beat in FL Studio"
            )
            self.set_ambient_glow(None, 0.0)

        self._refresh_ticker()

    def _refresh_ticker(self) -> None:
        chevron = "▾" if self._drawer_open else "▸"
        if self._plan and self._plan.tasks:
            done = sum(1 for t in self._plan.tasks if t.status == TaskStatus.DONE)
            total = len(self._plan.tasks)
            running_titles = [t.title for t in self._plan.tasks if t.status == TaskStatus.RUNNING]
            lead = running_titles[0] if running_titles else (self._status_detail or self._plan.summary or self._plan.goal)
            text = f"{chevron} {done}/{total} · {lead}"
        elif self._status_detail:
            text = f"{chevron} {self._status_detail}"
        elif self._run_state == "idle":
            text = f"{chevron} Ready · Ctrl+Space"
        else:
            text = f"{chevron} {self._run_state.title()}"

        if len(text) > 42:
            text = text[:41] + "…"
        self._ticker_btn.setText(text)

    def _toggle_drawer(self) -> None:
        self._drawer_open = not self._drawer_open
        self._drawer.setVisible(self._drawer_open)
        if self._drawer_open:
            self._rebuild_drawer_rows()
        self._refresh_ticker()
        self.reposition_bottom_center()

    def _rebuild_drawer_rows(self) -> None:
        while self._drawer_rows.count():
            item = self._drawer_rows.takeAt(0)
            w = item.widget()
            if w is not None:
                w.deleteLater()

        if self._plan and self._plan.tasks:
            self._drawer_header.setText(f"Live Task Graph · {self._plan.goal[:54]}")
            for task in self._plan.tasks:
                self._drawer_rows.addWidget(self._make_task_row(task))
        elif self._logs:
            self._drawer_header.setText("Recent Activity")
            for level, source, msg in self._logs[-8:]:
                lbl = QLabel(f"[{source}] {msg}")
                lbl.setFont(make_font(11, QFont.Weight.Normal))
                color = "#F87171" if level == "error" else ("#FBBF24" if level == "warn" else "#CBD5E1")
                lbl.setStyleSheet(f"color: {color};")
                lbl.setWordWrap(True)
                self._drawer_rows.addWidget(lbl)
        else:
            self._drawer_header.setText("Live Task Graph")
            empty = QLabel("No active tasks yet. Type any goal below or click the Demo button.")
            empty.setFont(make_font(11, QFont.Weight.Normal))
            empty.setStyleSheet("color: #646C7E;")
            self._drawer_rows.addWidget(empty)

    def _make_task_row(self, task: SubTask) -> QWidget:
        row = QWidget()
        row.setStyleSheet("background: transparent;")
        lay = QHBoxLayout(row)
        lay.setContentsMargins(2, 1, 2, 1)
        lay.setSpacing(8)

        dot_color = _STATUS_DOT_COLORS.get(task.status, "#646C7E")
        dot = QLabel("●")
        dot.setStyleSheet(f"color: {dot_color}; font-size: 10px;")
        lay.addWidget(dot)

        title = QLabel(task.title)
        title.setFont(make_font(12, QFont.Weight.Medium if task.status == TaskStatus.RUNNING else QFont.Weight.Normal))
        title.setStyleSheet("color: #F4F6FA;" if task.status == TaskStatus.RUNNING else "color: #CBD5E1;")
        lay.addWidget(title, 1)

        meta_txt = task.assigned_cursor_id or task.channel.value
        meta = QLabel(meta_txt)
        meta.setFont(make_font(10, QFont.Weight.Medium, mono=True))
        meta.setStyleSheet("color: #646C7E;")
        lay.addWidget(meta)

        return row

    def _on_submit(self) -> None:
        text = self._input.text().strip()
        if not text:
            return
        self._input.clear()
        if self._is_running():
            self.steer_submitted.emit(text)
            self._status_detail = f"Steering: {text}"
            self._refresh_ticker()
        else:
            self.goal_submitted.emit(text)

    def _on_effort_changed(self, effort: object) -> None:
        if isinstance(effort, ModelEffort):
            self._effort = effort
            self.effort_changed.emit(effort)
            self.speed_changed.emit(self._effort, self._pace)

    def _on_pace_changed(self, pace: object) -> None:
        if isinstance(pace, ActionPace):
            self._pace = pace
            self.pace_changed.emit(pace)
            self.speed_changed.emit(self._effort, self._pace)

    def _on_pause_toggle(self) -> None:
        if self._run_state == "paused":
            self.resume_requested.emit()
        else:
            self.pause_requested.emit()

    def keyPressEvent(self, event: QKeyEvent) -> None:
        if event.key() == Qt.Key.Key_Escape:
            self.dismiss()
            event.accept()
            return
        super().keyPressEvent(event)


# Architecture compatibility alias
SpotlightCommandBar = LiquidCommandBar

__all__ = ["LiquidCommandBar", "SpotlightCommandBar"]
