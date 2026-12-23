"""Minimal obsidian liquid-glass Chatbox (`LiquidCommandBar` / `LiquidChatBox`).

The first surface the user sees on launch: a sleek, compact, draggable `460px`
frosted obsidian liquid-glass chat window anchored near bottom-center:
- Minimal `36px` top bar: `Aether` wordmark + live status dot + Settings, Hide (`—`),
  and Quit (`×` -> `quit_requested`).
- Zero-friction inline API key bar (visible ONLY when no API keys are configured):
  paste any Google AI Studio `AQ.*` or `AIza*` key and click Save (`quick_key_submitted`).
- Clean minimal live chat & execution feed: collapsed (`0px`) before the first message,
  auto-expands cleanly up to `240px` once a conversation begins, showing user prompts
  as right-aligned glass bubbles and Aether's live plan steps + summaries on the left.
- Clean bottom composer: general-purpose `"What should Aether do?"` prompt, Send (`↑`)
  / Stop square button, 3-mode Pace selector (`Calm` · `Fast` · `Skydive`), Pause
  button when running, and subtle `Esc ×2 stop` hint. Zero Demo buttons!
"""

from __future__ import annotations

from PySide6.QtCore import (
    QEasingCurve,
    QPoint,
    QPropertyAnimation,
    QSize,
    Qt,
    QTimer,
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

_CHAT_WIDTH = 460
_BOTTOM_MARGIN = 32
_FEED_MAX_HEIGHT = 240

_STATUS_DOT_COLORS: dict[TaskStatus, str] = {
    TaskStatus.PENDING: "#525866",
    TaskStatus.READY: "#8B92A0",
    TaskStatus.RUNNING: "#5AC8FA",
    TaskStatus.AUDIT_PENDING: "#A78BFA",
    TaskStatus.DONE: "#34D399",
    TaskStatus.FAILED: "#EF4444",
    TaskStatus.CANCELLED: "#4B5260",
}


class _PaceSegmented(QFrame):
    """Minimal monochrome 3-mode Pace selector (`Calm` · `Fast` · `Skydive`)."""

    changed = Signal(object)

    def __init__(self, options: list[tuple[str, object]], parent: QWidget | None = None) -> None:
        super().__init__(parent)
        self._options = options
        self._buttons: dict[object, QPushButton] = {}
        self._value = options[-1][1]
        self.setSizePolicy(QSizePolicy.Policy.Fixed, QSizePolicy.Policy.Fixed)

        self.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.04);"
            "  border: 1px solid rgba(255, 255, 255, 0.08);"
            "  border-radius: 8px;"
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
                    "  background: rgba(255, 255, 255, 0.14);"
                    "  border: 1px solid rgba(255, 255, 255, 0.16);"
                    "  border-radius: 6px;"
                    "  padding: 0 9px;"
                    "  color: #F4F5F7;"
                    "  font-weight: 600;"
                    "}"
                )
            else:
                btn.setStyleSheet(
                    "QPushButton {"
                    "  background: transparent;"
                    "  border: 1px solid transparent;"
                    "  border-radius: 6px;"
                    "  padding: 0 9px;"
                    "  color: #7D8492;"
                    "}"
                    "QPushButton:hover {"
                    "  color: #D6DBE4;"
                    "  background: rgba(255, 255, 255, 0.05);"
                    "}"
                )


