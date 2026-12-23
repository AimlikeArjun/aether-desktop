"""Aether application entrypoint, Asyncio <-> Qt6 thread bridge, and UI wiring.

Architecture invariants enforced here:
1. Per-Monitor DPI v2 (`enable_per_monitor_dpi_v2`) is enabled BEFORE creating
   `QApplication` so multi-monitor coordinates and Win11 DWM glass stay crisp.
2. `AsyncBridge` runs a dedicated daemon thread hosting the `asyncio` event loop
   for `SwarmOrchestrator` and marshals every `SwarmEvent` onto the Qt GUI thread
   via queued Qt signals.
3. Dock slot pixel coordinates are cached in a lock-protected map on the Qt GUI
   thread so the background asyncio orchestrator never touches QWidget APIs off
   the main thread while cursors still launch/land on exact right-dock slots.
4. Instant Full Control: on `emergency_stop()`, `pause()`, human mouse takeover,
   or task completion (`finished`), Aether IMMEDIATELY calls
   `overlay_manager.hide_all()` and `safety_hooks.set_agents_active(False)` so
   zero overlay window or input hook ever interferes with mouse clicks or scroll.
5. Normal Quit (`×`): Chatbox `×`, Right Dock right-click `Quit`, and System Tray
   `Quit Aether` all route to `quit_app()`, which cleanly halts the orchestrator,
   hides overlays, unhooks Win32 hooks, and exits Qt.
"""

from __future__ import annotations

import asyncio
import inspect
import logging
import sys
import threading
from collections.abc import Callable
from pathlib import Path
from typing import Any

from PySide6.QtCore import QObject, Qt, QTimer, Signal
from PySide6.QtGui import QAction, QGuiApplication, QIcon
from PySide6.QtWidgets import QApplication, QMenu, QSystemTrayIcon

from aether import __app_name__, __version__
from aether.config import (
    AetherConfig,
    ApiKeyEntry,
    get_bundle_root,
    load_config,
    mask_key,
    save_config,
)
from aether.core.orchestrator import SwarmOrchestrator
from aether.models import (
    ActionPace,
    AnnotationMark,
    CursorSnapshot,
    ExpertPackInfo,
    ModelEffort,
    SafetyPromptRequest,
    SwarmEvent,
    TaskPlan,
)
from aether.platform import (
    AudioLoopbackCapturer,
    SafetyHookManager,
    enable_per_monitor_dpi_v2,
)
from aether.ui import (
    TOKENS,
    LiquidCommandBar,
    MultiCursorOverlayManager,
    RightCursorDock,
    SafetyModal,
    SettingsDialog,
    liquid_qss,
    make_icon,
)

logger = logging.getLogger(__name__)


# ---------------------------------------------------------------------------
# App Icon & Bundled Asset Resolution (Dev + PyInstaller Frozen .exe)
# ---------------------------------------------------------------------------


def _load_app_icon() -> QIcon:
    """Load Aether's custom obsidian cursor icon from `assets/` with SVG fallback."""
    root = get_bundle_root()
    candidates = [
        root / "assets" / "aether.ico",
        root / "assets" / "aether.png",
        Path(__file__).resolve().parent.parent / "assets" / "aether.ico",
        Path(__file__).resolve().parent.parent / "assets" / "aether.png",
    ]
    for path in candidates:
        if path.is_file():
            icon = QIcon(str(path))
            if not icon.isNull():
                return icon
    return make_icon("cursor", size=32, color=TOKENS["text.primary"])


# ---------------------------------------------------------------------------
# Optional Expert Pack Discovery & FL Studio Helpers (graceful if unloaded)
# ---------------------------------------------------------------------------


def _load_expert_registry(disabled_ids: list[str] | None = None) -> Any | None:
    """Instantiate and discover Expert Packs from `aether.experts` if available."""
    for mod_path in ("aether.experts.loader", "aether.experts.registry"):
        try:
            mod = __import__(mod_path, fromlist=["ExpertRegistry"])
            cls = getattr(mod, "ExpertRegistry", None)
            if cls is None:
                continue
            sig = inspect.signature(cls.__init__)
            if "disabled_ids" in sig.parameters:
                registry = cls(disabled_ids=list(disabled_ids or []))
            else:
                registry = cls()
            for loader_name in ("load_all", "discover"):
                fn = getattr(registry, loader_name, None)
                if callable(fn):
                    fn()
                    break
            return registry
        except Exception as exc:
            logger.debug("Expert registry (%s) unavailable: %s", mod_path, exc)
    return None


def _try_create_fl_audio_auditor(audio_capturer: Any | None) -> Any | None:
    """Instantiate `FLAudioAuditor` if the FL Studio expert pack is present."""
    try:
        from aether.experts.fl_studio.audio_auditor import FLAudioAuditor  # type: ignore

        sig = inspect.signature(FLAudioAuditor.__init__)
        if "capturer" in sig.parameters:
            return FLAudioAuditor(capturer=audio_capturer)
        if "audio_capturer" in sig.parameters:
            return FLAudioAuditor(audio_capturer=audio_capturer)
        return FLAudioAuditor()
    except Exception as exc:
        logger.debug("FLAudioAuditor unavailable: %s", exc)
        return None


