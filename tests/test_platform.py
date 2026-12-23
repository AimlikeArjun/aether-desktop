"""Automated tests for aether.platform (Linux CI fallbacks + Win32 struct invariants)."""

from __future__ import annotations

import asyncio
import ctypes
import math
import time

import numpy as np
from PIL import Image

from aether.models import ActionPace, AtomicAction, ScreenFrame, UIElementInfo
from aether.platform import (
    AETHER_EXTRA_INFO,
    INPUT,
    LLKHF_INJECTED,
    LLMHF_INJECTED,
    AudioLoopbackCapturer,
    InputArbiter,
    InputEngine,
    SafetyHookManager,
    ScreenCapturer,
    UIAInspector,
    apply_liquid_acrylic,
    apply_liquid_glass,
    apply_sheet_of_glass,
    configure_overlay_window,
    enable_per_monitor_dpi_v2,
    exclude_from_capture,
    get_monitor_rects,
    get_virtual_screen_rect,
    make_click_through_overlay,
    resolve_vk,
)
from aether.platform.safety_hooks import (
    VK_CONTROL,
    VK_ESCAPE,
    VK_SPACE,
    WM_KEYDOWN,
    WM_KEYUP,
    WM_LBUTTONDOWN,
    WM_MOUSEMOVE,
)


def test_sendinput_struct_size_is_exact_40_bytes_on_64bit() -> None:
    expected = 40 if ctypes.sizeof(ctypes.c_void_p) == 8 else 28
    assert ctypes.sizeof(INPUT) == expected
    assert AETHER_EXTRA_INFO == 0xAE74E801


def test_vk_resolution_covers_common_keys() -> None:
    assert resolve_vk("enter") == 0x0D
    assert resolve_vk("esc") == 0x1B
    assert resolve_vk("ctrl") == 0x11
    assert resolve_vk("f7") == 0x76
    assert resolve_vk("a") == ord("A")
    assert resolve_vk("space") == 0x20
    assert resolve_vk("nonexistent_key_xyz") is None


def test_dpi_and_dwm_safe_non_windows_fallbacks() -> None:
    assert isinstance(enable_per_monitor_dpi_v2(), bool)
    monitors = get_monitor_rects()
    assert len(monitors) >= 1
    l, t, r, b = monitors[0]
    assert r > l and b > t

    vl, vt, vw, vh = get_virtual_screen_rect()
    assert vw > 0 and vh > 0

    # DWM helpers degrade safely on non-Windows without raising
    assert isinstance(apply_liquid_acrylic(0), bool)
    assert isinstance(apply_liquid_glass(0), bool)
    assert isinstance(apply_sheet_of_glass(0), bool)
    assert isinstance(exclude_from_capture(0), bool)
    assert isinstance(make_click_through_overlay(0), bool)
    assert isinstance(configure_overlay_window(0), bool)


def test_screen_capturer_mock_diff_and_roi() -> None:
    uia = UIAInspector()
    uia.set_mock_state(
        title="FL Studio 24 - DarkTrap.flp",
        process_name="FL64.exe",
        elements=[
            UIElementInfo(
                name="Channel Rack",
                control_type="Pane",
                automation_id="channel_rack",
                rect=(100, 100, 600, 500),
                norm_x=200,
                norm_y=300,
            )
        ],
    )
    cap = ScreenCapturer(uia_inspector=uia, mock_size=(640, 360))
    try:
        img1 = Image.new("RGB", (640, 360), color=(20, 24, 34))
        cap.set_mock_image(img1)
        f1 = cap.capture(media_resolution="medium", include_uia=True)
        assert f1.width == 640 and f1.height == 360
        assert len(f1.jpeg_bytes) > 100
        assert f1.frame_hash
        assert f1.active_process_name == "FL64.exe"
        assert len(f1.uia_elements) == 1

        # Same image -> diff_ratio == 0.0
        f2 = cap.capture(media_resolution="medium", include_uia=False)
        assert f2.diff_ratio == 0.0
        assert f2.frame_hash == f1.frame_hash

        # Brightly different image -> diff_ratio > 0.2
        img2 = Image.new("RGB", (640, 360), color=(240, 210, 180))
        cap.set_mock_image(img2)
        f3 = cap.capture(media_resolution="medium", include_uia=False)
        assert f3.diff_ratio > 0.2
        assert f3.frame_hash != f1.frame_hash

        # ROI capture returns valid JPEG bytes
        roi_bytes = cap.capture_roi_norm(200, 200, 400, 400)
        assert roi_bytes.startswith(b"\xff\xd8")
    finally:
        cap.close()
        uia.close()


