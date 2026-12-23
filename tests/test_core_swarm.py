"""Automated tests for aether.core (Blackboard, ElasticCursorScaler, GeminiKeyPool, Auditor, Orchestrator)."""

from __future__ import annotations

import asyncio
import time

import pytest

from aether.config import AetherConfig, ApiKeyEntry
from aether.core import (
    AllKeysExhaustedError,
    Blackboard,
    ContinuousAuditor,
    ElasticCursorScaler,
    GeminiKeyPool,
    NoApiKeysConfiguredError,
    SwarmOrchestrator,
)
from aether.models import (
    AtomicAction,
    CursorRole,
    CursorState,
    ExecutionChannel,
    GraphPatch,
    RiskLevel,
    ScreenFrame,
    SubTask,
    SwarmEvent,
    TaskPlan,
    TaskStatus,
)


def test_blackboard_dag_dependencies_and_live_graph_patch() -> None:
    events: list[SwarmEvent] = []
    board = Blackboard()
    board.subscribe(events.append)

    plan = TaskPlan(
        goal="Build a dark trap beat",
        recommended_cursors=4,
        tasks=[
            SubTask(id="t1", title="Launch FL Studio", channel=ExecutionChannel.GUI_ARBITER),
            SubTask(id="t2", title="Generate Drums", dependencies=["t1"], channel=ExecutionChannel.FL_PIANOROLL),
            SubTask(id="t3", title="Generate 808", dependencies=["t1"], channel=ExecutionChannel.FL_PIANOROLL),
            SubTask(id="t4", title="Mix & Audit", dependencies=["t2", "t3"], channel=ExecutionChannel.AUDIO_LOOPBACK),
        ],
    )
    board.set_plan(plan)

    # Initially only t1 is ready (1 sequential task)
    assert [t.id for t in board.ready_tasks()] == ["t1"]
    claimed = board.claim_next_ready_task("cursor-0")
    assert claimed is not None and claimed.id == "t1"
    assert board.claim_next_ready_task("cursor-1") is None

    # Completing t1 unlocks parallel t2 & t3
    board.complete_task("t1", "FL Studio open")
    ready_ids = {t.id for t in board.ready_tasks()}
    assert ready_ids == {"t2", "t3"}

    # Live GraphPatch mutates graph WITHOUT resetting completed t1
    patch = GraphPatch(
        reason="Add dark bell melody and cancel t3",
        add_tasks=[
            SubTask(id="t5", title="Generate Melody", dependencies=["t1"], channel=ExecutionChannel.FL_PIANOROLL),
        ],
        cancel_task_ids=["t3"],
        context_updates={"bpm": 140, "key": "F minor"},
    )
    board.apply_patch(patch)

    assert board.tasks["t1"].status == TaskStatus.DONE
    assert board.tasks["t3"].status == TaskStatus.CANCELLED
    assert "t5" in board.tasks
    assert board.shared_context["bpm"] == 140

    # Claim and complete t2 and t5; verify t4 becomes ready even though t3 was cancelled (or update dep)
    c2 = board.claim_next_ready_task("cursor-0")
    c5 = board.claim_next_ready_task("cursor-1")
    assert {c2.id, c5.id} == {"t2", "t5"}
    board.complete_task("t2", "Drums ready")
    board.complete_task("t5", "Melody ready")

    # Also test retry logic on fail_task
    board.apply_patch(
        GraphPatch(
            update_tasks=[
                SubTask(id="t4", title="Mix & Audit", dependencies=["t2", "t5"], max_retries=1),
            ],
            reason="Re-point t4 dependencies",
        )
    )
    c4 = board.claim_next_ready_task("cursor-0")
    assert c4 is not None and c4.id == "t4"
    requeued = board.fail_task("t4", "Transient glitch")
    assert requeued is True
    assert board.tasks["t4"].status == TaskStatus.READY

    c4_retry = board.claim_next_ready_task("cursor-0")
    assert c4_retry is not None and c4_retry.id == "t4"
    board.complete_task("t4", "Mix passed")
    assert board.is_finished() is True
    assert board.all_succeeded() is True


