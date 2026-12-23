"""Minimal obsidian liquid-glass Settings Dialog (`SettingsDialog`) with 3 clean tabs.

Tabs:
1. Gemini Keys (Free Tier) — Multi-project Google AI Studio API key pool (masked),
   explicit free-quota multiplication tip, 1-click async "Test Key", model waterfall
   presets, and paid `computer_use` opt-in switch.
2. Swarm & Glass — Max cursors slider (1-8) with elastic 1->N->1 scaling note, idle
   return delay, liquid glass opacity slider, audio audit toggle, and destructive-action
   review pause toggle.
3. Expert Packs — List installed packs (`General Windows`, `FL Studio`, custom packs)
   with enable toggles, 1-click "Install FL Studio Bridge", and "+ New Expert Pack"
   creator form so the user can make Aether an expert in any application.
"""

from __future__ import annotations

import asyncio
from typing import Any, Callable

from PySide6.QtCore import QSize, Qt, QThread, Signal
from PySide6.QtGui import QFont, QGuiApplication, QKeyEvent
from PySide6.QtWidgets import (
    QCheckBox,
    QFrame,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QPlainTextEdit,
    QPushButton,
    QScrollArea,
    QSlider,
    QStackedWidget,
    QVBoxLayout,
    QWidget,
)

from aether.config import (
    DEFAULT_AUDITOR_MODELS,
    DEFAULT_PLANNER_MODELS,
    DEFAULT_WORKER_MODELS,
    AetherConfig,
    ApiKeyEntry,
    mask_key,
)
from aether.models import ExpertPackInfo
from aether.ui.icons import make_icon, render_svg_pixmap
from aether.ui.theme import LiquidGlassPanel, TOKENS, make_font

# Model waterfall presets for 1-click switching
_WATERFALL_PRESETS: dict[str, tuple[list[str], list[str], list[str]]] = {
    "Free Default (2026)": (
        list(DEFAULT_WORKER_MODELS),
        list(DEFAULT_PLANNER_MODELS),
        list(DEFAULT_AUDITOR_MODELS),
    ),
    "Ultra-Fast Lite": (
        ["gemini-3.5-flash-lite", "gemini-3.1-flash-lite"],
        ["gemini-3.5-flash-lite", "gemini-helium"],
        ["gemini-decision-2", "gemini-3.5-flash-lite"],
    ),
    "Deep Reasoning": (
        ["gemini-helium", "gemini-3.5-flash-lite"],
        ["gemini-4-hydrogen", "gemini-helium", "gemini-3.8-flash"],
        ["gemini-decision-2", "gemini-decision-1", "gemini-helium"],
    ),
}


class _KeyTestThread(QThread):
    """Non-blocking background worker for testing a Google AI Studio API key."""

    finished_result = Signal(int, bool, str)  # (row_idx, ok, message)

    def __init__(
        self,
        row_idx: int,
        api_key: str,
        tester: Callable[[str], Any] | None = None,
        parent: QWidget | None = None,
    ) -> None:
        super().__init__(parent)
        self._row_idx = row_idx
        self._api_key = api_key
        self._tester = tester

    @staticmethod
    def _unpack_result(res: Any) -> tuple[bool, str]:
        if isinstance(res, dict):
            ok = bool(res.get("ok", False))
            msg = str(res.get("message") or res.get("error") or ("Connected" if ok else "Rejected"))
            return ok, msg
        if isinstance(res, tuple) and len(res) >= 2:
            return bool(res[0]), str(res[1])
        if isinstance(res, bool):
            return res, "Valid" if res else "Rejected"
        return bool(res), str(res or "Valid")

    def run(self) -> None:
        key = (self._api_key or "").strip()
        if not key:
            self.finished_result.emit(self._row_idx, False, "Empty key")
            return

        try:
            if self._tester is not None:
                res = self._tester(key)
                if asyncio.iscoroutine(res):
                    res = asyncio.run(res)
                ok, msg = self._unpack_result(res)
                self.finished_result.emit(self._row_idx, ok, msg)
                return

            # Try project's GeminiKeyPool.test_key on a fresh instance
            try:
                from aether.core.gemini_pool import GeminiKeyPool

                pool = GeminiKeyPool(AetherConfig())
                res = asyncio.run(pool.test_key(key))
                ok, msg = self._unpack_result(res)
                self.finished_result.emit(self._row_idx, ok, msg)
                return
            except ImportError:
                pass

            # Lightweight fallback via google-genai SDK if installed
            try:
                from google import genai

                client = genai.Client(api_key=key)
                next(iter(client.models.list()), None)
                self.finished_result.emit(self._row_idx, True, "Connected")
                return
            except ImportError:
                looks_valid = key.startswith("AIza") and len(key) >= 24
                msg = "Format OK (install google-genai to verify live)" if looks_valid else "Invalid key format"
                self.finished_result.emit(self._row_idx, looks_valid, msg)
                return
        except Exception as exc:
            self.finished_result.emit(self._row_idx, False, f"{type(exc).__name__}: {str(exc)[:48]}")


