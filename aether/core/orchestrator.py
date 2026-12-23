"""Central SwarmOrchestrator coordinating Aether's Skydive-fast elastic multi-cursor engine.

Coordinates:
- `GeminiKeyPool` (AQ.*/AIza* dual-mode routing, 404/429 waterfall failover)
- `Blackboard` (live DAG, shared context, cursor snapshots, event fan-out)
- `ElasticCursorScaler` (snappy `1 -> N -> 1` cursor bursts & 350ms/180ms dock return)
- `GoalPlanner` (general-purpose fast planning + live `GraphPatch` mutation)
- `AutonomousWorker` pool (batched compound micro-action execution per active cursor)
- `ContinuousAuditor` (0ms inline safety/stall checks + non-blocking background watch)
- Platform backends (`ScreenCapturer`, `UIAInspector`, `InputArbiter`, `SafetyHookManager`)
- `ExpertRegistry` (general-purpose first; domain packs activate silently only when matched)
"""

from __future__ import annotations

import asyncio
import inspect
import logging
import time
from contextlib import asynccontextmanager
from typing import Any

from aether.config import AetherConfig, get_builtin_experts_dir
from aether.core.auditor import ContinuousAuditor
from aether.core.blackboard import Blackboard, EventCallback
from aether.core.gemini_pool import (
    AllKeysExhaustedError,
    GeminiKeyPool,
    GeminiPoolError,
    NoApiKeysConfiguredError,
)
from aether.core.planner import GoalPlanner
from aether.core.scaler import DockAnchorFn, ElasticCursorScaler
from aether.core.worker import AutonomousWorker
from aether.models import (
    ActionPace,
    CursorSnapshot,
    ExpertPackInfo,
    ModelEffort,
    SafetyPromptRequest,
    ScreenFrame,
    SubTask,
    SwarmEvent,
    TaskStatus,
)

logger = logging.getLogger(__name__)


# ---------------------------------------------------------------------------
# Lightweight Fallback InputArbiter (used only if platform.InputArbiter absent)
# ---------------------------------------------------------------------------


class AsyncInputArbiter:
    """Minimal fallback async gesture mutex + pause/abort barrier."""

    def __init__(self) -> None:
        self._lock = asyncio.Lock()
        self._paused: bool = False
        self._aborted: bool = False

    @property
    def is_paused(self) -> bool:
        return self._paused

    @property
    def is_aborted(self) -> bool:
        return self._aborted

    def pause(self) -> None:
        self._paused = True

    def resume(self) -> None:
        self._paused = False

    def abort_all(self) -> None:
        self._aborted = True
        self._paused = False

    def reset_abort(self) -> None:
        self._aborted = False

    @asynccontextmanager
    async def lease(self, cursor_id: str, timeout_s: float = 5.0):
        await asyncio.wait_for(self._lock.acquire(), timeout=timeout_s)
        try:
            yield
        finally:
            self._lock.release()


# ---------------------------------------------------------------------------
# Safe Platform & Expert Auto-Discovery Helpers (Dev + PyInstaller Frozen)
# ---------------------------------------------------------------------------


def _try_create_default_uia() -> Any | None:
    try:
        from aether.platform.uia import UIAInspector  # type: ignore

        return UIAInspector()
    except Exception:
        return None


def _try_create_default_capturer(uia_reader: Any | None) -> Any | None:
    try:
        from aether.platform.capture import ScreenCapturer  # type: ignore

        return ScreenCapturer(uia_inspector=uia_reader)
    except Exception:
        return None


def _try_create_default_arbiter(input_engine: Any | None) -> Any:
    try:
        from aether.platform.input_driver import InputArbiter, InputEngine  # type: ignore

        eng = input_engine if input_engine is not None else InputEngine()
        return InputArbiter(engine=eng)
    except Exception:
        return AsyncInputArbiter()