def test_input_engine_and_arbiter_dry_run_execution() -> None:
    moves: list[tuple[int, int]] = []
    engine = InputEngine(dry_run=True, cursor_move_callback=lambda x, y: moves.append((x, y)))
    arbiter = InputArbiter(engine=engine)
    frame = ScreenFrame(width=1920, height=1080)

    async def _run() -> None:
        click_act = AtomicAction(action="click", x=500, y=500)
        ok = await arbiter.execute_action("cursor-0", click_act, frame=frame, pace=ActionPace.TURBO)
        assert ok is True
        assert moves, "Expected cursor_move_callback to be invoked during smooth move"

        # Abort cancels execution cleanly
        arbiter.abort_all()
        ok_aborted = await arbiter.execute_action("cursor-0", click_act, frame=frame, pace=ActionPace.TURBO)
        assert ok_aborted is False

        arbiter.reset_abort()
        type_act = AtomicAction(action="type_text", text="hello")
        ok_type = await arbiter.execute_action("cursor-0", type_act, frame=frame, pace=ActionPace.TURBO)
        assert ok_type is True

    asyncio.run(_run())


def test_safety_hook_manager_ignores_injected_and_detects_physical_events() -> None:
    killed: list[bool] = []
    overridden: list[bool] = []
    spotlights: list[bool] = []

    hooks = SafetyHookManager(
        esc_window_s=0.45,
        move_deadzone_px=12.0,
        override_cooldown_s=0.0,
        on_kill_switch=lambda: killed.append(True),
        on_user_override=lambda: overridden.append(True),
        on_spotlight_hotkey=lambda: spotlights.append(True),
    )
    hooks.start()
    try:
        hooks.set_agents_active(True)

        # 1. Synthetic/injected events MUST be ignored (LLMHF_INJECTED / LLKHF_INJECTED / AETHER_EXTRA_INFO)
        hooks.process_mouse_event(100, 100, LLMHF_INJECTED, AETHER_EXTRA_INFO, WM_MOUSEMOVE)
        hooks.process_mouse_event(500, 500, 0, AETHER_EXTRA_INFO, WM_MOUSEMOVE)
        hooks.process_mouse_event(500, 500, LLMHF_INJECTED, 0, WM_LBUTTONDOWN)
        hooks.process_key_event(VK_ESCAPE, LLKHF_INJECTED, AETHER_EXTRA_INFO, WM_KEYDOWN)
        hooks.process_key_event(VK_ESCAPE, LLKHF_INJECTED, AETHER_EXTRA_INFO, WM_KEYDOWN)
        time.sleep(0.05)
        assert killed == []
        assert overridden == []

        # 2. Physical mouse movement > deadzone while agents active -> user override
        hooks.process_mouse_event(100, 100, 0, 0, WM_MOUSEMOVE)
        hooks.process_mouse_event(140, 100, 0, 0, WM_MOUSEMOVE)
        time.sleep(0.05)
        assert len(overridden) >= 1

        # 3. Physical Ctrl+Space -> spotlight hotkey
        hooks.process_key_event(VK_CONTROL, 0, 0, WM_KEYDOWN)
        hooks.process_key_event(VK_SPACE, 0, 0, WM_KEYDOWN)
        hooks.process_key_event(VK_SPACE, 0, 0, WM_KEYUP)
        hooks.process_key_event(VK_CONTROL, 0, 0, WM_KEYUP)
        time.sleep(0.05)
        assert len(spotlights) >= 1

        # 4. Physical double-Esc within window -> kill switch
        hooks.process_key_event(VK_ESCAPE, 0, 0, WM_KEYDOWN)
        hooks.process_key_event(VK_ESCAPE, 0, 0, WM_KEYUP)
        hooks.process_key_event(VK_ESCAPE, 0, 0, WM_KEYDOWN)
        hooks.process_key_event(VK_ESCAPE, 0, 0, WM_KEYUP)
        time.sleep(0.05)
        assert len(killed) >= 1
        assert hooks.kill_event.is_set()
    finally:
        hooks.stop()


def test_audio_loopback_capturer_dsp_metrics() -> None:
    cap = AudioLoopbackCapturer()
    sr = 48000
    t = np.linspace(0.0, 0.5, sr // 2, endpoint=False)

    # Pure silence
    silent = np.zeros((len(t), 2), dtype=np.float32)
    m_silent = cap.analyze_pcm(silent, sample_rate=sr)
    assert m_silent["is_silent"] is True
    assert m_silent["clipped_samples"] == 0

    # Clean -6 dBFS 440Hz stereo sine wave
    amp = 10 ** (-6.0 / 20.0)
    sine = (amp * np.sin(2.0 * math.pi * 440.0 * t)).astype(np.float32)
    stereo = np.stack([sine, sine], axis=1)
    m_clean = cap.analyze_pcm(stereo, sample_rate=sr)
    assert m_clean["is_silent"] is False
    assert m_clean["clipped_samples"] == 0
    assert -8.0 <= m_clean["peak_dbfs"] <= -4.0

    # Hard-clipped signal
    clipped = np.clip(stereo * 4.0, -1.0, 1.0)
    m_clip = cap.analyze_pcm(clipped, sample_rate=sr)
    assert m_clip["clipped_samples"] > 0
