"""Automated headless Qt6 UI, AetherApp wiring, and CLI tests (QT_QPA_PLATFORM=offscreen)."""

from __future__ import annotations

import os
import subprocess
import sys
import time
from pathlib import Path

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import pytest
from PySide6.QtCore import QCoreApplication

from aether import __version__
from aether.app import AetherApp, create_qapplication
from aether.config import AetherConfig, ApiKeyEntry
from aether.models import (
    ActionPace,
    AnnotationMark,
    AtomicAction,
    CursorRole,
    CursorSnapshot,
    CursorState,
    ModelEffort,
    RiskLevel,
    SafetyPromptRequest,
    SubTask,
    TaskPlan,
    TaskStatus,
)
from aether.ui.command_bar import LiquidCommandBar
from aether.ui.dock import RightCursorDock
from aether.ui.overlay import MultiCursorOverlay, MultiCursorOverlayManager
from aether.ui.physics import CursorPhysicsEngine
from aether.ui.safety_modal import SafetyModal
from aether.ui.settings_dialog import SettingsDialog, _KeyTestThread


@pytest.fixture(scope="module")
def qt_app():
    app = create_qapplication(["pytest-aether"])
    yield app
    app.processEvents()


def test_cursor_physics_engine_skydive_launch_return_and_real_nsecs_timing(qt_app) -> None:
    import inspect

    from aether.ui.physics import LAUNCH_DURATION_S, RETURN_DURATION_S

    # Skydive-fast timing constants
    assert LAUNCH_DURATION_S <= 0.18
    assert RETURN_DURATION_S <= 0.20

    engine = CursorPhysicsEngine()
    dock_pos = lambda slot: (1890.0, 300.0 + slot * 40.0)

    # Start docked
    snap_docked = CursorSnapshot(
        id="c0",
        name="Navigator",
        role=CursorRole.NAVIGATOR,
        state=CursorState.DOCKED,
        dock_slot=0,
    )
    engine.sync_snapshots([snap_docked], dock_pos)
    assert engine.has_active_cursors() is False

    # Launch from dock toward (600, 420) -> must arrive within <= 0.18s!
    snap_launch = snap_docked.model_copy(
        update={
            "state": CursorState.LAUNCHING,
            "target_x": 600.0,
            "target_y": 420.0,
            "is_clicking": True,
            "ripple_ts": 1.0,
        }
    )
    engine.sync_snapshots([snap_launch], dock_pos)
    assert engine.has_active_cursors() is True
    assert len(engine.ripples) >= 1

    # Step 0.18s at 60Hz (11 frames * 1/60s = 0.183s)
    for _ in range(11):
        engine.step(1.0 / 60.0)
    cur = engine.cursors["c0"]
    assert abs(cur.x - 600.0) < 5.0
    assert abs(cur.y - 420.0) < 5.0

    # Return to dock -> must land DOCKED within <= 0.20s!
    engine.return_all_to_dock()
    for _ in range(12):  # 12 * 1/60s = 0.20s
        engine.step(1.0 / 60.0)
    assert engine.cursors["c0"].state == CursorState.DOCKED
    assert engine.has_active_cursors() is False

    # Verify overlay & manager use nsecsElapsed() (NO 16x slow-motion ms*1e-9 bug!)
    frame_src = inspect.getsource(MultiCursorOverlay._on_frame)
    tick_src = inspect.getsource(MultiCursorOverlayManager._on_tick)
    assert "nsecsElapsed()" in frame_src
    assert "nsecsElapsed()" in tick_src

    # Verify real-time timer progression on MultiCursorOverlay: after 35ms real sleep,
    # _on_frame advances flight_t by > 0.015s (would be 0.001s under the old 16x bug!)
    ov = MultiCursorOverlay(dock_slot_provider=dock_pos)
    try:
        ov.update_cursors([snap_launch])
        ov._elapsed.start()
        time.sleep(0.035)
        ov._on_frame()
        assert ov.physics.cursors["c0"].flight_t >= 0.015
    finally:
        ov.close()