def _try_create_default_experts(disabled_ids: list[str]) -> Any | None:
    builtin_dir = get_builtin_experts_dir()
    for mod_path in ("aether.experts.loader", "aether.experts.registry"):
        try:
            mod = __import__(mod_path, fromlist=["ExpertRegistry"])
            cls = getattr(mod, "ExpertRegistry", None)
            if cls is not None:
                sig = inspect.signature(cls.__init__)
                kwargs: dict[str, Any] = {}
                if "disabled_ids" in sig.parameters:
                    kwargs["disabled_ids"] = disabled_ids
                if "builtin_dir" in sig.parameters:
                    kwargs["builtin_dir"] = builtin_dir
                elif "experts_dir" in sig.parameters:
                    kwargs["experts_dir"] = builtin_dir
                reg = cls(**kwargs)
                for loader_name in ("load_all", "discover"):
                    fn = getattr(reg, loader_name, None)
                    if callable(fn):
                        fn()
                        break
                return reg
        except Exception:
            continue
    return None


# ---------------------------------------------------------------------------
# SwarmOrchestrator
# ---------------------------------------------------------------------------


class SwarmOrchestrator:
    """Skydive-fast elastic `1 -> N -> 1` multi-cursor autonomous desktop engine."""

    def __init__(
        self,
        config: AetherConfig,
        event_callback: EventCallback | None = None,
        *,
        expert_registry: Any | None = None,
        capturer: Any | None = None,
        uia_reader: Any | None = None,
        input_arbiter: Any | None = None,
        input_engine: Any | None = None,
        safety_hooks: Any | None = None,
        audio_capturer: Any | None = None,
        audio_auditor: Any | None = None,
        dock_anchor_fn: DockAnchorFn | None = None,
    ) -> None:
        self._config: AetherConfig = config
        self._dock_anchor_fn: DockAnchorFn | None = dock_anchor_fn

        # Core state & AI router
        self.blackboard = Blackboard()
        if event_callback is not None:
            self.blackboard.subscribe(event_callback)

        self.gemini_pool = GeminiKeyPool(config)
        self.scaler = ElasticCursorScaler(
            max_cursors=config.max_cursors,
            min_idle_dock_ms=config.min_idle_dock_ms,
        )
        self.planner = GoalPlanner(self.gemini_pool)

        # Platform & Expert backends (injected or gracefully auto-discovered)
        self._uia_reader = uia_reader if uia_reader is not None else _try_create_default_uia()
        self._capturer = capturer if capturer is not None else _try_create_default_capturer(self._uia_reader)
        self._arbiter = (
            input_arbiter
            if input_arbiter is not None
            else _try_create_default_arbiter(input_engine)
        )
        self._input_engine = input_engine or getattr(self._arbiter, "engine", None)
        self._safety_hooks = safety_hooks
        self._audio_capturer = audio_capturer
        self._expert_registry = (
            expert_registry
            if expert_registry is not None
            else _try_create_default_experts(config.disabled_experts)
        )

        # Wire live cursor coordinate callback from InputArbiter -> Blackboard
        set_cb = getattr(self._arbiter, "set_cursor_callback", None)
        if callable(set_cb):
            set_cb(self._on_arbiter_cursor_pos)

        # Auditor & Worker template
        self.auditor = ContinuousAuditor(
            gemini_pool=self.gemini_pool,
            config=config,
            scaler=self.scaler,
            audio_auditor=audio_auditor,
            audio_capturer=audio_capturer,
        )
        self._worker = AutonomousWorker(
            gemini_pool=self.gemini_pool,
            auditor=self.auditor,
            config=config,
            capture_fn=self._capture_frame,
            input_arbiter=self._arbiter,
            input_engine=self._input_engine,
            uia_reader=self._uia_reader,
            expert_registry=self._expert_registry,
            request_safety_approval=self._await_safety_approval,
            request_replan=self._handle_replan_trigger,
            is_paused_fn=self._is_paused,
            is_aborted_fn=self._is_aborted,
        )

        # Runtime flags & concurrency coordination
        self._state: str = "idle"
        self._state_detail: str = "Ready"
        self._paused: bool = False
        self._aborted: bool = False
        self._replan_lock = asyncio.Lock()
        self._active_run_task: asyncio.Task[Any] | None = None
        self._worker_tasks: dict[str, asyncio.Task[Any]] = {}
        self._pending_safety: dict[str, asyncio.Future[tuple[bool, str | None]]] = {}
        self._active_experts: list[ExpertPackInfo] = []
        self._initial_frame: ScreenFrame | None = None

        # Pre-populate docked cursor slots on Blackboard for immediate UI display
        self.scaler.ensure_dock_slots(
            self.blackboard, self._dock_anchor_fn, include_auditor=True, emit_event=False
        )

    # -- Status & Properties -----------------------------------------------

    @property
    def state(self) -> str:
        return self._state

    @property
    def is_running(self) -> bool:
        return self._state in ("planning", "running", "paused")

    def _is_paused(self) -> bool:
        return self._paused

    def _is_aborted(self) -> bool:
        return self._aborted

    def set_dock_anchor_fn(self, fn: DockAnchorFn | None) -> None:
        self._dock_anchor_fn = fn

    def _set_status(self, state: str, detail: str = "") -> None:
        self._state = state
        self._state_detail = detail
        self.blackboard.emit(
            SwarmEvent(
                kind="status_change",
                payload={"state": state, "detail": detail},
            )
        )
        if self._safety_hooks is not None:
            set_active = getattr(self._safety_hooks, "set_agents_active", None)
            if callable(set_active):
                try:
                    set_active(state in ("planning", "running"))
                except Exception:
                    pass

    def _on_arbiter_cursor_pos(self, cursor_id: str, px: int, py: int) -> None:
        """Keep Blackboard cursor position synced with hardware InputArbiter interpolation."""
        if self._aborted or self._paused:
            return
        if cursor_id in self.blackboard.cursors:
            self.blackboard.update_cursor(
                cursor_id,
                x=float(px),
                y=float(py),
                target_x=float(px),
                target_y=float(py),
            )

    # -- Parallel Fast Frame Capture & Silent Expert Matching --------------

    async def _capture_frame(
        self,
        include_uia: bool = True,
        *,
        media_resolution: str | None = None,
    ) -> ScreenFrame:
        """Capture screen + UIA in parallel (`asyncio.gather`) for <30ms perception."""
        if self._capturer is not None:
            cap_fn = getattr(self._capturer, "capture", None)
            if callable(cap_fn):
                cap_sig = inspect.signature(cap_fn).parameters
                cap_kwargs: dict[str, Any] = {}
                if media_resolution is not None and "media_resolution" in cap_sig:
                    cap_kwargs["media_resolution"] = media_resolution

                # Parallel screen grab + COM-MTA UIA extraction when both are available
                uia_extract = getattr(self._uia_reader, "extract_foreground", None)
                monitor_rect = getattr(self._capturer, "_last_monitor_rect", None)
                if include_uia and callable(uia_extract) and isinstance(monitor_rect, tuple):
                    frame_coro = asyncio.to_thread(cap_fn, include_uia=False, **cap_kwargs)
                    uia_coro = asyncio.to_thread(uia_extract, monitor_rect)
                    frame_res, uia_res = await asyncio.gather(
                        frame_coro, uia_coro, return_exceptions=True
                    )
                    if isinstance(frame_res, ScreenFrame):
                        self.scaler.set_screen_size(frame_res.width, frame_res.height)
                        if isinstance(uia_res, tuple) and len(uia_res) == 3:
                            title, proc, elements = uia_res
                            # If password boxes were detected, run privacy-masked capture
                            pw_rects = getattr(self._uia_reader, "last_password_rects", None)
                            if pw_rects:
                                masked_frame: ScreenFrame = await asyncio.to_thread(
                                    cap_fn, include_uia=True, **cap_kwargs
                                )
                                self.scaler.set_screen_size(masked_frame.width, masked_frame.height)
                                return masked_frame
                            return frame_res.model_copy(
                                update={
                                    "active_window_title": title or frame_res.active_window_title,
                                    "active_process_name": proc or frame_res.active_process_name,
                                    "uia_elements": elements,
                                }
                            )
                        return frame_res

                frame: ScreenFrame = await asyncio.to_thread(
                    cap_fn,
                    include_uia=include_uia,
                    **cap_kwargs,
                )
                self.scaler.set_screen_size(frame.width, frame.height)
                return frame

        return ScreenFrame(
            width=1920,
            height=1080,
            active_window_title="Windows Desktop",
            active_process_name="explorer.exe",
        )

    def _match_experts(self, goal: str, frame: ScreenFrame) -> list[ExpertPackInfo]:
        """Silently match domain Expert Packs ONLY when relevant to the prompt or active app."""
        reg = self._expert_registry
        if reg is None:
            return []
        for fn_name in ("match_experts", "match"):
            fn = getattr(reg, fn_name, None)
            if callable(fn):
                try:
                    matched = fn(
                        goal,
                        process_name=frame.active_process_name,
                        window_title=frame.active_window_title,
                    )
                    if isinstance(matched, list):
                        return [m for m in matched if isinstance(m, ExpertPackInfo) and m.enabled]
                except Exception as exc:
                    logger.debug("Expert matching via %s failed: %s", fn_name, exc)
        return []

    def _collect_tools_catalog(self, experts: list[ExpertPackInfo]) -> dict[str, str]:
        return self._worker._collect_tools_catalog(experts)

    # -- Public Control Surface --------------------------------------------

    def update_config(self, config: AetherConfig) -> None:
        self._config = config
        self.gemini_pool.update_config(config)
        self.scaler.update_limits(
            max_cursors=config.max_cursors,
            min_idle_dock_ms=config.min_idle_dock_ms,
        )
        self.auditor.update_config(config)
        self._worker.update_config(config)
        self.scaler.ensure_dock_slots(
            self.blackboard, self._dock_anchor_fn, include_auditor=True, emit_event=True
        )

    def set_speed(
        self,
        effort: ModelEffort | None = None,
        pace: ActionPace | None = None,
    ) -> None:
        updates: dict[str, Any] = {}
        if effort is not None:
            updates["model_effort"] = effort
        if pace is not None:
            updates["action_pace"] = pace
        if updates:
            self.update_config(self._config.model_copy(update=updates))

    def _halt_hardware_and_workers(self) -> None:
        """Immediately abort InputArbiter, release modifiers, cancel workers, and dock all cursors."""
        abort_fn = getattr(self._arbiter, "abort_all", None)
        if callable(abort_fn):
            abort_fn()
        if self._input_engine is not None:
            rel_fn = getattr(self._input_engine, "release_all_modifiers", None)
            if callable(rel_fn):
                try:
                    rel_fn()
                except Exception:
                    pass

        self.auditor.cancel_background_audits()

        for task in list(self._worker_tasks.values()):
            if not task.done():
                task.cancel()
        self._worker_tasks.clear()

        # Transition every cursor to DOCKED instantaneously so overlay hides at 0ms
        self.scaler.dock_all(
            self.blackboard, immediate=True, dock_anchor_fn=self._dock_anchor_fn
        )

    def pause(self, reason: str = "user") -> None:
        """Immediately halt input, cancel active workers, and dock all cursors to give 100% mouse control."""
        if self._paused:
            return
        self._paused = True

        # Abort in-flight hardware gestures + cancel workers + immediately DOCK all cursors
        self._halt_hardware_and_workers()
        pause_fn = getattr(self._arbiter, "pause", None)
        if callable(pause_fn):
            pause_fn()

        # Re-queue interrupted RUNNING tasks to READY so resume() picks up cleanly
        self.blackboard.requeue_running_tasks()

        if self._state in ("planning", "running"):
            detail = "Paused — you took control" if reason == "user_takeover" else f"Paused ({reason})"
            self._set_status("paused", detail)
            self.blackboard.emit_log("Aether", detail, level="info")

    def resume(self) -> None:
        """Resume paused execution cleanly."""
        if not self._paused:
            return
        self._paused = False
        reset_fn = getattr(self._arbiter, "reset_abort", None)
        if callable(reset_fn):
            reset_fn()
        resume_fn = getattr(self._arbiter, "resume", None)
        if callable(resume_fn):
            resume_fn()
        if self._state == "paused":
            self._set_status("running", "Resumed")
            self.blackboard.emit_log("Aether", "Resumed.", level="info")

    def emergency_stop(self) -> None:
        """Immediate <10 ms kill switch (Double-Esc or Stop button)."""
        self._aborted = True
        self._paused = False
        self._set_status("stopping", "Stopped")

        # 1. Halt hardware arbiter, release modifiers, cancel workers, and dock all cursors immediately
        self._halt_hardware_and_workers()

        # 2. Deny any awaiting safety prompts so everything unblocks cleanly
        for _req_id, fut in list(self._pending_safety.items()):
            if not fut.done():
                fut.set_result((False, None))
        self._pending_safety.clear()

        # 3. Cancel active goal run loop
        try:
            current_task = asyncio.current_task()
        except RuntimeError:
            current_task = None
        if (
            self._active_run_task is not None
            and not self._active_run_task.done()
            and self._active_run_task is not current_task
        ):
            self._active_run_task.cancel()
        self._active_run_task = None

        self.blackboard.emit_log("Aether", "Stopped.", level="warn")
        self._set_status("idle", "Stopped")

    def resolve_safety_prompt(
        self,
        request_id: str,
        approved: bool,
        edited_text: str | None = None,
    ) -> None:
        """Resolve an awaiting destructive-action SafetyPromptRequest from the UI."""
        fut = self._pending_safety.pop(request_id, None)
        if fut is not None and not fut.done():
            fut.set_result((bool(approved), edited_text))

    async def _await_safety_approval(
        self,
        request: SafetyPromptRequest,
    ) -> tuple[bool, str | None]:
        loop = asyncio.get_running_loop()
        fut: asyncio.Future[tuple[bool, str | None]] = loop.create_future()
        self._pending_safety[request.request_id] = fut
        self.blackboard.emit(
            SwarmEvent(kind="safety_prompt", payload=request.model_dump())
        )
        self.blackboard.emit_log(
            "Safety",
            f"Approval required: {request.summary}",
            level="warn",
        )
        try:
            return await fut
        finally:
            self._pending_safety.pop(request.request_id, None)

    async def steer(self, new_instruction: str) -> None:
        """Inject live mid-run steering without resetting already completed work."""
        cleaned = (new_instruction or "").strip()
        if not cleaned:
            return
        self.blackboard.inject_user_steering(cleaned)
        if self._state in ("running", "paused") and self.gemini_pool.has_keys():
            await self._handle_replan_trigger(f"User live steering: {cleaned}", None)

    async def _handle_replan_trigger(
        self,
        reason: str,
        frame: ScreenFrame | None,
    ) -> None:
        """Serialize incremental replans so concurrent workers never race on GraphPatch."""
        if self._aborted or not self.gemini_pool.has_keys():
            return
        async with self._replan_lock:
            if self._aborted:
                return
            try:
                live_frame = (
                    frame
                    if frame is not None
                    else await self._capture_frame(include_uia=True, media_resolution="low")
                )
                self._active_experts = self._match_experts(self.blackboard.goal, live_frame)
                tools_catalog = self._collect_tools_catalog(self._active_experts)
                self.blackboard.emit_log("Planner", f"Adapting: {reason}", level="info")
                patch = await self.planner.replan(
                    blackboard=self.blackboard,
                    trigger_reason=reason,
                    frame=live_frame,
                    experts=self._active_experts,
                    available_tools=tools_catalog,
                    effort=self._config.model_effort,
                )
                self.blackboard.apply_patch(patch)
            except Exception as exc:
                logger.warning("Replan failed (%s): %s", type(exc).__name__, exc)
                self.blackboard.emit_log(
                    "Planner", f"Replan skipped: {exc}", level="warn"
                )

    async def test_api_key(self, api_key: str, model: str | None = None) -> dict[str, Any]:
        """Validate an `AQ.*` or `AIza*` key across developer & vertex_express modes."""
        return await self.gemini_pool.test_key(api_key, model=model)

    def get_state_snapshot(self) -> dict[str, Any]:
        return {
            "state": self._state,
            "detail": self._state_detail,
            "paused": self._paused,
            "aborted": self._aborted,
            "blackboard": self.blackboard.snapshot_dict(),
            "quota": self.gemini_pool.get_quota_summary(),
            "config": self._config.redacted_summary(),
        }

    # -- Main Autonomous Goal Loop -----------------------------------------

    async def start_goal(self, prompt: str) -> None:
        """Fast-path plan & autonomously execute ANY desktop goal with elastic 1->N->1 cursors."""
        goal = (prompt or "").strip()
        if not goal:
            return

        # Reset flags & state cleanly
        self._aborted = False
        self._paused = False
        self._initial_frame = None
        reset_fn = getattr(self._arbiter, "reset_abort", None)
        if callable(reset_fn):
            reset_fn()
        resume_fn = getattr(self._arbiter, "resume", None)
        if callable(resume_fn):
            resume_fn()
        self.auditor.reset()
        self.blackboard.reset(goal)
        self.scaler.ensure_dock_slots(
            self.blackboard, self._dock_anchor_fn, include_auditor=True, emit_event=True
        )

        if not self.gemini_pool.has_keys():
            msg = (
                "Add a free Google AI Studio API key (AQ.* or AIza*) to start executing tasks."
            )
            self._set_status("error", "API key required")
            self.blackboard.emit(
                SwarmEvent(kind="error", payload={"message": msg, "recoverable": True})
            )
            self.blackboard.emit(
                SwarmEvent(kind="finished", payload={"goal": goal, "success": False, "summary": msg})
            )
            return

        self._active_run_task = asyncio.current_task()
        # Fast-path solo start: emit planning status immediately before capture/LLM
        self._set_status("planning", f"Planning: {goal[:48]}")

        watcher_task: asyncio.Task[Any] | None = None
        try:
            # 1. Parallel screen + UIA capture (<30ms) & silent Expert Pack matching
            initial_frame = await self._capture_frame(include_uia=True, media_resolution="low")
            self._initial_frame = initial_frame
            self._active_experts = self._match_experts(goal, initial_frame)
            if self._active_experts:
                logger.debug(
                    "Silently activated expert packs: %s",
                    ", ".join(e.id for e in self._active_experts),
                )
            tools_catalog = self._collect_tools_catalog(self._active_experts)

            # 2. Ultra-fast compact plan generation (<500ms target)
            plan = await self.planner.create_plan(
                goal=goal,
                frame=initial_frame,
                experts=self._active_experts,
                available_tools=tools_catalog,
                max_cursors=self._config.max_cursors,
                effort=self._config.model_effort,
            )
            if self._aborted:
                return

            self.blackboard.set_plan(plan)
            self._set_status("running", plan.summary or f"Executing {len(plan.tasks)} task(s)")

            # 3. Start background 0-token Auditor watcher
            watcher_task = asyncio.create_task(
                self.auditor.watch_loop(
                    blackboard=self.blackboard,
                    capture_fn=lambda: self._capture_frame(False, media_resolution="low"),
                    on_escalation=self._handle_replan_trigger,
                    is_paused_fn=self._is_paused,
                    is_aborted_fn=self._is_aborted,
                    dock_anchor_fn=self._dock_anchor_fn,
                ),
                name="aether-auditor-watcher",
            )

            # 4. Snappy elastic 1 -> N -> 1 dispatch loop
            await self._dispatch_loop()

            if self._aborted:
                return

            success = self.blackboard.all_succeeded()
            done_cnt = sum(1 for t in self.blackboard.tasks.values() if t.status == TaskStatus.DONE)
            total_cnt = len(self.blackboard.tasks)
            summary = f"Completed {done_cnt}/{total_cnt} task(s)."
            self.blackboard.emit_log("Aether", summary, level="info" if success else "warn")
            self.blackboard.emit(
                SwarmEvent(
                    kind="finished",
                    payload={"goal": goal, "success": success, "summary": summary},
                )
            )
        except asyncio.CancelledError:
            return
        except (NoApiKeysConfiguredError, AllKeysExhaustedError, GeminiPoolError) as exc:
            self._set_status("error", str(exc))
            self.blackboard.emit(
                SwarmEvent(kind="error", payload={"message": str(exc), "recoverable": True})
            )
            self.blackboard.emit(
                SwarmEvent(kind="finished", payload={"goal": goal, "success": False, "summary": str(exc)})
            )
        except Exception as exc:
            logger.exception("Unhandled SwarmOrchestrator error")
            self._set_status("error", f"{type(exc).__name__}: {exc}")
            self.blackboard.emit(
                SwarmEvent(
                    kind="error",
                    payload={"message": f"{type(exc).__name__}: {exc}", "recoverable": False},
                )
            )
            self.blackboard.emit(
                SwarmEvent(
                    kind="finished",
                    payload={"goal": goal, "success": False, "summary": str(exc)},
                )
            )
        finally:
            if watcher_task is not None and not watcher_task.done():
                watcher_task.cancel()
                try:
                    await watcher_task
                except asyncio.CancelledError:
                    pass
            self.auditor.cancel_background_audits()

            for wtask in list(self._worker_tasks.values()):
                if not wtask.done():
                    wtask.cancel()
            self._worker_tasks.clear()

            # Snappy 180ms glide back into the right-side dock, then guarantee DOCKED state
            if not self._aborted:
                self.scaler.dock_all(
                    self.blackboard, immediate=False, dock_anchor_fn=self._dock_anchor_fn
                )
                await asyncio.sleep(self.scaler.return_glide_ms / 1000.0 + 0.02)
                self.scaler.dock_all(
                    self.blackboard, immediate=True, dock_anchor_fn=self._dock_anchor_fn
                )
                self._set_status("idle", "Ready")
            self._active_run_task = None

    async def _dispatch_loop(self) -> None:
        """Continuously burst/shrink worker coroutines at 30ms cadence per ElasticCursorScaler."""
        while not self._aborted:
            for cid, wtask in list(self._worker_tasks.items()):
                if wtask.done():
                    self._worker_tasks.pop(cid, None)
                    try:
                        wtask.result()
                    except asyncio.CancelledError:
                        pass
                    except Exception as exc:
                        logger.debug("Worker %s exited with error: %s", cid, exc)

            if self.blackboard.has_steering() and not self._paused:
                steers = self.blackboard.drain_steering()
                if steers:
                    await self._handle_replan_trigger(
                        "User live steering: " + " | ".join(steers), None
                    )

            desired = self.scaler.desired_active_cursors(
                self.blackboard, max_cursors=self._config.max_cursors
            )

            if not self._paused:
                while len(self._worker_tasks) < desired:
                    ready = self.blackboard.ready_tasks()
                    if not ready:
                        break
                    task = ready[0]
                    cursor = self.scaler.allocate_cursor_for_task(
                        task, self.blackboard, dock_anchor_fn=self._dock_anchor_fn
                    )
                    if cursor is None:
                        break
                    claimed = self.blackboard.claim_task(task.id, cursor.id)
                    if claimed is None:
                        self.scaler.mark_cursor_idle(cursor.id, self.blackboard)
                        break

                    seed_frame = self._initial_frame
                    self._initial_frame = None
                    self._worker_tasks[cursor.id] = asyncio.create_task(
                        self._run_worker_coroutine(cursor, claimed, initial_frame=seed_frame),
                        name=f"aether-worker-{cursor.id}-{claimed.id}",
                    )

            self.scaler.tick_lifecycle(self.blackboard, dock_anchor_fn=self._dock_anchor_fn)

            if self.blackboard.is_finished() and not self._worker_tasks:
                break

            await asyncio.sleep(0.03)

    async def _run_worker_coroutine(
        self,
        cursor: CursorSnapshot,
        task: SubTask,
        *,
        initial_frame: ScreenFrame | None = None,
    ) -> None:
        """Execute one claimed SubTask on one cursor and update Blackboard/Scaler."""
        try:
            ok, summary = await self._worker.run_task(
                task=task,
                cursor=cursor,
                blackboard=self.blackboard,
                experts=self._active_experts,
                initial_frame=initial_frame,
            )
            if self._aborted or self._paused:
                return
            if ok:
                self.blackboard.complete_task(task.id, summary)
            else:
                requeued = self.blackboard.fail_task(task.id, summary)
                if not requeued and not self._aborted:
                    await self._handle_replan_trigger(
                        f"Task '{task.title}' exhausted retries: {summary}", None
                    )
        except asyncio.CancelledError:
            return
        except Exception as exc:
            logger.warning("Worker %s crashed on %s: %s", cursor.id, task.id, exc)
            if not self._aborted and not self._paused:
                self.blackboard.fail_task(task.id, f"{type(exc).__name__}: {exc}")
        finally:
            if not self._aborted and not self._paused:
                self.scaler.mark_cursor_idle(cursor.id, self.blackboard)

    # -- Teardown ----------------------------------------------------------

    async def shutdown(self) -> None:
        """Cleanly abort active tasks and release platform/API resources."""
        self.emergency_stop()
        await self.gemini_pool.close()
        for resource in (self._capturer, self._uia_reader):
            close_fn = getattr(resource, "close", None)
            if callable(close_fn):
                try:
                    close_fn()
                except Exception:
                    pass


__all__ = [
    "AsyncInputArbiter",
    "SwarmOrchestrator",
]