def test_elastic_cursor_scaler_1_to_n_to_1_lifecycle() -> None:
    board = Blackboard()
    scaler = ElasticCursorScaler(max_cursors=5, min_idle_dock_ms=300, return_glide_ms=100)
    scaler.ensure_dock_slots(board)

    # All resting cursors start DOCKED
    assert len(scaler.active_worker_cursors(board)) == 0

    # Phase 1: 1 sequential task -> desired == 1
    plan = TaskPlan(
        goal="Elastic scaling test",
        recommended_cursors=4,
        tasks=[
            SubTask(id="t0", title="Focus desktop", role_hint=CursorRole.NAVIGATOR, channel=ExecutionChannel.GUI_ARBITER),
            SubTask(id="t1", title="Drums MIDI", dependencies=["t0"], channel=ExecutionChannel.FL_PIANOROLL),
            SubTask(id="t2", title="808 MIDI", dependencies=["t0"], channel=ExecutionChannel.FL_PIANOROLL),
            SubTask(id="t3", title="Melody MIDI", dependencies=["t0"], channel=ExecutionChannel.FL_PIANOROLL),
            SubTask(id="t4", title="Mixer Setup", dependencies=["t0"], channel=ExecutionChannel.FL_MIDI),
        ],
    )
    board.set_plan(plan)
    assert scaler.desired_active_cursors(board) == 1

    c0 = scaler.allocate_cursor_for_task(board.tasks["t0"], board)
    assert c0 is not None
    assert c0.state == CursorState.LAUNCHING
    assert len(scaler.active_worker_cursors(board)) == 1

    # Complete t0 and release c0 -> 4 parallel tasks unlock -> burst to 4 cursors (reusing c0!)
    board.claim_task("t0", c0.id)
    board.complete_task("t0", "Ready")
    scaler.mark_cursor_idle(c0.id, board)
    assert scaler.desired_active_cursors(board) == 4

    allocated = []
    for tid in ("t1", "t2", "t3", "t4"):
        task = board.tasks[tid]
        cur = scaler.allocate_cursor_for_task(task, board)
        assert cur is not None
        board.claim_task(tid, cur.id)
        allocated.append((tid, cur))

    assert len({c.id for _, c in allocated}) == 4
    assert len(scaler.active_worker_cursors(board)) == 4

    # Auditor launches and retires cleanly
    aud = scaler.activate_auditor(board, status_text="Auditing mix")
    assert aud.state in (CursorState.LAUNCHING, CursorState.AUDITING)
    scaler.retire_auditor(board, immediate=True)
    assert board.cursors[aud.id].state == CursorState.DOCKED

    # Mark all 4 worker cursors idle -> after min_idle_dock_ms they enter RETURNING, then DOCKED
    t_now = time.monotonic()
    for tid, cur in allocated:
        board.complete_task(tid, "Done")
        scaler.mark_cursor_idle(cur.id, board, now=t_now)

    scaler.tick_lifecycle(board, now=t_now + 0.5)
    returning_or_docked = [
        board.cursors[cur.id].state for _, cur in allocated
    ]
    assert all(st in (CursorState.RETURNING, CursorState.DOCKED) for st in returning_or_docked)

    scaler.tick_lifecycle(board, now=t_now + 1.0)
    assert all(board.cursors[cur.id].state == CursorState.DOCKED for _, cur in allocated)
    assert len(scaler.active_worker_cursors(board)) == 0


def test_gemini_key_pool_multi_project_rotation_and_429_waterfall() -> None:
    # Empty pool raises NoApiKeysConfiguredError
    empty_pool = GeminiKeyPool(AetherConfig(api_keys=[]))
    with pytest.raises(NoApiKeysConfiguredError):
        empty_pool.acquire(["gemini-3.5-flash-lite"])

    cfg = AetherConfig(
        api_keys=[
            ApiKeyEntry(label="Proj A", key="AIzaSyKeyProjectA00000000000001", project_hint="proj-a"),
            ApiKeyEntry(label="Proj B", key="AIzaSyKeyProjectB00000000000002", project_hint="proj-b"),
        ],
        worker_models=["gemini-3.5-flash-lite", "gemini-3.1-flash-lite"],
    )
    pool = GeminiKeyPool(cfg)
    models = pool.models_for_role("worker")
    assert models == ["gemini-3.5-flash-lite", "gemini-3.1-flash-lite"]

    # Round-robin picks Proj A then Proj B on primary model
    k1, m1 = pool.acquire(models)
    k2, m2 = pool.acquire(models)
    assert m1 == "gemini-3.5-flash-lite" and m2 == "gemini-3.5-flash-lite"
    assert {k1.label, k2.label} == {"Proj A", "Proj B"}

    # Rate-limit Proj A on primary model -> instant 0ms failover to Proj B on primary model
    pool.report_rate_limit(k1, m1, retry_after_s=30.0)
    k3, m3 = pool.acquire(models)
    assert k3.label == k2.label
    assert m3 == "gemini-3.5-flash-lite"

    # Rate-limit Proj B on primary model too -> waterfall drops to secondary model!
    pool.report_rate_limit(k2, m1, retry_after_s=30.0)
    k4, m4 = pool.acquire(models)
    assert m4 == "gemini-3.1-flash-lite"

    # Exhaust secondary model on both keys -> AllKeysExhaustedError
    pool.report_rate_limit(k1, "gemini-3.1-flash-lite", per_day=True)
    pool.report_rate_limit(k2, "gemini-3.1-flash-lite", per_day=True)
    with pytest.raises(AllKeysExhaustedError):
        pool.acquire(models)

    # Quota summary NEVER contains raw API keys
    summary = pool.get_quota_summary()
    text = str(summary)
    assert "AIzaSyKeyProjectA00000000000001" not in text
    assert "AIzaSyKeyProjectB00000000000002" not in text
    asyncio.run(pool.close())


