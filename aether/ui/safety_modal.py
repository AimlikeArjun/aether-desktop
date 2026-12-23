"""Minimal liquid-glass review pause modal (`SafetyModal`) for destructive actions."""

from __future__ import annotations

from PySide6.QtCore import Qt, Signal
from PySide6.QtGui import QColor, QFont, QGuiApplication, QKeyEvent
from PySide6.QtWidgets import (
    QFrame,
    QHBoxLayout,
    QLabel,
    QPushButton,
    QVBoxLayout,
    QWidget,
)

from aether.models import RiskLevel, SafetyPromptRequest
from aether.ui.icons import render_svg_pixmap
from aether.ui.theme import LiquidGlassPanel, TOKENS, make_font


class SafetyModal(LiquidGlassPanel):
    """Obsidian translucent confirmation card pausing before destructive actions."""

    decision_made = Signal(str, bool)  # (request_id, approved)
    approved = Signal(str)
    denied = Signal(str)

    def __init__(self, parent: QWidget | None = None) -> None:
        super().__init__(
            radius=20.0,
            backdrop=TOKENS["dwm.acrylic"],
            opacity=0.92,
            exclude_from_capture=True,
            no_activate=False,
            draggable=True,
            stay_on_top=True,
            tool_window=True,
            parent=parent,
        )
        self.setObjectName("SafetyModal")
        self.setFixedWidth(440)
        self._current_request: SafetyPromptRequest | None = None
        self._build_ui()

    def _build_ui(self) -> None:
        root = QVBoxLayout(self)
        root.setContentsMargins(20, 18, 20, 18)
        root.setSpacing(14)

        # Header row: shield icon + title + risk badge
        header = QHBoxLayout()
        header.setSpacing(10)

        self._icon_lbl = QLabel()
        self._icon_lbl.setPixmap(render_svg_pixmap("shield_alert", size=18, color=TOKENS["state.danger"]))
        header.addWidget(self._icon_lbl)

        title = QLabel("Review Before Continuing")
        title.setFont(make_font(14, QFont.Weight.DemiBold))
        header.addWidget(title)
        header.addStretch(1)

        self._risk_badge = QLabel("DESTRUCTIVE")
        self._risk_badge.setFont(make_font(10, QFont.Weight.DemiBold, mono=True))
        self._risk_badge.setStyleSheet(
            "background: rgba(248, 113, 113, 0.16);"
            "border: 1px solid rgba(248, 113, 113, 0.42);"
            "border-radius: 7px;"
            "padding: 2px 8px;"
            "color: #FCA5A5;"
        )
        header.addWidget(self._risk_badge)
        root.addLayout(header)

        # Action summary card
        card = QFrame()
        card.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.045);"
            "  border: 1px solid rgba(255, 255, 255, 0.085);"
            "  border-radius: 13px;"
            "}"
        )
        card_lay = QVBoxLayout(card)
        card_lay.setContentsMargins(14, 12, 14, 12)
        card_lay.setSpacing(8)

        meta_row = QHBoxLayout()
        meta_row.setSpacing(8)

        self._cursor_dot = QLabel("●")
        self._cursor_dot.setStyleSheet("color: #38BDF8; font-size: 11px;")
        meta_row.addWidget(self._cursor_dot)

        self._cursor_lbl = QLabel("Navigator")
        self._cursor_lbl.setFont(make_font(12, QFont.Weight.DemiBold))
        meta_row.addWidget(self._cursor_lbl)

        self._action_pill = QLabel("action")
        self._action_pill.setFont(make_font(11, QFont.Weight.Medium, mono=True))
        self._action_pill.setStyleSheet(
            "background: rgba(255, 255, 255, 0.07);"
            "border-radius: 6px;"
            "padding: 2px 7px;"
            "color: #CBD5E1;"
        )
        meta_row.addWidget(self._action_pill)
        meta_row.addStretch(1)
        card_lay.addLayout(meta_row)

        self._summary_lbl = QLabel("")
        self._summary_lbl.setWordWrap(True)
        self._summary_lbl.setFont(make_font(13, QFont.Weight.Normal))
        self._summary_lbl.setStyleSheet("color: #F4F6FA;")
        card_lay.addWidget(self._summary_lbl)

        self._reason_lbl = QLabel("")
        self._reason_lbl.setWordWrap(True)
        self._reason_lbl.setFont(make_font(12, QFont.Weight.Normal))
        self._reason_lbl.setStyleSheet("color: #9CA3B4;")
        card_lay.addWidget(self._reason_lbl)

        root.addWidget(card)

        # Footer buttons
        footer = QHBoxLayout()
        footer.setSpacing(10)

        hint = QLabel("Esc to deny")
        hint.setProperty("mono", True)
        hint.setStyleSheet("color: #646C7E;")
        footer.addWidget(hint)
        footer.addStretch(1)

        self._deny_btn = QPushButton("Deny")
        self._deny_btn.setProperty("variant", "danger")
        self._deny_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._deny_btn.clicked.connect(lambda: self._resolve(False))
        footer.addWidget(self._deny_btn)

        self._approve_btn = QPushButton("Approve")
        self._approve_btn.setProperty("variant", "primary")
        self._approve_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._approve_btn.clicked.connect(lambda: self._resolve(True))
        footer.addWidget(self._approve_btn)

        root.addLayout(footer)

    # -- Public API ---------------------------------------------------------

    def present_request(
        self,
        request: SafetyPromptRequest,
        *,
        cursor_name: str = "",
        cursor_color: str = "#38BDF8",
    ) -> None:
        """Populate and present the translucent review pause card."""
        self._current_request = request

        is_destructive = request.risk_level == RiskLevel.DESTRUCTIVE
        risk_color = TOKENS["state.danger"] if is_destructive else TOKENS["state.yield"]
        self.set_accent_rim(risk_color, 0.80)
        self.set_ambient_glow(risk_color, 0.45)

        self._icon_lbl.setPixmap(render_svg_pixmap("shield_alert", size=18, color=risk_color))
        self._risk_badge.setText(request.risk_level.value.upper())
        if is_destructive:
            self._risk_badge.setStyleSheet(
                "background: rgba(248, 113, 113, 0.16);"
                "border: 1px solid rgba(248, 113, 113, 0.42);"
                "border-radius: 7px; padding: 2px 8px; color: #FCA5A5;"
            )
        else:
            self._risk_badge.setStyleSheet(
                "background: rgba(251, 191, 36, 0.14);"
                "border: 1px solid rgba(251, 191, 36, 0.40);"
                "border-radius: 7px; padding: 2px 8px; color: #FDE68A;"
            )

        self._cursor_dot.setStyleSheet(f"color: {QColor(cursor_color).name()}; font-size: 11px;")
        self._cursor_lbl.setText(cursor_name or request.cursor_id)

        act = request.action
        action_desc = act.action
        if act.tool_name:
            action_desc = f"tool:{act.tool_name}"
        elif act.keys:
            action_desc = "+".join(act.keys)
        self._action_pill.setText(action_desc)

        self._summary_lbl.setText(request.summary or act.reason or f"Execute {action_desc}")

        reason_parts: list[str] = []
        if act.target_label:
            reason_parts.append(f"Target: {act.target_label}")
        if request.verdict and request.verdict.feedback:
            reason_parts.append(f"Auditor: {request.verdict.feedback}")
        elif act.reason and act.reason != request.summary:
            reason_parts.append(act.reason)
        self._reason_lbl.setText("  ·  ".join(reason_parts))
        self._reason_lbl.setVisible(bool(reason_parts))

        self.adjustSize()
        self._center_on_screen()
        self.show()
        self.raise_()
        self.activateWindow()

    def _center_on_screen(self) -> None:
        screen = QGuiApplication.primaryScreen()
        if screen is None:
            return
        avail = screen.availableGeometry()
        x = avail.left() + (avail.width() - self.width()) // 2
        y = avail.top() + (avail.height() - self.height()) // 2
        self.move(x, y)

    def _resolve(self, approved: bool) -> None:
        req = self._current_request
        self._current_request = None
        self.hide()
        if req is not None:
            self.decision_made.emit(req.request_id, approved)
            if approved:
                self.approved.emit(req.request_id)
            else:
                self.denied.emit(req.request_id)

    def keyPressEvent(self, event: QKeyEvent) -> None:
        if event.key() == Qt.Key.Key_Escape:
            self._resolve(False)
            event.accept()
            return
        super().keyPressEvent(event)


__all__ = ["SafetyModal"]