def install_fl_bridge_scripts(fl_user_data_dir: str | None = None) -> dict[str, Any]:
    """Run the 1-click FL Studio bridge & Piano Roll script installer.

    Used by both the Settings -> Experts button and `aether --install-fl-bridge`.
    """
    registry = _load_expert_registry()
    if registry is not None:
        fn = getattr(registry, "install_fl_studio_scripts", None)
        if callable(fn):
            res = fn(fl_user_data_dir=fl_user_data_dir)
            if isinstance(res, dict):
                return res
            return {"ok": True, "message": str(res or "FL Studio scripts installed.")}

    try:
        from aether.experts.loader import install_fl_studio_scripts  # type: ignore

        res = install_fl_studio_scripts(fl_user_data_dir=fl_user_data_dir)
        if isinstance(res, dict):
            return res
        return {"ok": True, "message": str(res or "FL Studio scripts installed.")}
    except Exception as exc:
        return {
            "ok": False,
            "message": f"FL Studio script installer unavailable: {exc}",
        }


# ---------------------------------------------------------------------------
# Asyncio <-> Qt6 Thread Bridge
# ---------------------------------------------------------------------------


class AsyncBridge(QObject):
    """Owns the background asyncio daemon thread and bridges `SwarmEvent` to Qt signals."""

    cursor_updated = Signal(list)               # list[CursorSnapshot]
    plan_updated = Signal(object, int)          # (TaskPlan, board_rev)
    annotation_added = Signal(object)           # AnnotationMark
    safety_requested = Signal(object)           # SafetyPromptRequest
    status_changed = Signal(str, str)           # (state, detail)
    log_received = Signal(str, str, str)        # (level, source, message)
    error_received = Signal(str, bool)          # (message, recoverable)
    finished_received = Signal(str, bool, str)  # (goal, success, summary)
    raw_event = Signal(object)                  # SwarmEvent

    # Hardware hook relay signals (always queued cleanly onto Qt GUI thread)
    kill_switch_triggered = Signal()
    user_override_triggered = Signal()
    spotlight_hotkey_triggered = Signal()

    def __init__(
        self,
        orchestrator_factory: Callable[[Callable[[SwarmEvent], None]], SwarmOrchestrator],
        parent: QObject | None = None,
    ) -> None:
        super().__init__(parent)
        self._orchestrator_factory = orchestrator_factory
        self._orchestrator: SwarmOrchestrator | None = None
        self._loop: asyncio.AbstractEventLoop | None = None
        self._thread: threading.Thread | None = None
        self._ready_event = threading.Event()
        self._lock = threading.Lock()
        self._stopping = False

    @property
    def orchestrator(self) -> SwarmOrchestrator | None:
        return self._orchestrator

    @property
    def is_running(self) -> bool:
        return self._thread is not None and self._thread.is_alive() and self._loop is not None

    def start(self) -> None:
        """Spawn the background daemon asyncio loop thread and build `SwarmOrchestrator`."""
        with self._lock:
            if self.is_running:
                return
            self._stopping = False
            self._ready_event.clear()
            self._thread = threading.Thread(
                target=self._run_loop,
                name="AetherAsyncSwarm",
                daemon=True,
            )
            self._thread.start()

        self._ready_event.wait(timeout=5.0)
        if self._orchestrator is not None:
            # Push initial resting dock slots to the UI immediately
            self._orchestrator.blackboard.emit_cursors()

    def _run_loop(self) -> None:
        loop = asyncio.new_event_loop()
        asyncio.set_event_loop(loop)
        self._loop = loop
        try:
            self._orchestrator = self._orchestrator_factory(self._handle_swarm_event)
        except Exception:
            logger.exception("Failed to initialize SwarmOrchestrator on async thread")
            self._ready_event.set()
            loop.close()
            self._loop = None
            return

        self._ready_event.set()
        try:
            loop.run_forever()
        finally:
            try:
                pending = [t for t in asyncio.all_tasks(loop) if not t.done()]
                for task in pending:
                    task.cancel()
                if pending:
                    loop.run_until_complete(asyncio.gather(*pending, return_exceptions=True))
                loop.run_until_complete(loop.shutdown_asyncgens())
            except Exception as exc:
                logger.debug("Async loop teardown note: %s", exc)
            finally:
                loop.close()
                self._loop = None

    def stop(self, timeout_s: float = 4.0) -> None:
        """Gracefully shut down orchestrator, cancel async tasks, and join thread."""
        with self._lock:
            if self._stopping:
                return
            self._stopping = True
            loop = self._loop
            orch = self._orchestrator
            thread = self._thread

        if loop is not None and loop.is_running():
            if orch is not None:
                try:
                    fut = asyncio.run_coroutine_threadsafe(orch.shutdown(), loop)
                    fut.result(timeout=min(2.5, timeout_s))
                except Exception as exc:
                    logger.debug("Orchestrator shutdown note: %s", exc)
            try:
                loop.call_soon_threadsafe(loop.stop)
            except RuntimeError:
                pass

        if thread is not None and thread.is_alive():
            thread.join(timeout=timeout_s)
        self._thread = None

    # -- SwarmEvent -> Qt Signal Marshaling ---------------------------------

    def _handle_swarm_event(self, event: SwarmEvent) -> None:
        """Marshal typed `SwarmEvent` payloads onto Qt signals (thread-safe queued emit)."""
        if self._stopping:
            return

        try:
            self.raw_event.emit(event)
            kind = event.kind
            payload = event.payload or {}

            if kind == "cursor_update":
                raw_list = payload.get("cursors", [])
                snapshots = [
                    c if isinstance(c, CursorSnapshot) else CursorSnapshot.model_validate(c)
                    for c in raw_list
                ]
                self.cursor_updated.emit(snapshots)

            elif kind == "plan_update":
                raw_plan = payload.get("plan")
                board_rev = int(payload.get("board_rev", 0))
                if raw_plan is not None:
                    plan = (
                        raw_plan
                        if isinstance(raw_plan, TaskPlan)
                        else TaskPlan.model_validate(raw_plan)
                    )
                    self.plan_updated.emit(plan, board_rev)

            elif kind == "annotation":
                mark = (
                    payload
                    if isinstance(payload, AnnotationMark)
                    else AnnotationMark.model_validate(payload)
                )
                self.annotation_added.emit(mark)

            elif kind == "safety_prompt":
                req = (
                    payload
                    if isinstance(payload, SafetyPromptRequest)
                    else SafetyPromptRequest.model_validate(payload)
                )
                self.safety_requested.emit(req)

            elif kind == "status_change":
                state = str(payload.get("state", "idle"))
                detail = str(payload.get("detail", ""))
                self.status_changed.emit(state, detail)

            elif kind == "log":
                level = str(payload.get("level", "info"))
                source = str(payload.get("source", "Aether"))
                message = str(payload.get("message", ""))
                self.log_received.emit(level, source, message)

            elif kind == "error":
                message = str(payload.get("message", "Unknown error"))
                recoverable = bool(payload.get("recoverable", True))
                self.error_received.emit(message, recoverable)

            elif kind == "finished":
                goal = str(payload.get("goal", ""))
                success = bool(payload.get("success", False))
                summary = str(payload.get("summary", ""))
                self.finished_received.emit(goal, success, summary)
        except Exception as exc:
            logger.debug("Error marshaling SwarmEvent(%s): %s", event.kind, exc)

    # -- Thread-Safe UI -> Orchestrator Commands ----------------------------

    def _schedule_coro(self, coro_fn: Callable[[SwarmOrchestrator], Any]) -> Any:
        loop = self._loop
        orch = self._orchestrator
        if loop is None or orch is None or not loop.is_running():
            return None

        def _dispatch() -> None:
            try:
                coro = coro_fn(orch)
                if asyncio.iscoroutine(coro):
                    loop.create_task(coro)
            except Exception as exc:
                logger.warning("Failed scheduling orchestrator coroutine: %s", exc)

        loop.call_soon_threadsafe(_dispatch)
        return True

    def _call_soon(self, fn: Callable[[SwarmOrchestrator], None]) -> None:
        loop = self._loop
        orch = self._orchestrator
        if loop is None or orch is None or not loop.is_running():
            return
        try:
            loop.call_soon_threadsafe(fn, orch)
        except RuntimeError:
            pass

    def submit_goal(self, goal: str) -> None:
        cleaned = (goal or "").strip()
        if not cleaned:
            return
        self._schedule_coro(lambda o: o.start_goal(cleaned))

    def submit_steer(self, instruction: str) -> None:
        cleaned = (instruction or "").strip()
        if not cleaned:
            return
        self._schedule_coro(lambda o: o.steer(cleaned))

    def pause(self, reason: str = "user") -> None:
        self._call_soon(lambda o: o.pause(reason=reason))

    def resume(self) -> None:
        self._call_soon(lambda o: o.resume())

    def emergency_stop(self) -> None:
        """Immediate <5ms hardware release + async swarm abort."""
        orch = self._orchestrator
        if orch is not None:
            eng = getattr(orch, "_input_engine", None)
            rel_fn = getattr(eng, "release_all_modifiers", None)
            if callable(rel_fn):
                try:
                    rel_fn()
                except Exception:
                    pass
        self._call_soon(lambda o: o.emergency_stop())

    def resolve_safety_prompt(
        self,
        request_id: str,
        approved: bool,
        edited_text: str | None = None,
    ) -> None:
        self._call_soon(lambda o: o.resolve_safety_prompt(request_id, approved, edited_text))

    def update_config(self, config: AetherConfig) -> None:
        self._call_soon(lambda o: o.update_config(config))

    def set_speed(
        self,
        effort: ModelEffort | None = None,
        pace: ActionPace | None = None,
    ) -> None:
        self._call_soon(lambda o: o.set_speed(effort=effort, pace=pace))

    def test_api_key_blocking(
        self,
        api_key: str,
        *,
        timeout_s: float = 20.0,
    ) -> tuple[bool, str]:
        """Run `orchestrator.test_api_key` on the asyncio loop and return `(ok, msg)`."""
        loop = self._loop
        orch = self._orchestrator
        if loop is None or orch is None or not loop.is_running():
            return (False, "Swarm engine is not running.")
        try:
            fut = asyncio.run_coroutine_threadsafe(orch.test_api_key(api_key), loop)
            res = fut.result(timeout=timeout_s)
        except Exception as exc:
            return (False, f"{type(exc).__name__}: {str(exc)[:60]}")

        if isinstance(res, dict):
            ok = bool(res.get("ok", False))
            if ok:
                model = res.get("model", "")
                mode = res.get("mode", "")
                latency = res.get("latency_ms", 0)
                if model and latency:
                    mode_tag = f" · {mode}" if mode else ""
                    return (True, f"{model}{mode_tag} ({latency} ms)")
                return (True, str(res.get("message") or "Connected"))
            return (False, str(res.get("message") or "Key check failed"))

        if isinstance(res, tuple) and len(res) >= 2:
            return (bool(res[0]), str(res[1]))
        return (bool(res), str(res or ""))


