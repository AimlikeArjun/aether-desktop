"""Automated tests for aether.models and aether.config."""

from __future__ import annotations

import json
from pathlib import Path

from aether.config import (
    DEFAULT_AUDITOR_MODELS,
    DEFAULT_PLANNER_MODELS,
    DEFAULT_WORKER_MODELS,
    AetherConfig,
    ApiKeyEntry,
    get_config_dir,
    get_config_path,
    load_config,
    mask_key,
    save_config,
)
from aether.models import (
    CURSOR_PALETTE,
    ActionBatch,
    ActionPace,
    AnnotationMark,
    AtomicAction,
    AuditVerdict,
    CursorRole,
    CursorSnapshot,
    CursorState,
    ExecutionChannel,
    ExpertPackInfo,
    GraphPatch,
    ModelEffort,
    RiskLevel,
    SafetyPromptRequest,
    ScreenFrame,
    SpeedMode,
    SubTask,
    SwarmEvent,
    TaskPlan,
    TaskStatus,
    UIElementInfo,
)


def test_speed_mode_decoupled_mapping() -> None:
    assert SpeedMode.DELIBERATE.to_decoupled() == (ModelEffort.BALANCED, ActionPace.DELIBERATE)
    assert SpeedMode.BALANCED.to_decoupled() == (ModelEffort.BALANCED, ActionPace.SMOOTH)
    assert SpeedMode.TURBO.to_decoupled() == (ModelEffort.FAST, ActionPace.TURBO)
    assert SpeedMode.COACH.to_decoupled() == (ModelEffort.BALANCED, ActionPace.DELIBERATE)


def test_atomic_action_clamps_normalized_coordinates() -> None:
    act = AtomicAction(action="click", x=-50, y=1500, end_x=999.4, end_y=-1.2)
    assert act.x == 0
    assert act.y == 999
    assert act.end_x == 999
    assert act.end_y == 0

    act_none = AtomicAction(action="wait", duration_ms=100)
    assert act_none.x is None
    assert act_none.y is None


def test_screen_frame_coordinate_roundtrip_and_uia_formatting() -> None:
    el = UIElementInfo(
        name="Play Button",
        control_type="Button",
        automation_id="btn_play",
        rect=(100, 50, 200, 90),
        norm_x=500,
        norm_y=250,
    )
    frame = ScreenFrame(
        width=1920,
        height=1080,
        monitor_left=1920,
        monitor_top=0,
        active_window_title="FL Studio 24",
        active_process_name="FL64.exe",
        uia_elements=[el],
    )

    # Multi-monitor offset denormalize + normalize round-trip
    px, py = frame.denormalize(500, 500)
    assert 1920 <= px <= 3839
    assert 0 <= py <= 1079
    nx, ny = frame.normalize(px, py)
    assert abs(nx - 500) <= 1
    assert abs(ny - 500) <= 1

    # Boundary clamping
    assert frame.denormalize(-99, 9999) == (1920, 1079)
    assert frame.normalize(0, 5000) == (0, 999)

    compact = frame.format_uia_compact()
    assert "Play Button" in compact
    assert "btn_play" in compact
    assert "(500,250)" in compact or "500" in compact


def test_models_clamping_and_serialization() -> None:
    plan = TaskPlan(
        goal="Test goal",
        recommended_cursors=99,
        tasks=[
            SubTask(id="t1", title="Step 1", role_hint=CursorRole.NAVIGATOR, channel=ExecutionChannel.UIA_DIRECT),
        ],
    )
    assert plan.recommended_cursors == 6

    verdict = AuditVerdict(passed=True, confidence=2.5)
    assert verdict.confidence == 1.0
    verdict_low = AuditVerdict(passed=False, confidence=-0.5)
    assert verdict_low.confidence == 0.0

    batch = ActionBatch(
        thought="Click ok",
        actions=[AtomicAction(action="click", x=500, y=500)],
        annotation=AnnotationMark(kind="ring", x=500, y=500, text="Target"),
    )
    req = SafetyPromptRequest(
        cursor_id="c1",
        task_id="t1",
        action=AtomicAction(action="hotkey", keys=["shift", "delete"], risk_level=RiskLevel.DESTRUCTIVE),
        summary="Permanent delete",
        verdict=verdict_low,
    )
    evt = SwarmEvent(kind="safety_prompt", payload=req.model_dump(mode="json"))
    raw = evt.model_dump_json()
    restored = SwarmEvent.model_validate_json(raw)
    assert restored.kind == "safety_prompt"
    assert restored.payload["cursor_id"] == "c1"
    assert batch.annotation is not None
    assert len(CURSOR_PALETTE) == 8
    snap = CursorSnapshot(id="c0", name="Navigator", state=CursorState.DOCKED)
    assert snap.color_hex == CURSOR_PALETTE[0]
    patch = GraphPatch(reason="Replan", cancel_task_ids=["t1"])
    assert patch.cancel_task_ids == ["t1"]
    pack = ExpertPackInfo(id="custom", name="Custom", enabled=True)
    assert pack.id == "custom"


