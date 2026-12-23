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


def test_dwm_click_through_preserves_ws_ex_layered_and_transparent(monkeypatch) -> None:
    """CRITICAL WIN11 REGRESSION TEST: click-through overlays MUST keep WS_EX_LAYERED | WS_EX_TRANSPARENT."""
    import aether.platform.dwm as dwm_mod

    required_click_through = (
        dwm_mod.WS_EX_LAYERED
        | dwm_mod.WS_EX_TRANSPARENT
        | dwm_mod.WS_EX_TOPMOST
        | dwm_mod.WS_EX_TOOLWINDOW
        | dwm_mod.WS_EX_NOACTIVATE
    )

    # 1. Pure bitmask invariant: click_through=True MUST set BOTH WS_EX_LAYERED and WS_EX_TRANSPARENT
    style_ct = dwm_mod._compute_overlay_ex_style(0, click_through=True)
    assert (style_ct & required_click_through) == required_click_through

    # Even if input ex_style already has WS_EX_LAYERED, click_through=True MUST NOT strip it
    style_ct2 = dwm_mod._compute_overlay_ex_style(dwm_mod.WS_EX_LAYERED, click_through=True)
    assert bool(style_ct2 & dwm_mod.WS_EX_LAYERED) is True
    assert bool(style_ct2 & dwm_mod.WS_EX_TRANSPARENT) is True

    # 2. Floating Acrylic windows (click_through=False) MUST clear WS_EX_TRANSPARENT & WS_EX_LAYERED
    style_acrylic = dwm_mod._compute_overlay_ex_style(required_click_through, click_through=False)
    assert bool(style_acrylic & dwm_mod.WS_EX_TRANSPARENT) is False
    assert bool(style_acrylic & dwm_mod.WS_EX_LAYERED) is False
    assert bool(style_acrylic & dwm_mod.WS_EX_TOPMOST) is True

    # 3. Simulated Win32 path for configure_overlay_window / make_click_through_overlay
    applied: dict[str, int] = {"ex_style": 0, "swp_calls": 0, "wda_calls": 0}

    class _FakeUser32:
        def SetWindowPos(self, *_args) -> int:
            applied["swp_calls"] += 1
            return 1

        def SetWindowDisplayAffinity(self, *_args) -> int:
            applied["wda_calls"] += 1
            # Simulate Win11 ERROR_NOT_ENOUGH_MEMORY (8) best-effort fallback on layered windows
            return 0

    fake_u32 = _FakeUser32()
    monkeypatch.setattr(dwm_mod.sys, "platform", "win32")
    monkeypatch.setattr(dwm_mod, "_get_win32_libs", lambda: (None, fake_u32))
    monkeypatch.setattr(dwm_mod, "_get_ex_style", lambda _u32, _hwnd: 0)
    monkeypatch.setattr(
        dwm_mod,
        "_set_ex_style",
        lambda _u32, _hwnd, val: applied.__setitem__("ex_style", int(val)),
    )

    ok = dwm_mod.make_click_through_overlay(12345, exclude_capture=True)
    assert ok is True
    assert (applied["ex_style"] & required_click_through) == required_click_through
    assert applied["swp_calls"] == 1
    assert applied["wda_calls"] == 1


def test_input_engine_and_arbiter_dry_run_skydive_speed_and_abort() -> None:
    moves: list[tuple[int, int]] = []
    engine = InputEngine(dry_run=True, cursor_move_callback=lambda x, y: moves.append((x, y)))
    arbiter = InputArbiter(engine=engine)
    frame = ScreenFrame(width=1920, height=1080)

    async def _run() -> None:
        t0 = time.perf_counter()
        click_act = AtomicAction(action="click", x=500, y=500)
        ok = await arbiter.execute_action("cursor-0", click_act, frame=frame, pace=ActionPace.TURBO)
        assert ok is True
        assert moves, "Expected cursor_move_callback to be invoked"

        type_act = AtomicAction(action="type_text", text="Skydive fast typing!")
        ok_type = await arbiter.execute_action("cursor-0", type_act, frame=frame, pace=ActionPace.TURBO)
        assert ok_type is True
        elapsed = time.perf_counter() - t0
        assert elapsed < 0.20, f"TURBO click+type took too long: {elapsed:.3f}s"

        # Abort cancels execution cleanly and releases modifiers
        arbiter.abort_all()
        assert arbiter.is_aborted is True
        ok_aborted = await arbiter.execute_action("cursor-0", click_act, frame=frame, pace=ActionPace.TURBO)
        assert ok_aborted is False

        arbiter.reset_abort()
        assert arbiter.is_aborted is False

    asyncio.run(_run())