# Architecture compatibility alias
SwarmQtBridge = AsyncBridge


# ---------------------------------------------------------------------------
# AetherApp Controller (Owns Qt Widgets, Hooks, Tray, & Bridge)
# ---------------------------------------------------------------------------


class AetherApp(QObject):
    """Top-level Aether desktop application coordinator."""

    def __init__(
        self,
        qt_app: QApplication,
        *,
        config: AetherConfig | None = None,
        initial_prompt: str | None = None,
    ) -> None:
        super().__init__(qt_app)
        self.qt_app = qt_app
        self.config: AetherConfig = config if config is not None else load_config()
        self._initial_prompt = (initial_prompt or "").strip() or None
        self._shutting_down = False
        self._run_state: str = "idle"
        self._cursor_meta: dict[str, tuple[str, str]] = {}  # cursor_id -> (name, color_hex)

        # Thread-safe cache of right-dock slot coordinates for the asyncio orchestrator
        self._anchor_lock = threading.Lock()
        self._slot_anchors: dict[int, tuple[float, float]] = {}

        # Platform & Expert backends
        self.expert_registry = _load_expert_registry(self.config.disabled_experts)
        self.audio_capturer = AudioLoopbackCapturer()
        self.audio_auditor = _try_create_fl_audio_auditor(self.audio_capturer)
        self.safety_hooks = SafetyHookManager()

        # Apply global obsidian liquid QSS theme and custom app icon
        self.app_icon = _load_app_icon()
        self.qt_app.setWindowIcon(self.app_icon)
        self.qt_app.setQuitOnLastWindowClosed(False)
        self.qt_app.setStyleSheet(liquid_qss())

        # Instantiate primary UI surfaces
        self.dock = RightCursorDock(
            max_cursors=self.config.max_cursors,
            opacity=self.config.dock_opacity,
        )
        self.overlay_manager = MultiCursorOverlayManager(
            dock_slot_provider=self.dock.get_slot_anchor,
            parent=self,
        )
        # Compatibility alias
        self.overlay = self.overlay_manager

        self.command_bar = LiquidCommandBar(
            effort=self.config.model_effort,
            pace=self.config.action_pace,
            opacity=self.config.dock_opacity,
        )
        self.command_bar.set_has_api_keys(self.config.has_api_keys())

        self.settings_dialog = SettingsDialog(
            config=self.config,
            experts=self._list_experts(),
            key_tester=self._test_api_key_for_dialog,
            fl_bridge_installer=self._install_fl_bridge_for_dialog,
            custom_expert_creator=self._create_custom_expert_for_dialog,
        )
        self.safety_modal = SafetyModal()

        # Asyncio <-> Qt Swarm Bridge
        self.bridge = AsyncBridge(self._build_orchestrator, parent=self)

        # System Tray icon
        self.tray: QSystemTrayIcon | None = None
        self._tray_pause_action: QAction | None = None
        self._setup_tray()

        # Connect all signals & screen listeners
        self._wire_signals()
        self.qt_app.aboutToQuit.connect(self.shutdown)

    # -- Factory & Backend Helpers ------------------------------------------

    def _build_orchestrator(
        self,
        event_callback: Callable[[SwarmEvent], None],
    ) -> SwarmOrchestrator:
        return SwarmOrchestrator(
            config=self.config,
            event_callback=event_callback,
            expert_registry=self.expert_registry,
            safety_hooks=self.safety_hooks,
            audio_capturer=self.audio_capturer,
            audio_auditor=self.audio_auditor,
            dock_anchor_fn=self._get_threadsafe_dock_anchor,
        )

    def _list_experts(self) -> list[ExpertPackInfo]:
        if self.expert_registry is None:
            return []
        for fn_name in ("list_experts", "discover"):
            fn = getattr(self.expert_registry, fn_name, None)
            if callable(fn):
                try:
                    items = fn()
                    if isinstance(items, list):
                        return [e for e in items if isinstance(e, ExpertPackInfo)]
                except Exception as exc:
                    logger.debug("Listing experts via %s failed: %s", fn_name, exc)
        return []

    def _refresh_slot_anchors(self) -> None:
        """Snapshot right-dock slot global centers on the Qt GUI thread."""
        anchors: dict[int, tuple[float, float]] = {}
        total_slots = self.config.max_cursors + 2  # worker slots + dedicated auditor slot
        for slot in range(total_slots):
            gx, gy = self.dock.get_slot_global_pos(slot)
            anchors[slot] = (float(gx), float(gy))
        with self._anchor_lock:
            self._slot_anchors = anchors

    def _get_threadsafe_dock_anchor(self, slot: int) -> tuple[float, float]:
        """Thread-safe slot anchor lookup invoked by the background asyncio swarm."""
        with self._anchor_lock:
            if slot in self._slot_anchors:
                return self._slot_anchors[slot]
            if self._slot_anchors:
                max_key = max(self._slot_anchors.keys())
                return self._slot_anchors[min(max(0, slot), max_key)]
        return (1880.0, 320.0 + slot * 34.0)

    def _release_full_user_control(self) -> None:
        """Immediately hide all overlays and disarm agent hook tracking."""
        try:
            self.safety_hooks.set_agents_active(False)
        except Exception:
            pass
        try:
            self.overlay_manager.hide_all()
        except Exception:
            pass

    # -- System Tray --------------------------------------------------------

    def _setup_tray(self) -> None:
        if not QSystemTrayIcon.isSystemTrayAvailable():
            return

        tray = QSystemTrayIcon(self)
        tray.setIcon(self.app_icon)
        tray.setToolTip(f"{__app_name__} v{__version__} · Ready (Ctrl+Space)")

        menu = QMenu()

        act_toggle = QAction("Open / Hide Aether  (Ctrl+Space)", menu)
        act_toggle.triggered.connect(self.command_bar.toggle)
        menu.addAction(act_toggle)

        menu.addSeparator()

        act_pause = QAction("Pause", menu)
        act_pause.setEnabled(False)
        act_pause.triggered.connect(self._toggle_pause_resume)
        menu.addAction(act_pause)
        self._tray_pause_action = act_pause

        act_stop = QAction("Emergency Stop  (Esc ×2)", menu)
        act_stop.triggered.connect(self.trigger_emergency_stop)
        menu.addAction(act_stop)

        menu.addSeparator()

        act_settings = QAction("Settings…", menu)
        act_settings.triggered.connect(self.open_settings)
        menu.addAction(act_settings)

        act_quit = QAction("Quit Aether", menu)
        act_quit.triggered.connect(self.quit_app)
        menu.addAction(act_quit)

        tray.setContextMenu(menu)
        tray.activated.connect(self._on_tray_activated)
        tray.show()
        self.tray = tray

    def _on_tray_activated(self, reason: QSystemTrayIcon.ActivationReason) -> None:
        if reason in (
            QSystemTrayIcon.ActivationReason.Trigger,
            QSystemTrayIcon.ActivationReason.DoubleClick,
        ):
            self.command_bar.toggle()

    # -- Signal Wiring ------------------------------------------------------

    def _wire_signals(self) -> None:
        # 1. AsyncBridge -> UI surfaces
        self.bridge.cursor_updated.connect(self._on_cursors_updated)
        self.bridge.plan_updated.connect(self._on_plan_updated)
        self.bridge.annotation_added.connect(self.overlay_manager.add_annotation)
        self.bridge.safety_requested.connect(self._on_safety_requested)
        self.bridge.status_changed.connect(self._on_status_changed)
        self.bridge.log_received.connect(self.command_bar.append_log)
        self.bridge.error_received.connect(self._on_error_received)
        self.bridge.finished_received.connect(self._on_finished_received)

        # 2. Hardware SafetyHookManager relays -> GUI thread
        self.bridge.kill_switch_triggered.connect(self._on_kill_switch_ui)
        self.bridge.user_override_triggered.connect(self._on_user_override_ui)
        self.bridge.spotlight_hotkey_triggered.connect(self.command_bar.toggle)

        # 3. RightCursorDock -> App / Bridge
        # RightCursorDock emits both command_bar_requested and spotlight_requested
        # on the same click; connect only command_bar_requested to avoid double toggle.
        self.dock.command_bar_requested.connect(self.command_bar.toggle)
        self.dock.pause_requested.connect(lambda: self.pause_swarm("user"))
        self.dock.resume_requested.connect(self.resume_swarm)
        self.dock.stop_requested.connect(self.trigger_emergency_stop)
        self.dock.settings_requested.connect(self.open_settings)
        self.dock.quit_requested.connect(self.quit_app)
        self.dock.speed_changed.connect(self._on_speed_changed)

        # 4. LiquidCommandBar -> App / Bridge
        self.command_bar.goal_submitted.connect(self.start_goal)
        self.command_bar.steer_submitted.connect(self.bridge.submit_steer)
        self.command_bar.quick_key_submitted.connect(self._on_quick_key_submitted)
        self.command_bar.speed_changed.connect(self._on_speed_changed)
        self.command_bar.pause_requested.connect(lambda: self.pause_swarm("user"))
        self.command_bar.resume_requested.connect(self.resume_swarm)
        self.command_bar.stop_requested.connect(self.trigger_emergency_stop)
        self.command_bar.settings_requested.connect(self.open_settings)
        self.command_bar.quit_requested.connect(self.quit_app)
        self.command_bar.safety_decided.connect(self._on_safety_decision)

        # 5. SettingsDialog & SafetyModal -> App / Bridge
        self.settings_dialog.config_saved.connect(self._on_config_saved)
        self.safety_modal.decision_made.connect(self._on_safety_decision)

        # 6. Multi-monitor screen change listeners
        self.qt_app.screenAdded.connect(self._on_screens_changed)
        self.qt_app.screenRemoved.connect(self._on_screens_changed)
        primary = QGuiApplication.primaryScreen()
        if primary is not None:
            primary.availableGeometryChanged.connect(self._on_screens_changed)

    # -- Lifecycle ----------------------------------------------------------

    def start(self) -> None:
        """Show the Right-Side Cursor Dock and Liquid Chatbox, start engine, arm hooks."""
        # 1. Right-side liquid dock (always visible, resting slots)
        self.dock.position_on_right_edge()
        self.dock.show()
        self._refresh_slot_anchors()

        # 2. Keep click-through overlay hidden while idle (auto-shows on cursor launch)
        self.overlay_manager.hide_all()

        # 3. Start background asyncio orchestrator thread
        self.bridge.start()

        # 4. Arm low-level Win32 safety & spotlight hooks (inactive until swarm runs)
        self.safety_hooks.set_agents_active(False)
        self.safety_hooks.start(
            on_kill_switch=self._on_hook_kill_switch,
            on_user_override=self._on_hook_user_override,
            on_spotlight_hotkey=self.bridge.spotlight_hotkey_triggered.emit,
        )

        # 5. Open straight into the Liquid Chatbox (no Demo mode, no CLI spam)
        QTimer.singleShot(60, self.command_bar.summon)

        if self._initial_prompt:
            prompt = self._initial_prompt

            def _launch_initial() -> None:
                self.command_bar.add_user_message(prompt)
                self.start_goal(prompt)

            QTimer.singleShot(260, _launch_initial)

    def shutdown(self) -> None:
        """Idempotent teardown of hooks, overlays, background asyncio thread, tray, and windows."""
        if self._shutting_down:
            return
        self._shutting_down = True

        # Immediately release user control before any blocking teardown
        self._release_full_user_control()

        try:
            self.safety_hooks.stop()
        except Exception as exc:
            logger.debug("Safety hooks stop error: %s", exc)

        try:
            self.bridge.stop()
        except Exception as exc:
            logger.debug("Async bridge stop error: %s", exc)

        if self.tray is not None:
            try:
                self.tray.hide()
            except Exception:
                pass

        try:
            self.overlay_manager.close_all()
        except Exception:
            pass

        for widget in (self.safety_modal, self.settings_dialog, self.command_bar, self.dock):
            try:
                widget.close()
            except Exception:
                pass

    def quit_app(self) -> None:
        """Clean normal quit wired to Chatbox `×`, Dock right-click `Quit`, and Tray `Quit`."""
        self.shutdown()
        self.qt_app.quit()

    # Backwards-compatible alias
    quit = quit_app

    # -- User Actions -------------------------------------------------------

    def start_goal(self, goal: str) -> None:
        cleaned = (goal or "").strip()
        if not cleaned:
            return
        if not self.config.has_api_keys():
            self.command_bar.set_has_api_keys(False)
            self.command_bar.add_assistant_message(
                "Paste a free Google AI Studio API key (AQ.* or AIza*) above and click Save to start.",
                kind="warn",
            )
            return
        self._refresh_slot_anchors()
        self.bridge.submit_goal(cleaned)

    def open_settings(self) -> None:
        self.settings_dialog.load_from_config(self.config, self._list_experts())
        self.settings_dialog.show_centered()

    def pause_swarm(self, reason: str = "user") -> None:
        """Immediately yield full mouse/scroll control and pause the swarm."""
        self._release_full_user_control()
        self.bridge.pause(reason=reason)

    def resume_swarm(self) -> None:
        self._refresh_slot_anchors()
        self.bridge.resume()

    def trigger_emergency_stop(self) -> None:
        """Immediately halt all cursors, hide overlays, and restore 100% user control."""
        self._release_full_user_control()
        self.bridge.emergency_stop()
        self._on_kill_switch_ui()

    def _toggle_pause_resume(self) -> None:
        if self._run_state == "paused":
            self.resume_swarm()
        elif self._run_state in ("running", "planning"):
            self.pause_swarm("user")

    # -- Inline Quick Key Save (Chatbox) ------------------------------------

    def _on_quick_key_submitted(self, raw_key: str) -> None:
        """Save an inline Google AI Studio key (`AQ.*` or `AIza*`), hot-reload pool, hide key bar."""
        key = (raw_key or "").strip()
        if not key:
            return

        updated_entries = list(self.config.api_keys)
        existing_idx = next((i for i, e in enumerate(updated_entries) if e.key == key), None)
        if existing_idx is not None:
            updated_entries[existing_idx] = updated_entries[existing_idx].model_copy(
                update={"enabled": True}
            )
        else:
            updated_entries.append(
                ApiKeyEntry(
                    label=f"Project {len(updated_entries) + 1}",
                    key=key,
                    enabled=True,
                )
            )

        self.config = self.config.model_copy(update={"api_keys": updated_entries})
        try:
            save_config(self.config)
        except Exception as exc:
            logger.warning("Failed saving inline API key: %s", exc)
            self.command_bar.add_assistant_message(
                f"Could not save config to disk: {exc}",
                kind="error",
            )
            return

        # Hot-reload GeminiKeyPool in running orchestrator and hide inline key bar
        self.bridge.update_config(self.config)
        self.command_bar.set_has_api_keys(True)
        self.command_bar.add_assistant_message(
            f"API key saved ({mask_key(key)}). Ready — tell Aether what to do.",
            kind="success",
        )

    # -- Hardware Hook Callbacks (invoked on SafetyHookManager thread) ------

    def _on_hook_kill_switch(self) -> None:
        # Execute immediate thread-safe stop before Qt event queue even wakes
        self.safety_hooks.set_agents_active(False)
        self.bridge.emergency_stop()
        self.bridge.kill_switch_triggered.emit()

    def _on_hook_user_override(self) -> None:
        self.safety_hooks.set_agents_active(False)
        self.bridge.pause("user_takeover")
        self.bridge.user_override_triggered.emit()

    # -- Qt Main-Thread Event Handlers --------------------------------------

    def _on_kill_switch_ui(self) -> None:
        # Guarantee zero overlay remains on screen so clicks & scrolling pass straight through
        self._release_full_user_control()
        self.dock.pulse_kill()
        if self.safety_modal.isVisible():
            self.safety_modal.hide()

    def _on_user_override_ui(self) -> None:
        self._release_full_user_control()
        self.command_bar.add_assistant_message(
            "Paused — you took over the mouse.",
            kind="info",
        )

    def _on_cursors_updated(self, snapshots: list[CursorSnapshot]) -> None:
        for snap in snapshots:
            self._cursor_meta[snap.id] = (snap.name, snap.color_hex)
        self.dock.set_cursors(snapshots)
        self.overlay_manager.update_cursors(snapshots)
        self.command_bar.set_cursors(snapshots)

    def _on_plan_updated(self, plan: TaskPlan, _board_rev: int) -> None:
        self.command_bar.set_plan(plan)

    def _on_safety_requested(self, req: SafetyPromptRequest) -> None:
        name, color = self._cursor_meta.get(req.cursor_id, (req.cursor_id, TOKENS["accent.primary"]))
        self.command_bar.show_safety_prompt(req)
        self.safety_modal.present_request(req, cursor_name=name, cursor_color=color)

    def _on_safety_decision(self, request_id: str, approved: bool) -> None:
        self.bridge.resolve_safety_prompt(request_id, approved)

    def _on_status_changed(self, state: str, detail: str) -> None:
        self._run_state = (state or "idle").lower()

        if self._run_state in ("idle", "paused", "stopped", "error"):
            self._release_full_user_control()
        elif self._run_state in ("running", "planning"):
            try:
                self.safety_hooks.set_agents_active(True)
            except Exception:
                pass

        self.dock.set_status(self._run_state, detail)
        self.overlay_manager.set_status(self._run_state, detail)
        self.command_bar.set_status(self._run_state, detail)

        if self.tray is not None:
            tip_detail = detail or self._run_state.title()
            self.tray.setToolTip(f"{__app_name__} · {tip_detail[:64]}")
        if self._tray_pause_action is not None:
            if self._run_state == "paused":
                self._tray_pause_action.setText("Resume")
                self._tray_pause_action.setEnabled(True)
            elif self._run_state in ("running", "planning"):
                self._tray_pause_action.setText("Pause")
                self._tray_pause_action.setEnabled(True)
            else:
                self._tray_pause_action.setText("Pause")
                self._tray_pause_action.setEnabled(False)

        # Dock height changes slightly when Stop button appears/hides -> refresh anchor cache
        self._refresh_slot_anchors()

    def _on_error_received(self, message: str, recoverable: bool) -> None:
        if not recoverable:
            self._release_full_user_control()
        self.command_bar.add_assistant_message(message, kind="error")
        if not self.command_bar.isVisible() and ("API key" in message or not recoverable):
            self.command_bar.summon()

    def _on_finished_received(self, _goal: str, success: bool, summary: str) -> None:
        # Immediately release overlay and input hooks on completion
        self._release_full_user_control()
        if summary:
            self.command_bar.add_assistant_message(
                summary,
                kind="success" if success else "warn",
            )

    def _on_speed_changed(self, effort: object, pace: object) -> None:
        new_effort = effort if isinstance(effort, ModelEffort) else self.config.model_effort
        new_pace = pace if isinstance(pace, ActionPace) else self.config.action_pace
        if new_effort == self.config.model_effort and new_pace == self.config.action_pace:
            return
        self.config = self.config.model_copy(
            update={"model_effort": new_effort, "action_pace": new_pace}
        )
        self.command_bar.set_speed(new_effort, new_pace)
        self.bridge.set_speed(effort=new_effort, pace=new_pace)
        try:
            save_config(self.config)
        except Exception as exc:
            logger.debug("Could not persist speed update: %s", exc)

    def _on_config_saved(self, updated: object) -> None:
        if not isinstance(updated, AetherConfig):
            return
        self.config = updated
        try:
            save_config(self.config)
        except Exception as exc:
            logger.warning("Failed to save Aether config: %s", exc)

        # Apply UI updates immediately
        self.dock.set_max_cursors(self.config.max_cursors)
        self.dock.set_opacity(self.config.dock_opacity)
        self.command_bar.set_glass_opacity(self.config.dock_opacity)
        self.command_bar.set_has_api_keys(self.config.has_api_keys())
        self._refresh_slot_anchors()

        # Sync Expert Pack enabled flags if registry supports it
        if self.expert_registry is not None:
            set_en = getattr(self.expert_registry, "set_enabled", None)
            if callable(set_en):
                disabled_set = set(self.config.disabled_experts)
                for pack in self._list_experts():
                    try:
                        set_en(pack.id, pack.id not in disabled_set)
                    except Exception:
                        pass

        # Push updated config into running SwarmOrchestrator & KeyPool
        self.bridge.update_config(self.config)

    def _on_screens_changed(self, *_args: Any) -> None:
        self.dock.position_on_right_edge()
        self.overlay_manager.rebuild_screens()
        if self._run_state in ("running", "planning"):
            self.overlay_manager.show_all()
        else:
            self.overlay_manager.hide_all()
        if self.command_bar.isVisible():
            self.command_bar.reposition_bottom_center()
        self._refresh_slot_anchors()

    # -- SettingsDialog Callbacks -------------------------------------------

    def _test_api_key_for_dialog(self, api_key: str) -> tuple[bool, str]:
        """Adapter converting `orchestrator.test_api_key` dict -> `(ok, message)`."""
        return self.bridge.test_api_key_blocking(api_key)

    def _install_fl_bridge_for_dialog(self) -> str:
        """Adapter for 1-click FL Studio Bridge button in Settings -> Experts."""
        result = install_fl_bridge_scripts()
        if not result.get("ok", True):
            raise RuntimeError(
                str(result.get("message") or result.get("error") or "FL Studio bridge install failed.")
            )
        if result.get("message"):
            return str(result["message"])
        installed = result.get("installed_files") or result.get("installed") or result.get("files") or []
        if installed:
            return f"Installed FL Studio Bridge ({len(installed)} file(s)). Restart FL Studio & enable AetherBridge."
        return "FL Studio Bridge scripts installed. Restart FL Studio & enable AetherBridge in MIDI Settings."

    def _create_custom_expert_for_dialog(self, payload: dict[str, Any]) -> Any:
        """Adapter mapping `SettingsDialog` form dict -> `ExpertRegistry.create_custom_expert`."""
        if self.expert_registry is None:
            self.expert_registry = _load_expert_registry(self.config.disabled_experts)
        if self.expert_registry is None:
            raise RuntimeError("ExpertRegistry is not available yet.")

        fn = getattr(self.expert_registry, "create_custom_expert", None)
        if not callable(fn):
            raise RuntimeError("ExpertRegistry does not support create_custom_expert.")

        sig = inspect.signature(fn)
        mapped = dict(payload)
        if "id" in mapped and "expert_id" in sig.parameters and "expert_id" not in mapped:
            mapped["expert_id"] = mapped["id"]
        accepted = {k: v for k, v in mapped.items() if k in sig.parameters}
        created = fn(**accepted)

        # Reload registry so planner/workers immediately discover the new pack
        for loader_name in ("load_all", "discover"):
            loader_fn = getattr(self.expert_registry, loader_name, None)
            if callable(loader_fn):
                loader_fn()
                break
        return created