class LiquidCommandBar(LiquidGlassPanel):
    """Super-premium minimal obsidian liquid-glass desktop chatbox."""

    goal_submitted = Signal(str)
    steer_submitted = Signal(str)
    quick_key_submitted = Signal(str)
    effort_changed = Signal(object)         # ModelEffort
    pace_changed = Signal(object)           # ActionPace
    speed_changed = Signal(object, object)  # (ModelEffort, ActionPace)
    pause_requested = Signal()
    resume_requested = Signal()
    stop_requested = Signal()
    settings_requested = Signal()
    hide_requested = Signal()
    quit_requested = Signal()
    safety_decided = Signal(str, bool)

    def __init__(
        self,
        *,
        effort: ModelEffort = ModelEffort.BALANCED,
        pace: ActionPace = ActionPace.TURBO,
        opacity: float = 0.88,
        parent: QWidget | None = None,
    ) -> None:
        super().__init__(
            radius=20.0,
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
        self.setFixedWidth(_CHAT_WIDTH)

        self._run_state: str = "idle"
        self._status_detail: str = ""
        self._effort: ModelEffort = effort
        self._pace: ActionPace = pace
        self._plan: TaskPlan | None = None
        self._has_api_keys: bool = True
        self._active_cursors_count: int = 0
        self._user_moved: bool = False
        self._anim: QPropertyAnimation | None = None

        # Live chat history entries + in-place updating plan card
        self._feed_has_items: bool = False
        self._plan_card: QFrame | None = None
        self._plan_card_rows: QVBoxLayout | None = None
        self._plan_card_title: QLabel | None = None
        self._last_plan_goal: str = ""
        self._last_assistant_msg: str = ""

        self._build_ui()
        self._refresh_state_ui()
        self.reposition_bottom_center()

    # -- UI Construction ----------------------------------------------------

    def _build_ui(self) -> None:
        root = QVBoxLayout(self)
        root.setContentsMargins(14, 8, 14, 12)
        root.setSpacing(8)

        # 1. Minimal Top Bar (36px)
        top_bar = QWidget()
        top_bar.setFixedHeight(36)
        top_bar.setStyleSheet("background: transparent;")
        top_lay = QHBoxLayout(top_bar)
        top_lay.setContentsMargins(2, 0, 0, 0)
        top_lay.setSpacing(7)

        glyph = QLabel()
        glyph.setFixedSize(16, 16)
        glyph.setPixmap(render_svg_pixmap("cursor", size=14, color="#E5E7EB", stroke_width=1.8))
        top_lay.addWidget(glyph)

        wordmark = QLabel("Aether")
        wordmark.setFont(make_font(13, QFont.Weight.DemiBold))
        wordmark.setStyleSheet("color: #F4F5F7;")
        top_lay.addWidget(wordmark)

        self._status_dot = QLabel("●")
        self._status_dot.setStyleSheet("color: #34D399; font-size: 8px; padding-top: 1px;")
        top_lay.addWidget(self._status_dot)

        self._status_lbl = QLabel("Ready")
        self._status_lbl.setFont(make_font(11, QFont.Weight.Normal))
        self._status_lbl.setStyleSheet("color: #8B92A0;")
        top_lay.addWidget(self._status_lbl, 1)

        self._settings_btn = self._make_top_btn("sliders", "Settings", "#9A9FA8")
        self._settings_btn.clicked.connect(self.settings_requested.emit)
        top_lay.addWidget(self._settings_btn)

        self._hide_btn = self._make_top_btn("minus", "Hide to Dock (Esc)", "#9A9FA8")
        self._hide_btn.clicked.connect(self._on_hide_clicked)
        top_lay.addWidget(self._hide_btn)

        self._quit_btn = self._make_top_btn("x", "Quit Aether", "#9A9FA8", danger_hover=True)
        self._quit_btn.clicked.connect(self.quit_requested.emit)
        top_lay.addWidget(self._quit_btn)

        root.addWidget(top_bar)

        # 2. Zero-Friction Inline API Key Bar (visible ONLY when no API keys configured)
        self._key_bar = QFrame()
        self._key_bar.setVisible(False)
        self._key_bar.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.045);"
            "  border: 1px solid rgba(255, 255, 255, 0.10);"
            "  border-radius: 11px;"
            "}"
        )
        kb_lay = QHBoxLayout(self._key_bar)
        kb_lay.setContentsMargins(10, 6, 6, 6)
        kb_lay.setSpacing(7)

        key_ico = QLabel()
        key_ico.setFixedSize(15, 15)
        key_ico.setPixmap(render_svg_pixmap("key", size=14, color="#9A9FA8"))
        kb_lay.addWidget(key_ico)

        self._quick_key_input = QLineEdit()
        self._quick_key_input.setEchoMode(QLineEdit.EchoMode.Password)
        self._quick_key_input.setFont(make_font(12, QFont.Weight.Normal))
        self._quick_key_input.setPlaceholderText("Paste Google AI Studio API key...")
        self._quick_key_input.setStyleSheet(
            "QLineEdit {"
            "  background: transparent;"
            "  border: none;"
            "  padding: 2px 2px;"
            "  color: #F4F5F7;"
            "}"
        )
        self._quick_key_input.returnPressed.connect(self._on_quick_key_save)
        kb_lay.addWidget(self._quick_key_input, 1)

        self._quick_key_btn = QPushButton("Save")
        self._quick_key_btn.setProperty("variant", "primary")
        self._quick_key_btn.setFixedHeight(26)
        self._quick_key_btn.setMinimumWidth(54)
        self._quick_key_btn.setFont(make_font(11, QFont.Weight.DemiBold))
        self._quick_key_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._quick_key_btn.clicked.connect(self._on_quick_key_save)
        kb_lay.addWidget(self._quick_key_btn)

        root.addWidget(self._key_bar)

        # 3. Clean Minimal Live Chat & Execution Feed (0px collapsed before first message)
        self._feed_scroll = QScrollArea()
        self._feed_scroll.setVisible(False)
        self._feed_scroll.setWidgetResizable(True)
        self._feed_scroll.setFrameShape(QFrame.Shape.NoFrame)
        self._feed_scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self._feed_scroll.setMaximumHeight(_FEED_MAX_HEIGHT)
        self._feed_scroll.setStyleSheet("QScrollArea { background: transparent; border: none; }")

        self._feed_container = QWidget()
        self._feed_container.setStyleSheet("background: transparent;")
        self._feed_layout = QVBoxLayout(self._feed_container)
        self._feed_layout.setContentsMargins(0, 2, 2, 4)
        self._feed_layout.setSpacing(8)
        self._feed_layout.addStretch(1)
        self._feed_scroll.setWidget(self._feed_container)

        root.addWidget(self._feed_scroll)

        # 4. Clean Bottom Composer
        composer = QFrame()
        composer.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.048);"
            "  border: 1px solid rgba(255, 255, 255, 0.10);"
            "  border-radius: 14px;"
            "}"
        )
        comp_lay = QHBoxLayout(composer)
        comp_lay.setContentsMargins(12, 6, 6, 6)
        comp_lay.setSpacing(8)

        self._input = QLineEdit()
        self._input.setFont(make_font(13, QFont.Weight.Normal))
        self._input.setPlaceholderText("What should Aether do?")
        self._input.setStyleSheet(
            "QLineEdit {"
            "  background: transparent;"
            "  border: none;"
            "  padding: 5px 0px;"
            "  color: #F4F5F7;"
            "}"
        )
        self._input.returnPressed.connect(self._on_submit)
        self._input.textChanged.connect(self._sync_action_button)
        comp_lay.addWidget(self._input, 1)

        self._action_btn = QPushButton()
        self._action_btn.setFixedSize(30, 30)
        self._action_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._action_btn.clicked.connect(self._on_action_btn_clicked)
        comp_lay.addWidget(self._action_btn)

        root.addWidget(composer)

        # 5. Compact Bottom Footer (Pace selector | Pause when running | Esc x2 stop hint)
        footer = QHBoxLayout()
        footer.setContentsMargins(2, 0, 2, 0)
        footer.setSpacing(8)

        self._pace_seg = _PaceSegmented(
            [
                ("Calm", ActionPace.DELIBERATE),
                ("Fast", ActionPace.SMOOTH),
                ("Skydive", ActionPace.TURBO),
            ]
        )
        self._pace_seg.set_value(self._pace)
        self._pace_seg.setToolTip("Execution speed")
        self._pace_seg.changed.connect(self._on_pace_changed)
        footer.addWidget(self._pace_seg)

        self._pause_btn = QPushButton("Pause")
        self._pause_btn.setVisible(False)
        self._pause_btn.setFixedHeight(26)
        self._pause_btn.setFont(make_font(11, QFont.Weight.Medium))
        self._pause_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._pause_btn.setStyleSheet(
            "QPushButton {"
            "  background: rgba(255, 255, 255, 0.06);"
            "  border: 1px solid rgba(255, 255, 255, 0.10);"
            "  border-radius: 7px;"
            "  padding: 0 10px;"
            "  color: #E5E7EB;"
            "}"
            "QPushButton:hover {"
            "  background: rgba(255, 255, 255, 0.11);"
            "}"
        )
        self._pause_btn.clicked.connect(self._on_pause_toggle)
        footer.addWidget(self._pause_btn)

        footer.addStretch(1)

        self._hint_lbl = QLabel("Esc ×2 stop")
        self._hint_lbl.setProperty("mono", True)
        self._hint_lbl.setStyleSheet("color: #626873; font-size: 11px;")
        footer.addWidget(self._hint_lbl)

        root.addLayout(footer)

    def _make_top_btn(
        self,
        icon_name: str,
        tooltip: str,
        color: str,
        *,
        danger_hover: bool = False,
    ) -> QPushButton:
        btn = QPushButton()
        btn.setIcon(make_icon(icon_name, size=13, color=color, stroke_width=1.75))
        btn.setIconSize(QSize(13, 13))
        btn.setFixedSize(26, 26)
        btn.setCursor(Qt.CursorShape.PointingHandCursor)
        btn.setToolTip(tooltip)
        hover_bg = "rgba(239, 68, 68, 0.24)" if danger_hover else "rgba(255, 255, 255, 0.09)"
        hover_bd = "rgba(239, 68, 68, 0.42)" if danger_hover else "rgba(255, 255, 255, 0.12)"
        btn.setStyleSheet(
            "QPushButton {"
            "  background: transparent;"
            "  border: 1px solid transparent;"
            "  border-radius: 7px;"
            "  padding: 0px;"
            "}"
            f"QPushButton:hover {{ background: {hover_bg}; border-color: {hover_bd}; }}"
        )
        return btn

    # -- Public API ---------------------------------------------------------

    def reposition_bottom_center(self) -> None:
        """Anchor chatbox cleanly near bottom-center above the taskbar."""
        self.adjustSize()
        screen = QGuiApplication.primaryScreen()
        if screen is None:
            return
        avail = screen.availableGeometry()
        x = avail.left() + (avail.width() - self.width()) // 2
        y = avail.bottom() - self.height() - _BOTTOM_MARGIN + 1
        self.move(x, y)

    def _resize_preserving_anchor(self) -> None:
        """Grow or shrink smoothly upward from bottom edge without drifting off-screen."""
        if not self._user_moved:
            self.reposition_bottom_center()
            return
        old_bottom = self.y() + self.height()
        self.adjustSize()
        new_y = max(16, old_bottom - self.height())
        self.move(self.x(), new_y)

    def summon(self) -> None:
        """Reveal and focus the liquid chatbox."""
        if not self._user_moved:
            self.reposition_bottom_center()
        else:
            self.adjustSize()
        self.setWindowOpacity(0.0)
        self.show()
        self.raise_()
        self.activateWindow()
        if not self._has_api_keys and self._key_bar.isVisible():
            self._quick_key_input.setFocus()
        else:
            self._input.setFocus()

        anim = QPropertyAnimation(self, b"windowOpacity", self)
        anim.setDuration(130)
        anim.setStartValue(0.0)
        anim.setEndValue(1.0)
        anim.setEasingCurve(QEasingCurve.Type.OutCubic)
        anim.start()
        self._anim = anim

    def dismiss(self) -> None:
        self.hide()

    def toggle(self) -> None:
        if self.isVisible():
            self.dismiss()
        else:
            self.summon()

    def set_has_api_keys(self, has_keys: bool) -> None:
        self._has_api_keys = bool(has_keys)
        self._key_bar.setVisible(not self._has_api_keys)
        self._resize_preserving_anchor()

    def set_speed(self, effort: ModelEffort, pace: ActionPace) -> None:
        self._effort = effort
        self._pace = pace
        self._pace_seg.set_value(pace)

    def set_status(self, state: str, detail: str = "") -> None:
        self._run_state = (state or "idle").lower()
        self._status_detail = detail or ""
        self._refresh_state_ui()

    def set_cursors(self, snapshots: list[CursorSnapshot]) -> None:
        self._active_cursors_count = sum(1 for c in snapshots if c.state.value != "docked")
        self._refresh_status_header()

    def set_plan(self, plan: TaskPlan | None) -> None:
        """Render or update Aether's live plan & task steps cleanly in the chat feed."""
        self._plan = plan
        if plan is None or not plan.tasks:
            return

        self._ensure_feed_visible()
        if self._plan_card is None or plan.goal != self._last_plan_goal:
            self._last_plan_goal = plan.goal
            self._create_plan_card(plan)
        else:
            self._update_plan_card(plan)

        self._fit_feed_height()

    def add_user_message(self, text: str) -> None:
        """Append a right-aligned user prompt bubble to the minimal chat feed."""
        cleaned = (text or "").strip()
        if not cleaned:
            return
        self._ensure_feed_visible()

        row = QWidget()
        row.setStyleSheet("background: transparent;")
        r_lay = QHBoxLayout(row)
        r_lay.setContentsMargins(42, 0, 0, 0)
        r_lay.setSpacing(0)
        r_lay.addStretch(1)

        bubble = QLabel(cleaned)
        bubble.setWordWrap(True)
        bubble.setFont(make_font(12, QFont.Weight.Normal))
        bubble.setMaximumWidth(_CHAT_WIDTH - 96)
        bubble.setStyleSheet(
            "QLabel {"
            "  background: rgba(255, 255, 255, 0.095);"
            "  border: 1px solid rgba(255, 255, 255, 0.13);"
            "  border-radius: 13px;"
            "  padding: 7px 11px;"
            "  color: #F4F5F7;"
            "}"
        )
        r_lay.addWidget(bubble)

        self._insert_feed_widget(row)
        # Next incoming plan belongs to this new prompt
        self._plan_card = None
        self._plan_card_rows = None
        self._plan_card_title = None
        self._fit_feed_height()

    def add_assistant_message(self, text: str, *, kind: str = "info") -> None:
        """Append a crisp left-aligned assistant summary or error entry."""
        cleaned = (text or "").strip()
        if not cleaned or cleaned == self._last_assistant_msg:
            return
        self._last_assistant_msg = cleaned
        self._ensure_feed_visible()

        row = QWidget()
        row.setStyleSheet("background: transparent;")
        r_lay = QHBoxLayout(row)
        r_lay.setContentsMargins(0, 0, 28, 0)
        r_lay.setSpacing(0)

        if kind == "error":
            style = (
                "QLabel {"
                "  background: rgba(239, 68, 68, 0.12);"
                "  border: 1px solid rgba(239, 68, 68, 0.28);"
                "  border-radius: 12px;"
                "  padding: 7px 10px;"
                "  color: #FCA5A5;"
                "}"
            )
        elif kind == "warn":
            style = (
                "QLabel {"
                "  background: rgba(245, 158, 11, 0.10);"
                "  border: 1px solid rgba(245, 158, 11, 0.24);"
                "  border-radius: 12px;"
                "  padding: 7px 10px;"
                "  color: #FDE68A;"
                "}"
            )
        else:
            style = (
                "QLabel {"
                "  background: rgba(255, 255, 255, 0.035);"
                "  border: 1px solid rgba(255, 255, 255, 0.075);"
                "  border-radius: 12px;"
                "  padding: 7px 10px;"
                "  color: #D6DBE4;"
                "}"
            )

        msg = QLabel(cleaned)
        msg.setWordWrap(True)
        msg.setFont(make_font(12, QFont.Weight.Normal))
        msg.setStyleSheet(style)
        r_lay.addWidget(msg, 1)

        self._insert_feed_widget(row)
        self._fit_feed_height()

    def clear_chat(self) -> None:
        """Reset the chat feed back to its ultra-compact initial state."""
        while self._feed_layout.count() > 1:
            item = self._feed_layout.takeAt(0)
            w = item.widget()
            if w is not None:
                w.deleteLater()
        self._feed_has_items = False
        self._plan_card = None
        self._plan_card_rows = None
        self._plan_card_title = None
        self._last_plan_goal = ""
        self._last_assistant_msg = ""
        self._feed_scroll.setVisible(False)
        self._resize_preserving_anchor()

    def append_log(self, level: str, source: str, message: str) -> None:
        """Surface only concise user-relevant messages (never raw debug log spam)."""
        lvl = (level or "info").lower()
        src = (source or "").lower()
        msg = (message or "").strip()
        if not msg or lvl == "debug":
            return
        if lvl in ("error", "warn", "warning"):
            self.add_assistant_message(msg, kind="error" if lvl == "error" else "warn")
        elif src in ("aether", "safety", "summary") and self._feed_has_items:
            self.add_assistant_message(msg, kind="info")

    def show_safety_prompt(self, req: SafetyPromptRequest) -> None:
        """Surface a concise alert in the top bar while SafetyModal is active."""
        self._status_detail = f"Confirm: {req.summary}"
        self._refresh_status_header()

    # -- Live Plan Card Helpers ---------------------------------------------

    def _ensure_feed_visible(self) -> None:
        if not self._feed_has_items:
            self._feed_has_items = True
            self._feed_scroll.setVisible(True)

    def _insert_feed_widget(self, widget: QWidget) -> None:
        # Keep trailing stretch at end
        idx = max(0, self._feed_layout.count() - 1)
        self._feed_layout.insertWidget(idx, widget)

    def _create_plan_card(self, plan: TaskPlan) -> None:
        card = QFrame()
        card.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.035);"
            "  border: 1px solid rgba(255, 255, 255, 0.08);"
            "  border-radius: 12px;"
            "}"
        )
        lay = QVBoxLayout(card)
        lay.setContentsMargins(11, 9, 11, 9)
        lay.setSpacing(5)

        title = QLabel()
        title.setFont(make_font(11, QFont.Weight.DemiBold))
        title.setStyleSheet("color: #9A9FA8;")
        lay.addWidget(title)

        rows = QVBoxLayout()
        rows.setContentsMargins(0, 0, 0, 0)
        rows.setSpacing(4)
        lay.addLayout(rows)

        self._plan_card = card
        self._plan_card_title = title
        self._plan_card_rows = rows
        self._insert_feed_widget(card)
        self._update_plan_card(plan)

    def _update_plan_card(self, plan: TaskPlan) -> None:
        if self._plan_card_rows is None or self._plan_card_title is None:
            return
        done = sum(1 for t in plan.tasks if t.status == TaskStatus.DONE)
        total = len(plan.tasks)
        self._plan_card_title.setText(f"Plan · {done}/{total}")

        while self._plan_card_rows.count():
            item = self._plan_card_rows.takeAt(0)
            w = item.widget()
            if w is not None:
                w.deleteLater()

        for task in plan.tasks:
            self._plan_card_rows.addWidget(self._make_task_row(task))

    def _make_task_row(self, task: SubTask) -> QWidget:
        row = QWidget()
        row.setStyleSheet("background: transparent;")
        lay = QHBoxLayout(row)
        lay.setContentsMargins(0, 1, 0, 1)
        lay.setSpacing(7)

        dot_color = _STATUS_DOT_COLORS.get(task.status, "#626873")
        dot = QLabel("●")
        dot.setFixedWidth(10)
        dot.setStyleSheet(f"color: {dot_color}; font-size: 8px;")
        lay.addWidget(dot)

        is_running = task.status == TaskStatus.RUNNING
        title = QLabel(task.title)
        title.setWordWrap(True)
        title.setFont(make_font(12, QFont.Weight.Medium if is_running else QFont.Weight.Normal))
        title.setStyleSheet(
            "color: #F4F5F7;"
            if is_running
            else ("color: #7D8492;" if task.status == TaskStatus.DONE else "color: #C8CDD6;")
        )
        lay.addWidget(title, 1)
        return row

    def _fit_feed_height(self) -> None:
        self._feed_container.adjustSize()
        desired = min(_FEED_MAX_HEIGHT, max(44, self._feed_container.sizeHint().height() + 6))
        self._feed_scroll.setFixedHeight(desired)
        self._resize_preserving_anchor()
        QTimer.singleShot(0, self._scroll_feed_to_bottom)

    def _scroll_feed_to_bottom(self) -> None:
        sb = self._feed_scroll.verticalScrollBar()
        if sb is not None:
            sb.setValue(sb.maximum())

    # -- Internal State & Slots ---------------------------------------------

    def _is_running(self) -> bool:
        return self._run_state in ("planning", "running", "paused")

    def _refresh_state_ui(self) -> None:
        active = self._is_running()
        self._pause_btn.setVisible(active)

        if active:
            self._input.setPlaceholderText("Steer live or press Esc ×2 to stop...")
            self._pause_btn.setText("Resume" if self._run_state == "paused" else "Pause")
        else:
            self._input.setPlaceholderText("What should Aether do?")

        self._refresh_status_header()
        self._sync_action_button()

    def _refresh_status_header(self) -> None:
        if self._run_state == "paused":
            dot_col = TOKENS["state.yield"]
            text = "Paused"
        elif self._run_state == "planning":
            dot_col = TOKENS["accent.violet"]
            text = "Planning"
        elif self._run_state == "running":
            dot_col = TOKENS["accent.active"]
            text = (
                f"Working · {self._active_cursors_count} active"
                if self._active_cursors_count > 0
                else "Working"
            )
        elif self._run_state == "error":
            dot_col = TOKENS["state.danger"]
            text = "Error"
        else:
            dot_col = TOKENS["state.success"]
            text = "Ready"

        self._status_dot.setStyleSheet(f"color: {dot_col}; font-size: 8px; padding-top: 1px;")
        self._status_lbl.setText(text)

    def _sync_action_button(self) -> None:
        has_text = bool(self._input.text().strip())
        if self._is_running() and not has_text:
            self._action_btn.setIcon(make_icon("stop", size=13, color="#FCA5A5"))
            self._action_btn.setIconSize(QSize(13, 13))
            self._action_btn.setToolTip("Stop Aether (Esc ×2)")
            self._action_btn.setStyleSheet(
                "QPushButton {"
                "  background: rgba(239, 68, 68, 0.22);"
                "  border: 1px solid rgba(239, 68, 68, 0.45);"
                "  border-radius: 10px;"
                "  padding: 0px;"
                "}"
                "QPushButton:hover {"
                "  background: rgba(239, 68, 68, 0.34);"
                "  border-color: rgba(239, 68, 68, 0.65);"
                "}"
            )
        else:
            self._action_btn.setIcon(make_icon("arrow_up", size=14, color="#0E1016", stroke_width=2.1))
            self._action_btn.setIconSize(QSize(14, 14))
            self._action_btn.setToolTip("Send (Enter)")
            self._action_btn.setStyleSheet(
                "QPushButton {"
                "  background: rgba(244, 245, 247, 0.92);"
                "  border: 1px solid rgba(255, 255, 255, 0.95);"
                "  border-radius: 10px;"
                "  padding: 0px;"
                "}"
                "QPushButton:hover {"
                "  background: #FFFFFF;"
                "}"
            )

    def _on_action_btn_clicked(self) -> None:
        if self._is_running() and not self._input.text().strip():
            self.stop_requested.emit()
        else:
            self._on_submit()

    def _on_submit(self) -> None:
        text = self._input.text().strip()
        if not text:
            return
        self._input.clear()
        self.add_user_message(text)
        if self._is_running():
            self.steer_submitted.emit(text)
        else:
            self.goal_submitted.emit(text)

    def _on_quick_key_save(self) -> None:
        key = self._quick_key_input.text().strip()
        if not key:
            return
        self._quick_key_input.clear()
        self.quick_key_submitted.emit(key)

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

    def _on_hide_clicked(self) -> None:
        self.dismiss()
        self.hide_requested.emit()

    def mouseMoveEvent(self, event) -> None:
        if self._draggable and self._drag_offset is not None:
            self._user_moved = True
        super().mouseMoveEvent(event)

    def keyPressEvent(self, event: QKeyEvent) -> None:
        if event.key() == Qt.Key.Key_Escape:
            self._on_hide_clicked()
            event.accept()
            return
        super().keyPressEvent(event)


# Compatibility aliases
LiquidChatBox = LiquidCommandBar
SpotlightCommandBar = LiquidCommandBar

__all__ = ["LiquidChatBox", "LiquidCommandBar", "SpotlightCommandBar"]