def test_overlay_auto_hide_and_hide_all_and_zero_demo_fl_clutter(qt_app) -> None:
    from PySide6.QtCore import Qt
    from PySide6.QtWidgets import QLabel, QPushButton

    dock = RightCursorDock(max_cursors=5, opacity=0.88)
    dock.position_on_right_edge()
    dock.show()
    ax, ay = dock.get_slot_anchor(0)
    assert isinstance(ax, (int, float)) and isinstance(ay, (int, float))

    # Zero Demo button on dock & exposes quit_requested
    assert not hasattr(dock, "demo_requested")
    assert hasattr(dock, "quit_requested")
    dock_btn_texts = [b.text().lower() for b in dock.findChildren(QPushButton)]
    assert all("demo" not in t for t in dock_btn_texts)

    snaps_active = [
        CursorSnapshot(id="c0", name="Navigator", state=CursorState.MOVING, target_x=400, target_y=300, dock_slot=0),
        CursorSnapshot(id="c1", name="Worker", state=CursorState.DOCKED, dock_slot=1),
    ]
    snaps_all_docked = [
        CursorSnapshot(id="c0", name="Navigator", state=CursorState.DOCKED, dock_slot=0),
        CursorSnapshot(id="c1", name="Worker", state=CursorState.DOCKED, dock_slot=1),
    ]
    dock.set_cursors(snaps_active)
    dock.set_status("running", "Working")
    dock.pulse_kill()

    # 1. MultiCursorOverlay MUST use WA_TranslucentBackground, start hidden, auto-show when active, auto-hide when docked
    overlay = MultiCursorOverlay(dock_slot_provider=dock.get_slot_anchor)
    assert overlay.testAttribute(Qt.WidgetAttribute.WA_TranslucentBackground) is True
    assert overlay.isVisible() is False

    overlay.update_cursors(snaps_active)
    assert overlay.isVisible() is True
    assert overlay.is_animating() is True

    # Dock all cursors and step through swift 0.16s return glide -> overlay auto-hides!
    overlay.update_cursors(snaps_all_docked)
    for _ in range(15):
        overlay.physics.step(1.0 / 60.0)
    overlay._on_frame()
    assert overlay.isVisible() is False
    assert overlay.is_animating() is False

    # Annotations also auto-show and clear_annotations() auto-hides
    overlay.add_annotation(AnnotationMark(kind="callout", x=400, y=300, text="Target"))
    assert overlay.isVisible() is True
    overlay.clear_annotations()
    assert overlay.isVisible() is False

    # 2. MultiCursorOverlayManager: auto-shows on active cursors, hide_all() hides immediately on stop/pause
    manager = MultiCursorOverlayManager(dock_slot_provider=dock.get_slot_anchor)
    assert all(not ov.isVisible() for ov in manager.overlays)
    manager.update_cursors(snaps_active)
    assert all(ov.isVisible() for ov in manager.overlays)
    manager.hide_all()
    assert all(not ov.isVisible() for ov in manager.overlays)

    # 3. LiquidCommandBar: zero Demo / zero FL startup clutter + inline quick_key_submitted & quit_requested
    cmd = LiquidCommandBar(effort=ModelEffort.BALANCED, pace=ActionPace.TURBO)
    assert not hasattr(cmd, "demo_requested")
    assert hasattr(cmd, "quick_key_submitted")
    assert hasattr(cmd, "quit_requested")

    all_cmd_texts = (
        [b.text() for b in cmd.findChildren(QPushButton)]
        + [lbl.text() for lbl in cmd.findChildren(QLabel)]
        + [cmd._input.placeholderText()]
    )
    joined_startup = " ".join(all_cmd_texts).lower()
    assert "demo" not in joined_startup
    assert "fl studio" not in joined_startup
    assert "what should aether do" in cmd._input.placeholderText().lower()

    submitted_keys: list[str] = []
    quit_emitted: list[bool] = []
    cmd.quick_key_submitted.connect(submitted_keys.append)
    cmd.quit_requested.connect(lambda: quit_emitted.append(True))

    cmd.set_has_api_keys(False)
    cmd.summon()
    assert cmd._key_bar.isVisible() is True
    fake_aq = "AQ." + "InlineQuickSaveKey000001"
    cmd._quick_key_input.setText(fake_aq)
    cmd._quick_key_btn.click()
    assert submitted_keys == [fake_aq]

    cmd._quit_btn.click()
    assert quit_emitted == [True]

    cmd.set_plan(TaskPlan(goal="Test", tasks=[SubTask(id="t1", title="Step 1", status=TaskStatus.DONE)]))
    cmd.append_log("info", "Aether", "Ready")

    # 4. SafetyModal Approve & Deny signals
    modal = SafetyModal()
    decisions: list[tuple[str, bool]] = []
    modal.decision_made.connect(lambda rid, ok: decisions.append((rid, ok)))
    req = SafetyPromptRequest(
        request_id="req-123",
        cursor_id="c0",
        action=AtomicAction(action="hotkey", keys=["shift", "delete"], risk_level=RiskLevel.DESTRUCTIVE),
        summary="Permanent delete confirmation",
    )
    modal.present_request(req, cursor_name="Navigator", cursor_color="#38BDF8")
    modal._approve_btn.click()
    assert decisions == [("req-123", True)]

    qt_app.processEvents()
    modal.close()
    cmd.close()
    manager.close_all()
    overlay.close()
    dock.close()