# ---------------------------------------------------------------------------
# Entrypoint Helper (Enforces Per-Monitor DPI v2 BEFORE QApplication)
# ---------------------------------------------------------------------------


def create_qapplication(argv: list[str] | None = None) -> QApplication:
    """Enable Per-Monitor DPI v2 BEFORE creating `QApplication`."""
    enable_per_monitor_dpi_v2()

    existing = QApplication.instance()
    if isinstance(existing, QApplication):
        return existing

    try:
        QApplication.setHighDpiScaleFactorRoundingPolicy(
            Qt.HighDpiScaleFactorRoundingPolicy.PassThrough
        )
    except Exception:
        pass

    app = QApplication(argv if argv is not None else sys.argv)
    app.setApplicationName(__app_name__)
    app.setApplicationVersion(__version__)
    app.setOrganizationName("Aether")
    return app


def run_gui(
    *,
    initial_prompt: str | None = None,
    config: AetherConfig | None = None,
) -> int:
    """Boot Aether's native liquid-glass Windows 11 GUI and run the Qt event loop."""
    qt_app = create_qapplication(sys.argv)
    controller = AetherApp(
        qt_app,
        config=config,
        initial_prompt=initial_prompt,
    )
    controller.start()
    return int(qt_app.exec())


__all__ = [
    "AetherApp",
    "AsyncBridge",
    "SwarmQtBridge",
    "create_qapplication",
    "install_fl_bridge_scripts",
    "run_gui",
]
