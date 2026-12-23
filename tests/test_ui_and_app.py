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


def test_cursor_physics_engine_launch_spring_ripple_and_dock_return() -> None:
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

    # Launch from dock toward (600, 420)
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

    # Step simulation forward 1.2s at 60Hz -> cursor converges near target
    for _ in range(72):
        engine.step(1.0 / 60.0)
    cur = engine.cursors["c0"]
    assert abs(cur.x - 600.0) < 15.0
    assert abs(cur.y - 420.0) < 15.0

    # Return to dock + kill flash
    engine.trigger_kill_flash()
    assert engine.kill_flash_progress >= 0.0
    engine.return_all_to_dock()
    for _ in range(60):
        engine.step(1.0 / 60.0)
    assert engine.cursors["c0"].state == CursorState.DOCKED
    assert engine.has_active_cursors() is False


def test_dock_overlay_command_bar_and_safety_modal_widgets(qt_app) -> None:
    dock = RightCursorDock(max_cursors=5, opacity=0.88)
    dock.position_on_right_edge()
    dock.show()
    ax, ay = dock.get_slot_anchor(0)
    assert isinstance(ax, (int, float)) and isinstance(ay, (int, float))

    snaps = [
        CursorSnapshot(id="c0", name="Navigator", state=CursorState.MOVING, target_x=400, target_y=300, dock_slot=0),
        CursorSnapshot(id="c1", name="Drums", state=CursorState.DOCKED, dock_slot=1),
    ]
    dock.set_cursors(snaps)
    dock.set_status("running", "Working")
    dock.pulse_kill()

    overlay = MultiCursorOverlay(dock_slot_provider=dock.get_slot_anchor)
    overlay.show()
    overlay.update_cursors(snaps)
    overlay.add_annotation(AnnotationMark(kind="callout", x=400, y=300, text="Target"))
    overlay.trigger_kill_flash()
    assert overlay.is_animating() is True
    overlay.clear_annotations()

    manager = MultiCursorOverlayManager(dock_slot_provider=dock.get_slot_anchor)
    manager.show_all()
    manager.update_cursors(snaps)

    cmd = LiquidCommandBar(effort=ModelEffort.BALANCED, pace=ActionPace.SMOOTH)
    submitted_goals: list[str] = []
    submitted_steers: list[str] = []
    cmd.goal_submitted.connect(submitted_goals.append)
    cmd.steer_submitted.connect(submitted_steers.append)
    cmd.set_has_api_keys(False)
    cmd.summon()
    cmd.set_plan(TaskPlan(goal="Test", tasks=[SubTask(id="t1", title="Step 1", status=TaskStatus.DONE)]))
    cmd.append_log("info", "Aether", "Ready")

    # SafetyModal Approve & Deny signals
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

    t_dict_fail = _KeyTestThread(
        0,
        "AIzaSyDummyKey000000000000000000",
        tester=lambda k: {"ok": False, "message": "Invalid API key"},
    )
    t_dict_fail.finished_result.connect(lambda i, ok, m: results.append((i, ok, m)))
    t_dict_fail.run()

    t_dict_ok = _KeyTestThread(
        1,
        "AIzaSyDummyKey000000000000000001",
        tester=lambda k: {"ok": True, "message": "Connected via gemini-3.5-flash-lite"},
    )
    t_dict_ok.finished_result.connect(lambda i, ok, m: results.append((i, ok, m)))
    t_dict_ok.run()

    t_tuple = _KeyTestThread(
        2,
        "AIzaSyDummyKey000000000000000002",
        tester=lambda k: (True, "Tuple OK"),
    )
    t_tuple.finished_result.connect(lambda i, ok, m: results.append((i, ok, m)))
    t_tuple.run()

    # 2. Verify fallback without tester calls GeminiKeyPool(AetherConfig()).test_key (NOT broken classmethod)
    t_default = _KeyTestThread(3, "AIzaSyDummyKey000000000000000003", tester=None)
    t_default.finished_result.connect(lambda i, ok, m: results.append((i, ok, m)))
    t_default.run()

    assert results[0] == (0, False, "Invalid API key")
    assert results[1] == (1, True, "Connected via gemini-3.5-flash-lite")
    assert results[2] == (2, True, "Tuple OK")
    assert results[3][0] == 3 and isinstance(results[3][1], bool) and bool(results[3][2])
    assert "TypeError" not in results[3][2]

    # 3. Verify SettingsDialog build_config + custom expert creation
    created_payloads: list[dict] = []
    cfg = AetherConfig(
        api_keys=[ApiKeyEntry(label="P1", key="AIzaSyKeyOne000000000000000001")],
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
    dlg.close()


def test_aether_app_full_wiring_and_clean_shutdown(qt_app, tmp_path: Path, monkeypatch) -> None:
    monkeypatch.setenv("AETHER_CONFIG_DIR", str(tmp_path / "cfg"))
    cfg = AetherConfig(max_cursors=5)
    controller = AetherApp(qt_app, config=cfg, auto_demo=False)
    controller.start()
    try:
        assert controller.bridge.is_running is True
        assert controller.bridge.orchestrator is not None

        # Verify thread-safe dock anchor cache populated
        ax, ay = controller._get_threadsafe_dock_anchor(0)
        assert ax > 0 and ay >= 0

        # Trigger Esc x2 emergency stop cleanly
        controller.trigger_emergency_stop()
        QCoreApplication.processEvents()
        time.sleep(0.05)
        QCoreApplication.processEvents()
    finally:
        controller.shutdown()

    assert controller.bridge.is_running is False


def test_cli_version_headless_demo_and_install_fl_bridge(tmp_path: Path) -> None:
    repo_root = Path(__file__).resolve().parent.parent
    env = os.environ.copy()
    env["AETHER_CONFIG_DIR"] = str(tmp_path / "cli_cfg")

    # 1. --version
    r_ver = subprocess.run(
        [sys.executable, "-m", "aether", "--version"],
        cwd=str(repo_root),
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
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

    # 3. --headless --demo
    r_demo = subprocess.run(
        [sys.executable, "-m", "aether", "--headless", "--demo"],
        cwd=str(repo_root),
        env=env,
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    assert "[FINISHED] success=True" in r_demo.stdout