def test_settings_dialog_and_key_test_thread_handles_dict_and_tuple(qt_app) -> None:
    # 1. Verify _KeyTestThread unpacks BOTH dict returns and (bool, str) tuples accurately
    results: list[tuple[int, bool, str]] = []
    k0 = "AQ." + "DummyKeyThreadTest000000"
    k1 = "AQ." + "DummyKeyThreadTest000001"
    k2 = "AIza" + "DummyKeyThreadTest0002"
    k3 = "AQ." + "DummyKeyThreadTest000003"

    t_dict_fail = _KeyTestThread(
        0,
        k0,
        tester=lambda k: {"ok": False, "message": "Invalid API key"},
    )
    t_dict_fail.finished_result.connect(lambda i, ok, m: results.append((i, ok, m)))
    t_dict_fail.run()

    t_dict_ok = _KeyTestThread(
        1,
        k1,
        tester=lambda k: {"ok": True, "message": "Connected via gemini-2.5-flash (vertex_express)"},
    )
    t_dict_ok.finished_result.connect(lambda i, ok, m: results.append((i, ok, m)))
    t_dict_ok.run()

    t_tuple = _KeyTestThread(
        2,
        k2,
        tester=lambda k: (True, "Tuple OK"),
    )
    t_tuple.finished_result.connect(lambda i, ok, m: results.append((i, ok, m)))
    t_tuple.run()

    # 2. Verify fallback without tester calls GeminiKeyPool(AetherConfig()).test_key (NOT broken classmethod)
    t_default = _KeyTestThread(3, "", tester=None)
    t_default.finished_result.connect(lambda i, ok, m: results.append((i, ok, m)))
    t_default.run()

    assert results[0] == (0, False, "Invalid API key")
    assert results[1] == (1, True, "Connected via gemini-2.5-flash (vertex_express)")
    assert results[2] == (2, True, "Tuple OK")
    assert results[3][0] == 3 and results[3][1] is False and "empty" in results[3][2].lower()
    assert "TypeError" not in results[3][2]

    # 3. Verify SettingsDialog build_config + AQ.* key + custom expert creation
    created_payloads: list[dict] = []
    cfg = AetherConfig(
        api_keys=[ApiKeyEntry(label="P1", key=k3)],
        max_cursors=4,
    )
    dlg = SettingsDialog(
        config=cfg,
        custom_expert_creator=lambda payload: created_payloads.append(payload),
    )
    dlg._exp_name.setText("Ableton Live")
    dlg._exp_procs.setText("Ableton Live.exe")
    dlg._exp_keywords.setText("ableton, synth")
    dlg._on_create_custom_expert()
    assert len(created_payloads) == 1
    assert created_payloads[0]["id"] == "ableton_live"

    built = dlg.build_config()
    assert built.max_cursors == 4
    assert len(built.api_keys) == 1
    assert built.api_keys[0].key == k3
    dlg.close()