class SettingsDialog(LiquidGlassPanel):
    """Minimal obsidian frosted liquid-glass Settings modal."""

    config_saved = Signal(object)            # AetherConfig
    install_fl_bridge_requested = Signal()
    custom_expert_created = Signal(dict)     # payload for ExpertRegistry.create_custom_expert

    def __init__(
        self,
        *,
        config: AetherConfig | None = None,
        experts: list[ExpertPackInfo] | None = None,
        key_tester: Callable[[str], Any] | None = None,
        fl_bridge_installer: Callable[[], Any] | None = None,
        custom_expert_creator: Callable[[dict[str, Any]], Any] | None = None,
        parent: QWidget | None = None,
    ) -> None:
        super().__init__(
            radius=22.0,
            backdrop=TOKENS["dwm.mica"],
            opacity=0.92,
            exclude_from_capture=True,
            no_activate=False,
            draggable=True,
            stay_on_top=True,
            tool_window=False,
            parent=parent,
        )
        self.setObjectName("SettingsDialog")
        self.setFixedSize(650, 560)

        self._config = (config or AetherConfig()).model_copy(deep=True)
        self._experts: list[ExpertPackInfo] = list(experts or [])
        self._key_entries: list[ApiKeyEntry] = [k.model_copy() for k in self._config.api_keys]
        self._key_status: dict[int, tuple[bool | None, str]] = {}
        self._key_tester = key_tester
        self._fl_bridge_installer = fl_bridge_installer
        self._custom_expert_creator = custom_expert_creator
        self._test_threads: list[_KeyTestThread] = []
        self._expert_checks: dict[str, QCheckBox] = {}
        self._tab_buttons: list[QPushButton] = []

        self._build_ui()
        self.load_from_config(self._config, self._experts)

    # -- Layout Construction ------------------------------------------------

    def _build_ui(self) -> None:
        root = QVBoxLayout(self)
        root.setContentsMargins(22, 18, 22, 18)
        root.setSpacing(14)

        # Header
        header = QHBoxLayout()
        header.setSpacing(10)

        glyph = QLabel()
        glyph.setPixmap(render_svg_pixmap("sparkles", size=18, color=TOKENS["accent.primary"]))
        header.addWidget(glyph)

        title = QLabel("Aether Settings")
        title.setFont(make_font(15, QFont.Weight.DemiBold))
        header.addWidget(title)
        header.addStretch(1)

        close_btn = QPushButton()
        close_btn.setIcon(make_icon("x", size=15, color="#9CA3B4"))
        close_btn.setIconSize(QSize(15, 15))
        close_btn.setFixedSize(28, 28)
        close_btn.setProperty("variant", "ghost")
        close_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        close_btn.clicked.connect(self.hide)
        header.addWidget(close_btn)
        root.addLayout(header)

        # Clean segmented 3-tab selector
        tab_bar = QFrame()
        tab_bar.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.04);"
            "  border: 1px solid rgba(255, 255, 255, 0.08);"
            "  border-radius: 11px;"
            "}"
        )
        tab_lay = QHBoxLayout(tab_bar)
        tab_lay.setContentsMargins(3, 3, 3, 3)
        tab_lay.setSpacing(3)

        tabs_meta = [
            ("Gemini Keys (Free Tier)", "key"),
            ("Swarm & Glass", "sliders"),
            ("Expert Packs", "layers"),
        ]
        for idx, (label, icon_name) in enumerate(tabs_meta):
            btn = QPushButton(f"  {label}")
            btn.setIcon(make_icon(icon_name, size=14, color="#CBD5E1"))
            btn.setIconSize(QSize(14, 14))
            btn.setFixedHeight(32)
            btn.setCursor(Qt.CursorShape.PointingHandCursor)
            btn.clicked.connect(lambda _c=False, i=idx: self._switch_tab(i))
            tab_lay.addWidget(btn, 1)
            self._tab_buttons.append(btn)
        root.addWidget(tab_bar)

        # Tab pages
        self._stack = QStackedWidget()
        self._stack.addWidget(self._build_keys_tab())
        self._stack.addWidget(self._build_swarm_tab())
        self._stack.addWidget(self._build_experts_tab())
        root.addWidget(self._stack, 1)

        # Footer
        footer_div = QFrame()
        footer_div.setFixedHeight(1)
        footer_div.setStyleSheet("background: rgba(255, 255, 255, 0.07); border: none;")
        root.addWidget(footer_div)

        footer = QHBoxLayout()
        footer.setSpacing(10)
        self._footer_note = QLabel("Stored locally only · Keys are always masked")
        self._footer_note.setFont(make_font(11, QFont.Weight.Normal))
        self._footer_note.setStyleSheet("color: #646C7E;")
        footer.addWidget(self._footer_note)
        footer.addStretch(1)

        cancel_btn = QPushButton("Cancel")
        cancel_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        cancel_btn.clicked.connect(self.hide)
        footer.addWidget(cancel_btn)

        save_btn = QPushButton("Save Changes")
        save_btn.setProperty("variant", "primary")
        save_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        save_btn.clicked.connect(self._on_save)
        footer.addWidget(save_btn)
        root.addLayout(footer)

        self._switch_tab(0)

    # -- Tab 1: Gemini Keys (Free Tier) -------------------------------------

    def _build_keys_tab(self) -> QWidget:
        page = QWidget()
        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setFrameShape(QFrame.Shape.NoFrame)

        inner = QWidget()
        lay = QVBoxLayout(inner)
        lay.setContentsMargins(0, 4, 4, 4)
        lay.setSpacing(12)

        # Free Tier quota tip banner
        tip = QFrame()
        tip.setStyleSheet(
            "QFrame {"
            "  background: rgba(56, 189, 248, 0.08);"
            "  border: 1px solid rgba(56, 189, 248, 0.22);"
            "  border-radius: 12px;"
            "}"
        )
        tip_lay = QVBoxLayout(tip)
        tip_lay.setContentsMargins(12, 10, 12, 10)
        tip_lay.setSpacing(3)
        tip_title = QLabel("Multiply Free Quota Across GCP Projects ($0)")
        tip_title.setFont(make_font(12, QFont.Weight.DemiBold))
        tip_title.setStyleSheet("color: #BAE6FD;")
        tip_body = QLabel(
            "Create Google AI Studio API keys inside separate Google Cloud projects. "
            "Aether rotates keys automatically on 429 rate limits and never uploads or logs raw keys."
        )
        tip_body.setWordWrap(True)
        tip_body.setFont(make_font(11, QFont.Weight.Normal))
        tip_body.setStyleSheet("color: #9CA3B4;")
        tip_lay.addWidget(tip_title)
        tip_lay.addWidget(tip_body)
        lay.addWidget(tip)

        # Configured keys list container
        self._keys_container = QVBoxLayout()
        self._keys_container.setSpacing(6)
        lay.addLayout(self._keys_container)

        # Inline add key bar
        add_card = QFrame()
        add_card.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.035);"
            "  border: 1px solid rgba(255, 255, 255, 0.075);"
            "  border-radius: 12px;"
            "}"
        )
        add_lay = QHBoxLayout(add_card)
        add_lay.setContentsMargins(10, 9, 10, 9)
        add_lay.setSpacing(8)

        self._new_key_label = QLineEdit()
        self._new_key_label.setPlaceholderText("Project label (e.g. Project 1)")
        self._new_key_label.setFixedWidth(150)
        add_lay.addWidget(self._new_key_label)

        self._new_key_secret = QLineEdit()
        self._new_key_secret.setEchoMode(QLineEdit.EchoMode.Password)
        self._new_key_secret.setPlaceholderText("Paste Google AI Studio key (AIza...)")
        add_lay.addWidget(self._new_key_secret, 1)

        add_btn = QPushButton("Add")
        add_btn.setIcon(make_icon("plus", size=13, color="#F0F9FF"))
        add_btn.setProperty("variant", "primary")
        add_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        add_btn.clicked.connect(self._on_add_key)
        add_lay.addWidget(add_btn)
        lay.addWidget(add_card)

        # Model waterfall presets
        wf_header = QHBoxLayout()
        wf_lbl = QLabel("Model Waterfall Presets")
        wf_lbl.setFont(make_font(12, QFont.Weight.DemiBold))
        wf_header.addWidget(wf_lbl)
        wf_header.addStretch(1)
        for preset_name in _WATERFALL_PRESETS:
            pbtn = QPushButton(preset_name)
            pbtn.setFont(make_font(11, QFont.Weight.Medium))
            pbtn.setFixedHeight(24)
            pbtn.setCursor(Qt.CursorShape.PointingHandCursor)
            pbtn.clicked.connect(lambda _c=False, n=preset_name: self._apply_waterfall_preset(n))
            wf_header.addWidget(pbtn)
        lay.addLayout(wf_header)

        wf_card = QFrame()
        wf_card.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.03);"
            "  border: 1px solid rgba(255, 255, 255, 0.07);"
            "  border-radius: 12px;"
            "}"
        )
        wf_lay = QVBoxLayout(wf_card)
        wf_lay.setContentsMargins(12, 10, 12, 10)
        wf_lay.setSpacing(7)

        self._worker_models_edit = self._add_labeled_input(wf_lay, "Worker", "gemini-3.5-flash-lite, gemini-3.1-flash-lite")
        self._planner_models_edit = self._add_labeled_input(wf_lay, "Planner", "gemini-helium, gemini-4-hydrogen")
        self._auditor_models_edit = self._add_labeled_input(wf_lay, "Auditor", "gemini-decision-2, gemini-decision-1")
        lay.addWidget(wf_card)

        # Paid computer_use opt-in toggle
        self._computer_use_chk = QCheckBox(
            "Enable native Gemini computer_use tool (opt-in — requires paid Tier-1 API key)"
        )
        self._computer_use_chk.setFont(make_font(12, QFont.Weight.Normal))
        lay.addWidget(self._computer_use_chk)

        lay.addStretch(1)
        scroll.setWidget(inner)

        outer = QVBoxLayout(page)
        outer.setContentsMargins(0, 0, 0, 0)
        outer.addWidget(scroll)
        return page

    # -- Tab 2: Swarm & Glass -----------------------------------------------

    def _build_swarm_tab(self) -> QWidget:
        page = QWidget()
        lay = QVBoxLayout(page)
        lay.setContentsMargins(2, 6, 2, 4)
        lay.setSpacing(14)

        # Max cursors slider + elastic scaling card
        cursors_card = QFrame()
        cursors_card.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.035);"
            "  border: 1px solid rgba(255, 255, 255, 0.075);"
            "  border-radius: 13px;"
            "}"
        )
        c_lay = QVBoxLayout(cursors_card)
        c_lay.setContentsMargins(14, 12, 14, 12)
        c_lay.setSpacing(8)

        c_top = QHBoxLayout()
        c_title = QLabel("Max Parallel Cursors")
        c_title.setFont(make_font(13, QFont.Weight.DemiBold))
        c_top.addWidget(c_title)
        c_top.addStretch(1)
        self._max_cursors_val = QLabel("5 cursors")
        self._max_cursors_val.setFont(make_font(12, QFont.Weight.DemiBold, mono=True))
        self._max_cursors_val.setStyleSheet("color: #38BDF8;")
        c_top.addWidget(self._max_cursors_val)
        c_lay.addLayout(c_top)

        self._max_cursors_slider = QSlider(Qt.Orientation.Horizontal)
        self._max_cursors_slider.setRange(1, 8)
        self._max_cursors_slider.valueChanged.connect(
            lambda v: self._max_cursors_val.setText(f"{v} cursor{'s' if v != 1 else ''}")
        )
        c_lay.addWidget(self._max_cursors_slider)

        elastic_note = QLabel(
            "Elastic 1 → N → 1 Scaling: Aether starts with 1 cursor for sequential launch/navigation, "
            "bursts up to your max only when truly parallel subtasks are ready, and smoothly glides "
            "idle cursors back into the right-side dock."
        )
        elastic_note.setWordWrap(True)
        elastic_note.setFont(make_font(11, QFont.Weight.Normal))
        elastic_note.setStyleSheet("color: #9CA3B4;")
        c_lay.addWidget(elastic_note)
        lay.addWidget(cursors_card)

        # Idle return delay + Dock opacity sliders
        sliders_card = QFrame()
        sliders_card.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.035);"
            "  border: 1px solid rgba(255, 255, 255, 0.075);"
            "  border-radius: 13px;"
            "}"
        )
        s_lay = QVBoxLayout(sliders_card)
        s_lay.setContentsMargins(14, 12, 14, 12)
        s_lay.setSpacing(10)

        idle_top = QHBoxLayout()
        idle_lbl = QLabel("Idle Return-to-Dock Delay")
        idle_lbl.setFont(make_font(12, QFont.Weight.DemiBold))
        idle_top.addWidget(idle_lbl)
        idle_top.addStretch(1)
        self._idle_val = QLabel("2.5 s")
        self._idle_val.setFont(make_font(11, QFont.Weight.Medium, mono=True))
        self._idle_val.setStyleSheet("color: #CBD5E1;")
        idle_top.addWidget(self._idle_val)
        s_lay.addLayout(idle_top)

        self._idle_slider = QSlider(Qt.Orientation.Horizontal)
        self._idle_slider.setRange(500, 10000)
        self._idle_slider.setSingleStep(250)
        self._idle_slider.valueChanged.connect(lambda v: self._idle_val.setText(f"{v / 1000.0:.2f} s"))
        s_lay.addWidget(self._idle_slider)

        op_top = QHBoxLayout()
        op_lbl = QLabel("Liquid Glass Opacity")
        op_lbl.setFont(make_font(12, QFont.Weight.DemiBold))
        op_top.addWidget(op_lbl)
        op_top.addStretch(1)
        self._opacity_val = QLabel("88%")
        self._opacity_val.setFont(make_font(11, QFont.Weight.Medium, mono=True))
        self._opacity_val.setStyleSheet("color: #CBD5E1;")
        op_top.addWidget(self._opacity_val)
        s_lay.addLayout(op_top)

        self._opacity_slider = QSlider(Qt.Orientation.Horizontal)
        self._opacity_slider.setRange(40, 100)
        self._opacity_slider.valueChanged.connect(lambda v: self._opacity_val.setText(f"{v}%"))
        s_lay.addWidget(self._opacity_slider)
        lay.addWidget(sliders_card)

        # Safety & Auditor toggles
        toggles_card = QFrame()
        toggles_card.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.035);"
            "  border: 1px solid rgba(255, 255, 255, 0.075);"
            "  border-radius: 13px;"
            "}"
        )
        t_lay = QVBoxLayout(toggles_card)
        t_lay.setContentsMargins(14, 12, 14, 12)
        t_lay.setSpacing(10)

        self._audio_audit_chk = QCheckBox(
            "Enable Audio-Aware Auditor (WASAPI loopback DSP check for FL Studio & DAWs)"
        )
        self._audio_audit_chk.setFont(make_font(12, QFont.Weight.Normal))
        t_lay.addWidget(self._audio_audit_chk)

        self._destructive_pause_chk = QCheckBox(
            "Pause and ask before destructive actions (delete, overwrite, send, terminal)"
        )
        self._destructive_pause_chk.setFont(make_font(12, QFont.Weight.Normal))
        t_lay.addWidget(self._destructive_pause_chk)
        lay.addWidget(toggles_card)

        lay.addStretch(1)
        return page

    # -- Tab 3: Expert Packs ------------------------------------------------

    def _build_experts_tab(self) -> QWidget:
        page = QWidget()
        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setFrameShape(QFrame.Shape.NoFrame)

        inner = QWidget()
        lay = QVBoxLayout(inner)
        lay.setContentsMargins(0, 4, 4, 4)
        lay.setSpacing(12)

        # Top action strip: FL Studio Bridge installer + New Expert Pack button
        action_card = QFrame()
        action_card.setStyleSheet(
            "QFrame {"
            "  background: rgba(255, 255, 255, 0.035);"
            "  border: 1px solid rgba(255, 255, 255, 0.08);"
            "  border-radius: 12px;"
            "}"
        )
        ac_lay = QHBoxLayout(action_card)
        ac_lay.setContentsMargins(12, 10, 12, 10)
        ac_lay.setSpacing(8)

        fl_btn = QPushButton("  Install FL Studio Bridge")
        fl_btn.setIcon(make_icon("music", size=14, color="#FBBF24"))
        fl_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        fl_btn.clicked.connect(self._on_install_fl_bridge)
        ac_lay.addWidget(fl_btn)

        self._new_expert_toggle_btn = QPushButton("  + New Expert Pack")
        self._new_expert_toggle_btn.setProperty("variant", "primary")
        self._new_expert_toggle_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._new_expert_toggle_btn.clicked.connect(self._toggle_new_expert_form)
        ac_lay.addWidget(self._new_expert_toggle_btn)

        ac_lay.addStretch(1)
        lay.addWidget(action_card)

        self._expert_feedback = QLabel("")
        self._expert_feedback.setVisible(False)
        self._expert_feedback.setWordWrap(True)
        self._expert_feedback.setFont(make_font(11, QFont.Weight.Medium))
        self._expert_feedback.setStyleSheet("color: #34D399;")
        lay.addWidget(self._expert_feedback)

        # Collapsible "+ New Expert Pack" creator form
        self._new_expert_form = QFrame()
        self._new_expert_form.setVisible(False)
        self._new_expert_form.setStyleSheet(
            "QFrame {"
            "  background: rgba(56, 189, 248, 0.055);"
            "  border: 1px solid rgba(56, 189, 248, 0.24);"
            "  border-radius: 13px;"
            "}"
        )
        f_lay = QVBoxLayout(self._new_expert_form)
        f_lay.setContentsMargins(14, 12, 14, 12)
        f_lay.setSpacing(8)

        f_title = QLabel("Create Custom Expert Pack (Teach Aether Any App)")
        f_title.setFont(make_font(12, QFont.Weight.DemiBold))
        f_title.setStyleSheet("color: #BAE6FD;")
        f_lay.addWidget(f_title)

        self._exp_name = self._add_labeled_input(f_lay, "Pack Name", "e.g. Blender 3D")
        self._exp_desc = self._add_labeled_input(f_lay, "Description", "Short summary of what this expert knows")
        self._exp_procs = self._add_labeled_input(f_lay, "Processes", "e.g. blender.exe")
        self._exp_keywords = self._add_labeled_input(f_lay, "Keywords", "e.g. blender, 3d, mesh, render")
        self._exp_rubric = self._add_labeled_input(f_lay, "Auditor Rubric", "What the Auditor should verify")

        know_lbl = QLabel("Domain Playbook (Markdown)")
        know_lbl.setFont(make_font(11, QFont.Weight.Medium))
        know_lbl.setStyleSheet("color: #9CA3B4;")
        f_lay.addWidget(know_lbl)

        self._exp_knowledge = QPlainTextEdit()
        self._exp_knowledge.setPlaceholderText(
            "Tips, workflows, shortcuts, and best practices injected as soft guidance..."
        )
        self._exp_knowledge.setFixedHeight(78)
        f_lay.addWidget(self._exp_knowledge)

        form_btns = QHBoxLayout()
        form_btns.addStretch(1)
        cancel_exp = QPushButton("Cancel")
        cancel_exp.clicked.connect(self._toggle_new_expert_form)
        form_btns.addWidget(cancel_exp)

        create_exp = QPushButton("Create Expert Pack")
        create_exp.setProperty("variant", "primary")
        create_exp.clicked.connect(self._on_create_custom_expert)
        form_btns.addWidget(create_exp)
        f_lay.addLayout(form_btns)

        lay.addWidget(self._new_expert_form)

        # Installed packs list
        self._experts_container = QVBoxLayout()
        self._experts_container.setSpacing(7)
        lay.addLayout(self._experts_container)

        lay.addStretch(1)
        scroll.setWidget(inner)

        outer = QVBoxLayout(page)
        outer.setContentsMargins(0, 0, 0, 0)
        outer.addWidget(scroll)
        return page

    # -- Helper Builders ----------------------------------------------------

    def _add_labeled_input(
        self,
        parent_layout: QVBoxLayout,
        label: str,
        placeholder: str,
    ) -> QLineEdit:
        row = QHBoxLayout()
        row.setSpacing(8)
        lbl = QLabel(label)
        lbl.setFixedWidth(92)
        lbl.setFont(make_font(11, QFont.Weight.Medium))
        lbl.setStyleSheet("color: #9CA3B4;")
        row.addWidget(lbl)

        edit = QLineEdit()
        edit.setPlaceholderText(placeholder)
        row.addWidget(edit, 1)
        parent_layout.addLayout(row)
        return edit

    def _switch_tab(self, index: int) -> None:
        self._stack.setCurrentIndex(index)
        for i, btn in enumerate(self._tab_buttons):
            if i == index:
                btn.setStyleSheet(
                    "QPushButton {"
                    "  background: rgba(255, 255, 255, 0.11);"
                    "  border: 1px solid rgba(255, 255, 255, 0.16);"
                    "  border-radius: 8px;"
                    "  color: #F4F6FA;"
                    "  font-weight: 600;"
                    "}"
                )
            else:
                btn.setStyleSheet(
                    "QPushButton {"
                    "  background: transparent;"
                    "  border: 1px solid transparent;"
                    "  border-radius: 8px;"
                    "  color: #8C95A8;"
                    "}"
                    "QPushButton:hover { color: #E2E8F0; }"
                )

    # -- Public Data Loading ------------------------------------------------

    def load_from_config(
        self,
        cfg: AetherConfig,
        experts: list[ExpertPackInfo] | None = None,
    ) -> None:
        """Populate every control from an `AetherConfig` + installed `ExpertPackInfo` list."""
        self._config = cfg.model_copy(deep=True)
        self._key_entries = [k.model_copy() for k in self._config.api_keys]
        self._key_status.clear()

        if experts is not None:
            self._experts = list(experts)

        # Tab 1
        self._rebuild_key_rows()
        self._worker_models_edit.setText(", ".join(self._config.worker_models))
        self._planner_models_edit.setText(", ".join(self._config.planner_models))
        self._auditor_models_edit.setText(", ".join(self._config.auditor_models))
        self._computer_use_chk.setChecked(self._config.use_native_computer_use)

        # Tab 2
        self._max_cursors_slider.setValue(self._config.max_cursors)
        self._idle_slider.setValue(self._config.min_idle_dock_ms)
        self._opacity_slider.setValue(int(round(self._config.dock_opacity * 100)))
        self._audio_audit_chk.setChecked(self._config.enable_audio_audit)
        self._destructive_pause_chk.setChecked(self._config.require_approval_for_destructive)

        # Tab 3
        self._rebuild_expert_rows()

    def show_centered(self) -> None:
        screen = QGuiApplication.primaryScreen()
        if screen is not None:
            avail = screen.availableGeometry()
            self.move(
                avail.left() + (avail.width() - self.width()) // 2,
                avail.top() + (avail.height() - self.height()) // 2,
            )
        self.show()
        self.raise_()
        self.activateWindow()

    # -- Key List Management ------------------------------------------------

    def _rebuild_key_rows(self) -> None:
        while self._keys_container.count():
            item = self._keys_container.takeAt(0)
            w = item.widget()
            if w is not None:
                w.deleteLater()

        if not self._key_entries:
            empty = QLabel("No API keys configured yet. Add 1–5 free Google AI Studio keys below.")
            empty.setFont(make_font(12, QFont.Weight.Normal))
            empty.setStyleSheet("color: #646C7E; padding: 6px 2px;")
            self._keys_container.addWidget(empty)
            return

        for idx, entry in enumerate(self._key_entries):
            row = QFrame()
            row.setStyleSheet(
                "QFrame {"
                "  background: rgba(255, 255, 255, 0.04);"
                "  border: 1px solid rgba(255, 255, 255, 0.075);"
                "  border-radius: 10px;"
                "}"
            )
            r_lay = QHBoxLayout(row)
            r_lay.setContentsMargins(10, 7, 10, 7)
            r_lay.setSpacing(8)

            chk = QCheckBox()
            chk.setChecked(entry.enabled)
            chk.toggled.connect(lambda checked, i=idx: self._toggle_key_enabled(i, checked))
            r_lay.addWidget(chk)

            lbl = QLabel(entry.label or f"Project {idx + 1}")
            lbl.setFont(make_font(12, QFont.Weight.DemiBold))
            lbl.setMinimumWidth(96)
            r_lay.addWidget(lbl)

            masked = QLabel(mask_key(entry.key))
            masked.setProperty("mono", True)
            masked.setStyleSheet("color: #9CA3B4;")
            r_lay.addWidget(masked)

            status_info = self._key_status.get(idx)
            status_lbl = QLabel("")
            status_lbl.setFont(make_font(11, QFont.Weight.Medium))
            if status_info is not None:
                ok, msg = status_info
                if ok is None:
                    status_lbl.setText("Testing…")
                    status_lbl.setStyleSheet("color: #9CA3B4;")
                elif ok:
                    status_lbl.setText(f"✓ {msg}")
                    status_lbl.setStyleSheet("color: #34D399;")
                else:
                    status_lbl.setText(f"✕ {msg}")
                    status_lbl.setStyleSheet("color: #F87171;")
            r_lay.addWidget(status_lbl, 1)

            test_btn = QPushButton("Test Key")
            test_btn.setFixedHeight(25)
            test_btn.setFont(make_font(11, QFont.Weight.Medium))
            test_btn.setCursor(Qt.CursorShape.PointingHandCursor)
            test_btn.clicked.connect(lambda _c=False, i=idx: self._on_test_key(i))
            r_lay.addWidget(test_btn)

            del_btn = QPushButton()
            del_btn.setIcon(make_icon("trash", size=13, color="#9CA3B4"))
            del_btn.setIconSize(QSize(13, 13))
            del_btn.setFixedSize(26, 26)
            del_btn.setProperty("variant", "ghost")
            del_btn.setCursor(Qt.CursorShape.PointingHandCursor)
            del_btn.clicked.connect(lambda _c=False, i=idx: self._on_remove_key(i))
            r_lay.addWidget(del_btn)

            self._keys_container.addWidget(row)

    def _toggle_key_enabled(self, idx: int, enabled: bool) -> None:
        if 0 <= idx < len(self._key_entries):
            self._key_entries[idx].enabled = enabled

    def _on_add_key(self) -> None:
        raw_key = self._new_key_secret.text().strip()
        if not raw_key:
            return
        label = self._new_key_label.text().strip() or f"Project {len(self._key_entries) + 1}"
        self._key_entries.append(
            ApiKeyEntry(
                label=label,
                key=raw_key,
                project_hint=label.lower().replace(" ", "-"),
                enabled=True,
            )
        )
        self._new_key_label.clear()
        self._new_key_secret.clear()
        self._rebuild_key_rows()

    def _on_remove_key(self, idx: int) -> None:
        if 0 <= idx < len(self._key_entries):
            self._key_entries.pop(idx)
            self._key_status.clear()
            self._rebuild_key_rows()

    def _on_test_key(self, idx: int) -> None:
        if not (0 <= idx < len(self._key_entries)):
            return
        self._key_status[idx] = (None, "Testing")
        self._rebuild_key_rows()

        worker = _KeyTestThread(idx, self._key_entries[idx].key, tester=self._key_tester, parent=self)
        worker.finished_result.connect(self._on_key_test_done)
        worker.finished.connect(lambda w=worker: self._cleanup_test_thread(w))
        self._test_threads.append(worker)
        worker.start()

    def _on_key_test_done(self, idx: int, ok: bool, message: str) -> None:
        self._key_status[idx] = (ok, message)
        self._rebuild_key_rows()

    def _cleanup_test_thread(self, worker: _KeyTestThread) -> None:
        if worker in self._test_threads:
            self._test_threads.remove(worker)
        worker.deleteLater()

    def _apply_waterfall_preset(self, preset_name: str) -> None:
        preset = _WATERFALL_PRESETS.get(preset_name)
        if not preset:
            return
        worker, planner, auditor = preset
        self._worker_models_edit.setText(", ".join(worker))
        self._planner_models_edit.setText(", ".join(planner))
        self._auditor_models_edit.setText(", ".join(auditor))

    # -- Expert Packs Management --------------------------------------------

    def _rebuild_expert_rows(self) -> None:
        self._expert_checks.clear()
        while self._experts_container.count():
            item = self._experts_container.takeAt(0)
            w = item.widget()
            if w is not None:
                w.deleteLater()

        packs = self._experts or [
            ExpertPackInfo(
                id="general_windows",
                name="General Windows",
                description="Autonomous Windows 11 desktop navigation, Start search, window snapping, and safe actions.",
                process_matchers=["explorer.exe"],
                enabled="general_windows" not in self._config.disabled_experts,
            ),
            ExpertPackInfo(
                id="fl_studio",
                name="FL Studio",
                description="Pro beatmaking & mixing pack with scale-locked MIDI generation, MIDI bridge, and audio auditor.",
                process_matchers=["FL64.exe", "FL.exe"],
                enabled="fl_studio" not in self._config.disabled_experts,
            ),
        ]

        for pack in packs:
            card = QFrame()
            card.setStyleSheet(
                "QFrame {"
                "  background: rgba(255, 255, 255, 0.038);"
                "  border: 1px solid rgba(255, 255, 255, 0.075);"
                "  border-radius: 12px;"
                "}"
            )
            c_lay = QVBoxLayout(card)
            c_lay.setContentsMargins(12, 10, 12, 10)
            c_lay.setSpacing(4)

            top = QHBoxLayout()
            chk = QCheckBox(pack.name)
            chk.setFont(make_font(13, QFont.Weight.DemiBold))
            is_enabled = pack.enabled and (pack.id not in self._config.disabled_experts)
            chk.setChecked(is_enabled)
            self._expert_checks[pack.id] = chk
            top.addWidget(chk)
            top.addStretch(1)

            if pack.process_matchers:
                proc = QLabel(", ".join(pack.process_matchers[:3]))
                proc.setProperty("mono", True)
                proc.setStyleSheet(
                    "background: rgba(255, 255, 255, 0.06);"
                    "border-radius: 6px; padding: 2px 7px; color: #9CA3B4;"
                )
                top.addWidget(proc)
            c_lay.addLayout(top)

            if pack.description:
                desc = QLabel(pack.description)
                desc.setWordWrap(True)
                desc.setFont(make_font(11, QFont.Weight.Normal))
                desc.setStyleSheet("color: #9CA3B4; padding-left: 24px;")
                c_lay.addWidget(desc)

            self._experts_container.addWidget(card)

    def _toggle_new_expert_form(self) -> None:
        self._new_expert_form.setVisible(not self._new_expert_form.isVisible())

    def _on_install_fl_bridge(self) -> None:
        self.install_fl_bridge_requested.emit()
        if self._fl_bridge_installer is not None:
            try:
                result = self._fl_bridge_installer()
                self._show_expert_feedback(str(result or "FL Studio Bridge scripts installed."), ok=True)
            except Exception as exc:
                self._show_expert_feedback(f"Bridge install note: {exc}", ok=False)
        else:
            self._show_expert_feedback("FL Studio Bridge installation requested.", ok=True)

    def _on_create_custom_expert(self) -> None:
        name = self._exp_name.text().strip()
        if not name:
            self._show_expert_feedback("Please enter a Pack Name first.", ok=False)
            return

        pack_id = "".join(ch.lower() if ch.isalnum() else "_" for ch in name).strip("_") or "custom_pack"
        procs = [p.strip() for p in self._exp_procs.text().split(",") if p.strip()]
        keywords = [k.strip() for k in self._exp_keywords.text().split(",") if k.strip()]
        payload = {
            "id": pack_id,
            "name": name,
            "description": self._exp_desc.text().strip(),
            "process_matchers": procs,
            "prompt_keywords": keywords,
            "knowledge_md": self._exp_knowledge.toPlainText().strip(),
            "shortcuts": {},
            "auditor_rubric": self._exp_rubric.text().strip(),
        }

        if self._custom_expert_creator is not None:
            try:
                self._custom_expert_creator(payload)
            except Exception as exc:
                self._show_expert_feedback(f"Failed to create pack: {exc}", ok=False)
                return

        self.custom_expert_created.emit(payload)
        self._experts.append(
            ExpertPackInfo(
                id=pack_id,
                name=name,
                description=payload["description"],
                process_matchers=procs,
                prompt_keywords=keywords,
                enabled=True,
                knowledge_text=payload["knowledge_md"],
                auditor_rubric=payload["auditor_rubric"],
            )
        )
        self._exp_name.clear()
        self._exp_desc.clear()
        self._exp_procs.clear()
        self._exp_keywords.clear()
        self._exp_rubric.clear()
        self._exp_knowledge.clear()
        self._new_expert_form.setVisible(False)
        self._rebuild_expert_rows()
        self._show_expert_feedback(f"Created custom Expert Pack '{name}'.", ok=True)

    def _show_expert_feedback(self, message: str, *, ok: bool = True) -> None:
        self._expert_feedback.setText(message)
        self._expert_feedback.setStyleSheet(f"color: {'#34D399' if ok else '#F87171'};")
        self._expert_feedback.setVisible(True)

    # -- Save & Close -------------------------------------------------------

    def build_config(self) -> AetherConfig:
        """Assemble updated `AetherConfig` from current dialog controls."""
        parse_list = lambda txt, default: [m.strip() for m in txt.split(",") if m.strip()] or list(default)
        disabled = [pid for pid, chk in self._expert_checks.items() if not chk.isChecked()]

        return self._config.model_copy(
            update={
                "api_keys": [k.model_copy() for k in self._key_entries],
                "worker_models": parse_list(self._worker_models_edit.text(), DEFAULT_WORKER_MODELS),
                "planner_models": parse_list(self._planner_models_edit.text(), DEFAULT_PLANNER_MODELS),
                "auditor_models": parse_list(self._auditor_models_edit.text(), DEFAULT_AUDITOR_MODELS),
                "use_native_computer_use": self._computer_use_chk.isChecked(),
                "max_cursors": self._max_cursors_slider.value(),
                "min_idle_dock_ms": self._idle_slider.value(),
                "dock_opacity": round(self._opacity_slider.value() / 100.0, 2),
                "enable_audio_audit": self._audio_audit_chk.isChecked(),
                "require_approval_for_destructive": self._destructive_pause_chk.isChecked(),
                "disabled_experts": disabled,
            }
        )

    def _on_save(self) -> None:
        updated = self.build_config()
        self._config = updated
        self.config_saved.emit(updated)
        self.hide()

    def keyPressEvent(self, event: QKeyEvent) -> None:
        if event.key() == Qt.Key.Key_Escape:
            self.hide()
            event.accept()
            return
        super().keyPressEvent(event)


__all__ = ["SettingsDialog"]