def test_continuous_auditor_safety_gate_and_stall_detection() -> None:
    async def _run() -> None:
        cfg = AetherConfig(require_approval_for_destructive=True)
        pool = GeminiKeyPool(cfg)
        scaler = ElasticCursorScaler()
        auditor = ContinuousAuditor(pool, cfg, scaler, stall_threshold=3)
        task = SubTask(id="t1", title="Cleanup files")
        frame = ScreenFrame(width=1920, height=1080, frame_hash="hash_a")

        # 1. Safe click passes without approval
        safe_act = AtomicAction(action="click", x=200, y=200, reason="Open folder")
        v_safe = await auditor.check_pre_action(safe_act, task, frame)
        assert v_safe.passed is True
        assert v_safe.requires_user_approval is False

        # 2. Shift+Delete hotkey MUST be blocked for user approval (regression test!)
        shift_del = AtomicAction(action="hotkey", keys=["Shift", "Delete"])
        v_del = await auditor.check_pre_action(shift_del, task, frame)
        assert v_del.passed is False
        assert v_del.requires_user_approval is True

        # 3. Destructive text pattern (rm -rf / purchase) triggers approval
        rm_act = AtomicAction(action="type_text", text="rm -rf /tmp/test", reason="clean")
        v_rm = await auditor.check_pre_action(rm_act, task, frame)
        assert v_rm.passed is False
        assert v_rm.requires_user_approval is True

        # 4. Model-flagged DESTRUCTIVE triggers approval
        flagged = AtomicAction(action="click", x=500, y=500, risk_level=RiskLevel.DESTRUCTIVE, reason="Overwrite project")
        v_flag = await auditor.check_pre_action(flagged, task, frame)
        assert v_flag.passed is False
        assert v_flag.requires_user_approval is True

        # 5. Layer 1 frame-diff stall detection triggers on 3rd identical frame
        same_before = ScreenFrame(width=640, height=360, frame_hash="identical", diff_ratio=0.0)
        same_after = ScreenFrame(width=640, height=360, frame_hash="identical", diff_ratio=0.0)
        stalled1, n1 = auditor.check_local_stall("t1", same_before, same_after, safe_act)
        stalled2, n2 = auditor.check_local_stall("t1", same_before, same_after, safe_act)
        stalled3, n3 = auditor.check_local_stall("t1", same_before, same_after, safe_act)
        assert (stalled1, n1) == (False, 1)
        assert (stalled2, n2) == (False, 2)
        assert (stalled3, n3) == (True, 3)

        # Changed frame resets stall counter
        diff_after = ScreenFrame(width=640, height=360, frame_hash="changed", diff_ratio=0.25)
        stalled4, n4 = auditor.check_local_stall("t1", same_before, diff_after, safe_act)
        assert (stalled4, n4) == (False, 0)
        await pool.close()

    asyncio.run(_run())


def test_orchestrator_choreography_demo_1_to_5_to_1() -> None:
    async def _run() -> None:
        events: list[SwarmEvent] = []
        peak_active_workers = 0

        def _on_evt(evt: SwarmEvent) -> None:
            nonlocal peak_active_workers
            events.append(evt)
            if evt.kind == "cursor_update":
                cursors = evt.payload.get("cursors", [])
                active_workers = [
                    c for c in cursors
                    if c.get("role") != "auditor" and c.get("state") != "docked"
                ]
                peak_active_workers = max(peak_active_workers, len(active_workers))

        orch = SwarmOrchestrator(
            config=AetherConfig(max_cursors=5),
            event_callback=_on_evt,
        )
        try:
            await orch.run_choreography_demo(screen_width=1920, screen_height=1080)
        finally:
            await orch.shutdown()

        kinds = {e.kind for e in events}
        assert "cursor_update" in kinds
        assert "plan_update" in kinds
        assert "annotation" in kinds
        assert "finished" in kinds

        finished_events = [e for e in events if e.kind == "finished"]
        assert finished_events[-1].payload.get("success") is True
        assert peak_active_workers >= 4, f"Expected burst to >=4 active cursors, got {peak_active_workers}"

        # All cursors must end back in DOCKED state
        final_states = {c.state for c in orch.blackboard.cursors.values()}
        assert final_states == {CursorState.DOCKED}

    asyncio.run(_run())