def test_aether_app_full_wiring_inline_key_save_control_release_and_quit(
    qt_app, tmp_path: Path, monkeypatch
) -> None:
    from aether.config import load_config

    monkeypatch.setenv("AETHER_CONFIG_DIR", str(tmp_path / "cfg"))
    cfg = AetherConfig(max_cursors=5, api_keys=[])
    controller = AetherApp(qt_app, config=cfg)

    quit_called: list[bool] = []
    monkeypatch.setattr(qt_app, "quit", lambda: quit_called.append(True))

    controller.start()
    try:
        assert controller.bridge.is_running is True
        assert controller.bridge.orchestrator is not None

        # Overlays MUST start hidden (100% mouse/scroll pass-through while idle)
        assert all(not ov.isVisible() for ov in controller.overlay_manager.overlays)
        assert controller.safety_hooks.agents_active is False

        # Verify thread-safe dock anchor cache populated
        ax, ay = controller._get_threadsafe_dock_anchor(0)
        assert ax > 0 and ay >= 0

        # Inline quick_key_submitted saves AQ.* key to config.json, hot-reloads pool, hides key bar
        aq_key = "AQ." + "AppInlineSaveTestKey0001"
        controller.command_bar.quick_key_submitted.emit(aq_key)
        QCoreApplication.processEvents()
        assert controller.config.has_api_keys() is True
        assert controller.config.api_keys[0].key == aq_key
        assert controller.command_bar._key_bar.isVisible() is False

        persisted = load_config(load_env=False)
        assert any(k.key == aq_key for k in persisted.api_keys)

        # Simulate active cursor -> pause & emergency stop immediately hide overlays and disarm hooks
        active_snap = [
            CursorSnapshot(id="c0", name="Navigator", state=CursorState.MOVING, target_x=300, target_y=300, dock_slot=0)
        ]
        controller.safety_hooks.set_agents_active(True)
        controller.overlay_manager.update_cursors(active_snap)
        assert any(ov.isVisible() for ov in controller.overlay_manager.overlays)

        controller.pause_swarm("user")
        QCoreApplication.processEvents()
        assert all(not ov.isVisible() for ov in controller.overlay_manager.overlays)
        assert controller.safety_hooks.agents_active is False

        controller.safety_hooks.set_agents_active(True)
        controller.overlay_manager.update_cursors(active_snap)
        controller.trigger_emergency_stop()
        QCoreApplication.processEvents()
        assert all(not ov.isVisible() for ov in controller.overlay_manager.overlays)
        assert controller.safety_hooks.agents_active is False

        # Clicking Chatbox Quit (`×`) triggers clean shutdown + qt_app.quit()
        controller.command_bar.quit_requested.emit()
        QCoreApplication.processEvents()
    finally:
        controller.shutdown()

    assert quit_called == [True]
    assert controller.bridge.is_running is False
    assert controller.safety_hooks.agents_active is False


def test_cli_version_install_fl_bridge_and_no_demo_flag(tmp_path: Path) -> None:
    repo_root = Path(__file__).resolve().parent.parent
    env = os.environ.copy()
    env["AETHER_CONFIG_DIR"] = str(tmp_path / "cli_cfg")

    # 1. --version prints 2.0.0
    r_ver = subprocess.run(
        [sys.executable, "-m", "aether", "--version"],
        cwd=str(repo_root),
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
    assert __version__ == "2.0.0"
    assert __version__ in r_ver.stdout

    # 2. --install-fl-bridge --fl-dir <tmp>
    fl_dir = tmp_path / "FLStudioUser"
    r_fl = subprocess.run(
        [sys.executable, "-m", "aether", "--install-fl-bridge", "--fl-dir", str(fl_dir)],
        cwd=str(repo_root),
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
    assert "device_AetherBridge.py" in r_fl.stdout
    assert "aether_apply.pyscript" in r_fl.stdout
    assert (fl_dir / "Settings" / "Hardware" / "AetherBridge" / "device_AetherBridge.py").is_file()
    assert (fl_dir / "Settings" / "Piano roll scripts" / "Aether" / "aether_apply.pyscript").is_file()

    # 3. --demo flag is completely removed (argparse rejects with code 2)
    r_demo = subprocess.run(
        [sys.executable, "-m", "aether", "--demo"],
        cwd=str(repo_root),
        env=env,
        capture_output=True,
        text=True,
        check=False,
        timeout=15,
    )
    assert r_demo.returncode == 2

    # 4. --headless without --prompt exits cleanly with code 2 and clear guidance
    r_headless = subprocess.run(
        [sys.executable, "-m", "aether", "--headless"],
        cwd=str(repo_root),
        env=env,
        capture_output=True,
        text=True,
        check=False,
        timeout=15,
    )
    assert r_headless.returncode == 2
    assert "--prompt" in r_headless.stderr