def test_safety_hook_manager_chaining_ignores_injected_and_clears_on_stop() -> None:
    import inspect
    from aether.platform.safety_hooks import WM_MOUSEHWHEEL, WM_MOUSEWHEEL

    killed: list[bool] = []
    overridden: list[bool] = []
    spotlights: list[bool] = []

    # Default move_deadzone_px raised to 22.0 in v2
    default_hooks = SafetyHookManager()
    assert default_hooks._move_deadzone_px == 22.0

    # Verify Win32 low-level hook callbacks unconditionally chain to CallNextHookEx (never swallow events!)
    pump_src = inspect.getsource(SafetyHookManager._run_win32_hook_pump)
    assert "return int(user32.CallNextHookEx(None, n_code, w_param, l_param))" in pump_src
    assert pump_src.count("CallNextHookEx(None, n_code, w_param, l_param)") >= 2

    hooks = SafetyHookManager(
        esc_window_s=0.45,
        move_deadzone_px=22.0,
        override_cooldown_s=0.0,
        on_kill_switch=lambda: killed.append(True),
        on_user_override=lambda: overridden.append(True),
        on_spotlight_hotkey=lambda: spotlights.append(True),
    )
    hooks.start()
    try:
        hooks.set_agents_active(True)
        assert hooks.agents_active is True

        # 1. Synthetic/injected events MUST be ignored (LLMHF_INJECTED / LLKHF_INJECTED / AETHER_EXTRA_INFO)
        hooks.process_mouse_event(100, 100, LLMHF_INJECTED, AETHER_EXTRA_INFO, WM_MOUSEMOVE)
        hooks.process_mouse_event(500, 500, 0, AETHER_EXTRA_INFO, WM_MOUSEMOVE)
        hooks.process_mouse_event(500, 500, LLMHF_INJECTED, 0, WM_LBUTTONDOWN)
        hooks.process_key_event(VK_ESCAPE, LLKHF_INJECTED, AETHER_EXTRA_INFO, WM_KEYDOWN)
        hooks.process_key_event(VK_ESCAPE, LLKHF_INJECTED, AETHER_EXTRA_INFO, WM_KEYDOWN)
        time.sleep(0.05)
        assert killed == []
        assert overridden == []

        # 2. Scroll wheel events never block or falsely trigger override; tiny <22px jitters ignored
        assert hooks.process_mouse_event(100, 100, 0, 0, WM_MOUSEWHEEL) is None
        assert hooks.process_mouse_event(100, 100, 0, 0, WM_MOUSEHWHEEL) is None
        hooks.process_mouse_event(100, 100, 0, 0, WM_MOUSEMOVE)
        hooks.process_mouse_event(110, 100, 0, 0, WM_MOUSEMOVE)  # 10px < 22px deadzone
        time.sleep(0.05)
        assert overridden == []

        # 3. Physical mouse movement > 22px deadzone while agents active -> user override
        hooks.process_mouse_event(140, 100, 0, 0, WM_MOUSEMOVE)
        time.sleep(0.05)
        assert len(overridden) >= 1

        # 4. Physical Ctrl+Space -> spotlight hotkey
        hooks.process_key_event(VK_CONTROL, 0, 0, WM_KEYDOWN)
        hooks.process_key_event(VK_SPACE, 0, 0, WM_KEYDOWN)
        hooks.process_key_event(VK_SPACE, 0, 0, WM_KEYUP)
        hooks.process_key_event(VK_CONTROL, 0, 0, WM_KEYUP)
        time.sleep(0.05)
        assert len(spotlights) >= 1

        # 5. Physical double-Esc within window -> kill switch
        hooks.process_key_event(VK_ESCAPE, 0, 0, WM_KEYDOWN)
        hooks.process_key_event(VK_ESCAPE, 0, 0, WM_KEYUP)
        hooks.process_key_event(VK_ESCAPE, 0, 0, WM_KEYDOWN)
        hooks.process_key_event(VK_ESCAPE, 0, 0, WM_KEYUP)
        time.sleep(0.05)
        assert len(killed) >= 1
        assert hooks.kill_event.is_set()
    finally:
        hooks.stop()

    # CRITICAL v2 INVARIANT: stop() MUST clear agents_active to False
    assert hooks.agents_active is False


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