def test_mask_key_and_api_key_entry_redaction() -> None:
    assert mask_key("") == "<empty>"
    assert mask_key("short") == "****"
    fake_aiza = "AIza" + "DummyTestVal00001234ABCD"
    assert mask_key(fake_aiza) == "AIza...ABCD"

    fake_aq = "AQ." + "TestAuthKeyPlaceholder9988"
    assert mask_key(fake_aq) == "AQ.T...9988"

    secret = "AQ." + "SuperSecretNeverLogMe987654"
    entry = ApiKeyEntry(label="  Proj A  ", key=f"  {secret}  ", project_hint=" proj-a ")
    assert entry.label == "Proj A"
    assert entry.key == secret
    assert secret not in repr(entry)
    assert secret not in str(entry)
    assert "AQ.S...7654" in repr(entry)


def test_v2_version_defaults_and_pyinstaller_meipass_helpers(tmp_path: Path, monkeypatch) -> None:
    import sys

    from aether import __version__
    from aether.config import get_builtin_experts_dir, get_bundle_root

    assert __version__ == "2.0.0"

    cfg = AetherConfig()
    assert cfg.min_idle_dock_ms == 350
    assert cfg.action_pace == ActionPace.TURBO
    # Retired gemini-2.0-flash must not be in default waterfalls
    for models in (cfg.worker_models, cfg.planner_models, cfg.auditor_models):
        assert "gemini-2.0-flash" not in models
        assert any(m.startswith("gemini-2.5") for m in models)

    # Simulate PyInstaller frozen onefile bundle with sys._MEIPASS
    fake_bundle = tmp_path / "meipass_bundle"
    fake_experts = fake_bundle / "aether" / "experts"
    fake_experts.mkdir(parents=True)
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "_MEIPASS", str(fake_bundle), raising=False)

    assert get_bundle_root() == fake_bundle
    assert get_builtin_experts_dir() == fake_experts


def test_config_save_load_and_dotenv_merge(tmp_path: Path, monkeypatch) -> None:
    cfg_dir = tmp_path / "aether_cfg"
    monkeypatch.setenv("AETHER_CONFIG_DIR", str(cfg_dir))
    monkeypatch.delenv("GEMINI_API_KEYS", raising=False)
    monkeypatch.delenv("GEMINI_API_KEY", raising=False)

    assert get_config_dir() == cfg_dir
    assert get_config_path() == cfg_dir / "config.json"

    key1 = "AQ." + "TestKeyOne00000000000001"
    key2 = "AIza" + "TestKeyTwo000000000002"
    key3 = "AQ." + "EnvKeyThree000000000003"
    key4 = "AIza" + "EnvKeyFour000000000004"

    cfg = AetherConfig(
        api_keys=[
            ApiKeyEntry(label="P1", key=key1, enabled=True),
            ApiKeyEntry(label="P2", key=key2, enabled=False),
        ],
        max_cursors=99,
        min_idle_dock_ms=10,
        dock_opacity=0.1,
    )
    assert cfg.max_cursors == 8
    assert cfg.min_idle_dock_ms == 250
    assert cfg.dock_opacity == 0.35
    assert len(cfg.active_api_keys()) == 1
    assert cfg.has_api_keys() is True
    assert cfg.worker_models == DEFAULT_WORKER_MODELS
    assert cfg.planner_models == DEFAULT_PLANNER_MODELS
    assert cfg.auditor_models == DEFAULT_AUDITOR_MODELS

    summary = cfg.redacted_summary()
    dumped_summary = json.dumps(summary)
    assert key1 not in dumped_summary
    assert mask_key(key1) in dumped_summary

    saved_path = save_config(cfg)
    assert saved_path.is_file()

    # Write a .env in config dir and verify deduplicated merge (AQ.* and AIza*)
    (cfg_dir / ".env").write_text(
        f'GEMINI_API_KEYS="{key1},{key3}"\n'
        f"GEMINI_API_KEY={key4}\n",
        encoding="utf-8",
    )

    loaded = load_config(saved_path, load_env=True)
    keys = [k.key for k in loaded.api_keys]
    assert keys.count(key1) == 1
    assert key3 in keys
    assert key4 in keys

    # Verify corrupt config falls back to defaults gracefully
    bad_path = tmp_path / "bad_config.json"
    bad_path.write_text("{not valid json", encoding="utf-8")
    fallback = load_config(bad_path, load_env=False)
    assert isinstance(fallback, AetherConfig)
    assert fallback.api_keys == []
