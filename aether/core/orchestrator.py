"""Central SwarmOrchestrator coordinating Aether's elastic multi-cursor engine.

Coordinates:
- `GeminiKeyPool` (multi-project key rotation, 429 backoff, model waterfalls)
- `Blackboard` (live DAG, shared context, cursor snapshots, event fan-out)
- `ElasticCursorScaler` (`1 -> N -> 1` dynamic cursor bursts & right-side dock return)
- `GoalPlanner` (zero-fixed-rule planning + live `GraphPatch` mutation)
- `AutonomousWorker` pool (async worker coroutines per active cursor)
- `ContinuousAuditor` (inline safety/post-checks + background stall/modal watch loop)
- Platform backends (`ScreenCapturer`, `UIAutomationReader`, `InputArbiter`,
  `SafetyHookManager`, `AudioLoopbackCapturer`) — auto-discovered or injected
- `ExpertRegistry` — auto-discovered or injected

Includes `run_choreography_demo()` — a built-in zero-API-key live visual demo
showcasing 1 cursor launching from the right-side liquid dock to open FL Studio,
bursting to 5 synchronized colored cursors + Auditor working in harmony, and
gliding smoothly back into the right-side liquid dock!
"""

from __future__ import annotations

import asyncio
import inspect
import logging
import math
import time
from collections.abc import Callable
from contextlib import asynccontextmanager
from typing import Any

from aether.config import AetherConfig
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
    CURSOR_PALETTE,
    ActionPace,
    AnnotationMark,
    CursorRole,
    CursorSnapshot,
    CursorState,
    ExecutionChannel,
    ExpertPackInfo,
    ModelEffort,
    SafetyPromptRequest,
    ScreenFrame,
    SubTask,
    SwarmEvent,
    TaskPlan,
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
# Safe Platform & Expert Auto-Discovery Helpers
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
    for mod_path in ("aether.experts.loader", "aether.experts.registry"):
        try:
            mod = __import__(mod_path, fromlist=["ExpertRegistry"])
            cls = getattr(mod, "ExpertRegistry", None)
            if cls is not None:
                sig = inspect.signature(cls.__init__)
                if "disabled_ids" in sig.parameters:
                    reg = cls(disabled_ids=disabled_ids)
                else:
                    reg = cls()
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
    """Elastic `1 -> N -> 1` multi-cursor autonomous desktop engine."""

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
        # Notify hardware safety hooks whether agents are actively controlling desktop
        if self._safety_hooks is not None:
            set_active = getattr(self._safety_hooks, "set_agents_active", None)
            if callable(set_active):
                try:
                    set_active(state in ("planning", "running"))
                except Exception:
                    pass

    def _on_arbiter_cursor_pos(self, cursor_id: str, px: int, py: int) -> None:
        """Keep Blackboard cursor position synced with hardware InputArbiter interpolation."""
        if cursor_id in self.blackboard.cursors:
            self.blackboard.update_cursor(
                cursor_id,
                x=float(px),
                y=float(py),
                target_x=float(px),
                target_y=float(py),
            )

    # -- Frame Capture & Expert Matching -----------------------------------

    async def _capture_frame(self, include_uia: bool = True) -> ScreenFrame:
        if self._capturer is not None:
            cap_fn = getattr(self._capturer, "capture", None)
            if callable(cap_fn):
                frame: ScreenFrame = await asyncio.to_thread(
                    cap_fn,
                    include_uia=include_uia,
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
            self.blackboard.emit_log(
                "Aether",
                f"Speed updated -> Effort: {self._config.model_effort.value}, "
                f"Pace: {self._config.action_pace.value}",
            )

    def pause(self, reason: str = "user") -> None:
        if self._paused:
            return
        self._paused = True
        pause_fn = getattr(self._arbiter, "pause", None)
        if callable(pause_fn):
            pause_fn()
        if self._state in ("planning", "running"):
            detail = "Paused — you took control" if reason == "user_takeover" else f"Paused ({reason})"
            self._set_status("paused", detail)
            self.blackboard.emit_log("Aether", detail, level="info")

    def resume(self) -> None:
        if not self._paused:
            return
        self._paused = False
        resume_fn = getattr(self._arbiter, "resume", None)
        if callable(resume_fn):
            resume_fn()
        if self._state == "paused":
            self._set_status("running", "Resumed")
            self.blackboard.emit_log("Aether", "Resumed execution.", level="info")

    def emergency_stop(self) -> None:
        """Immediate <10 ms kill switch (Double-Esc or Stop button)."""
        self._aborted = True
        self._paused = False
        self._set_status("stopping", "Emergency stop triggered")

        # 1. Halt hardware arbiter & release any held keys/mouse buttons immediately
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

        # 2. Deny any awaiting safety prompts so workers unblock immediately
        for req_id, fut in list(self._pending_safety.items()):
            if not fut.done():
                fut.set_result((False, None))
        self._pending_safety.clear()

        # 3. Cancel active worker coroutines & run loop
        for task in list(self._worker_tasks.values()):
            if not task.done():
                task.cancel()
        self._worker_tasks.clear()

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

        # 4. Dock all cursors immediately
        self.scaler.dock_all(
            self.blackboard, immediate=True, dock_anchor_fn=self._dock_anchor_fn
        )
        self.blackboard.emit_log("Safety", "Emergency stop completed.", level="warn")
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
                live_frame = frame if frame is not None else await self._capture_frame(True)
                self._active_experts = self._match_experts(self.blackboard.goal, live_frame)
                tools_catalog = self._collect_tools_catalog(self._active_experts)
                self.blackboard.emit_log("Planner", f"Adapting plan: {reason}", level="info")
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
                    "Planner", f"Could not replan cleanly: {exc}", level="warn"
                )

    async def test_api_key(self, api_key: str, model: str | None = None) -> dict[str, Any]:
        """Convenience pass-through for Settings UI 'Test Key' button."""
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
        """Plan and autonomously execute ANY user goal with elastic 1->N->1 cursors."""
        goal = (prompt or "").strip()
        if not goal:
            return

        # Reset flags & state cleanly
        self._aborted = False
        self._paused = False
        reset_fn = getattr(self._arbiter, "reset_abort", None)
        if callable(reset_fn):
            reset_fn()
        self.auditor.reset()
        self.blackboard.reset(goal)
        self.scaler.ensure_dock_slots(
            self.blackboard, self._dock_anchor_fn, include_auditor=True, emit_event=True
        )

        if not self.gemini_pool.has_keys():
            msg = (
                "No Google AI Studio API keys configured yet. Open Settings -> Gemini Keys "
                "to add 1-5 free API keys (or try the Demo Preview button!)."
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
        self._set_status("planning", f"Analyzing desktop for: {goal[:48]}")
        self.blackboard.emit_log("Planner", f"Goal received: {goal}", level="info")

        watcher_task: asyncio.Task[Any] | None = None
        try:
            # 1. Capture initial desktop state & soft-match Expert Packs
            initial_frame = await self._capture_frame(include_uia=True)
            self._active_experts = self._match_experts(goal, initial_frame)
            if self._active_experts:
                names = ", ".join(e.name for e in self._active_experts)
                self.blackboard.emit_log("Experts", f"Active guidance: {names}", level="info")
            tools_catalog = self._collect_tools_catalog(self._active_experts)

            # 2. Generate dynamic elastic TaskPlan via Gemini Planner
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
                    capture_fn=lambda: self._capture_frame(False),
                    on_escalation=self._handle_replan_trigger,
                    is_paused_fn=self._is_paused,
                    is_aborted_fn=self._is_aborted,
                    dock_anchor_fn=self._dock_anchor_fn,
                ),
                name="aether-auditor-watcher",
            )

            # 4. Elastic 1 -> N -> 1 dispatch loop
            await self._dispatch_loop()

            if self._aborted:
                return

            success = self.blackboard.all_succeeded()
            done_cnt = sum(1 for t in self.blackboard.tasks.values() if t.status == TaskStatus.DONE)
            total_cnt = len(self.blackboard.tasks)
            summary = f"Completed {done_cnt}/{total_cnt} task(s) for: {goal}"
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
            # Cancel any lingering worker tasks
            for wtask in list(self._worker_tasks.values()):
                if not wtask.done():
                    wtask.cancel()
            self._worker_tasks.clear()

            # Smoothly glide all cursors back into the right-side liquid dock
            if not self._aborted:
                self.scaler.dock_all(
                    self.blackboard, immediate=False, dock_anchor_fn=self._dock_anchor_fn
                )
                await asyncio.sleep(self.scaler.return_glide_ms / 1000.0 + 0.05)
                self.scaler.tick_lifecycle(self.blackboard, dock_anchor_fn=self._dock_anchor_fn)
                self._set_status("idle", "Ready")
            self._active_run_task = None

    async def _dispatch_loop(self) -> None:
        """Continuously burst/shrink worker coroutines according to ElasticCursorScaler."""
        while not self._aborted:
            # Prune finished worker coroutines
            for cid, wtask in list(self._worker_tasks.items()):
                if wtask.done():
                    self._worker_tasks.pop(cid, None)
                    try:
                        wtask.result()
                    except asyncio.CancelledError:
                        pass
                    except Exception as exc:
                        logger.debug("Worker %s exited with error: %s", cid, exc)

            # Process queued steering if any arrived while unlocked
            if self.blackboard.has_steering() and not self._paused:
                steers = self.blackboard.drain_steering()
                if steers:
                    await self._handle_replan_trigger(
                        "User live steering: " + " | ".join(steers), None
                    )

            # Compute desired active cursors (1 -> N -> 1)
            desired = self.scaler.desired_active_cursors(
                self.blackboard, max_cursors=self._config.max_cursors
            )

            # Launch new workers up to `desired`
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
                    self._worker_tasks[cursor.id] = asyncio.create_task(
                        self._run_worker_coroutine(cursor, claimed),
                        name=f"aether-worker-{cursor.id}-{claimed.id}",
                    )

            # Advance idle -> returning -> docked transitions smoothly
            self.scaler.tick_lifecycle(self.blackboard, dock_anchor_fn=self._dock_anchor_fn)

            # Exit once DAG is terminal and all worker tasks have wound down
            if self.blackboard.is_finished() and not self._worker_tasks:
                break

            await asyncio.sleep(0.12)

    async def _run_worker_coroutine(
        self,
        cursor: CursorSnapshot,
        task: SubTask,
    ) -> None:
        """Execute one claimed SubTask on one cursor and update Blackboard/Scaler."""
        try:
            ok, summary = await self._worker.run_task(
                task=task,
                cursor=cursor,
                blackboard=self.blackboard,
                experts=self._active_experts,
            )
            if self._aborted:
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
            if not self._aborted:
                self.blackboard.fail_task(task.id, f"{type(exc).__name__}: {exc}")
        finally:
            if not self._aborted:
                self.scaler.mark_cursor_idle(cursor.id, self.blackboard)

    # -- Built-In Zero-API-Key Visual Choreography Demo --------------------

    async def run_choreography_demo(
        self,
        screen_width: int = 1920,
        screen_height: int = 1080,
    ) -> None:
        """Zero-API-key live visual showcase of Aether's 1 -> 5 -> 1 cursor choreography.

        Phase 1: 1 solo Ice-Cyan `Navigator` cursor launches from the right-side
        liquid dock, glides to the taskbar/Start area, clicks with ripple, and
        simulates launching FL Studio.
        Phase 2: Elastic burst — 5 synchronized distinct-colored cursors
        (`Drums`, `Melody`, `808 Bass`, `Chords`, `Mixer`) fly out of the dock in
        harmony with live DAG progress & click ripples while the `Auditor` cursor
        launches to verify mix balance & emit a Coach annotation.
        Phase 3: Finished cursors smoothly transition `WAITING -> RETURNING -> DOCKED`,
        gliding gracefully one by one back into the right-side liquid dock!
        """
        self._aborted = False
        self._paused = False
        self._active_run_task = asyncio.current_task()
        self.scaler.set_screen_size(screen_width, screen_height)

        demo_goal = "Demo: Make a dark 140 BPM trap beat in FL Studio"
        self.blackboard.reset(demo_goal)
        self.scaler.ensure_dock_slots(
            self.blackboard, self._dock_anchor_fn, include_auditor=True, emit_event=True
        )

        demo_plan = TaskPlan(
            goal=demo_goal,
            summary="Elastic 1 -> 5 -> 1 choreography preview (zero API keys required)",
            recommended_cursors=min(5, self._config.max_cursors),
            shared_context={"bpm": 140, "key": "F minor", "style": "dark trap"},
            tasks=[
                SubTask(
                    id="demo_launch",
                    title="Launch FL Studio from Desktop",
                    description="Press Win, search FL Studio, open workspace",
                    role_hint=CursorRole.NAVIGATOR,
                    channel=ExecutionChannel.GUI_ARBITER,
                    dependencies=[],
                    priority=10,
                ),
                SubTask(
                    id="demo_drums",
                    title="Program 140 BPM trap drums & hi-hat rolls",
                    role_hint=CursorRole.SPECIALIST,
                    channel=ExecutionChannel.FL_MIDI,
                    dependencies=["demo_launch"],
                    priority=8,
                ),
                SubTask(
                    id="demo_melody",
                    title="Compose dark F-minor piano melody",
                    role_hint=CursorRole.SPECIALIST,
                    channel=ExecutionChannel.FL_PIANOROLL,
                    dependencies=["demo_launch"],
                    priority=8,
                ),
                SubTask(
                    id="demo_808",
                    title="Write tuned 808 bassline & glides",
                    role_hint=CursorRole.SPECIALIST,
                    channel=ExecutionChannel.FL_PIANOROLL,
                    dependencies=["demo_launch"],
                    priority=7,
                ),
                SubTask(
                    id="demo_chords",
                    title="Layer atmospheric minor pad chords",
                    role_hint=CursorRole.WORKER,
                    channel=ExecutionChannel.FL_PIANOROLL,
                    dependencies=["demo_launch"],
                    priority=6,
                ),
                SubTask(
                    id="demo_mixer",
                    title="Gain-stage mixer & carve low-end mud",
                    role_hint=CursorRole.WORKER,
                    channel=ExecutionChannel.FL_MIDI,
                    dependencies=["demo_launch"],
                    priority=5,
                ),
            ],
        )

        async def _demo_sleep(seconds: float) -> bool:
            """Pause-aware, abort-aware sleep scaled gently by ActionPace."""
            mult = {
                ActionPace.DELIBERATE: 1.35,
                ActionPace.SMOOTH: 1.0,
                ActionPace.TURBO: 0.45,
            }.get(self._config.action_pace, 1.0)
            end = time.monotonic() + seconds * mult
            while time.monotonic() < end:
                if self._aborted:
                    return False
                while self._paused and not self._aborted:
                    await asyncio.sleep(0.05)
                await asyncio.sleep(0.03)
            return not self._aborted

        try:
            self.blackboard.set_plan(demo_plan)
            self._set_status("running", "Demo Phase 1 · Solo Navigator launching FL Studio")
            self.blackboard.emit_log("Demo", "Phase 1: Launching 1 solo Navigator cursor from right dock.")

            # --- Phase 1: Solo Navigator (N = 1) ---
            t_launch = self.blackboard.claim_task("demo_launch", "cursor-1")
            nav = self.scaler.allocate_cursor_for_task(
                t_launch or demo_plan.tasks[0],
                self.blackboard,
                dock_anchor_fn=self._dock_anchor_fn,
            )
            if nav is None:
                return

            w, h = float(screen_width), float(screen_height)
            start_btn = (w * 0.46, h * 0.94)
            search_box = (w * 0.48, h * 0.42)
            fl_center = (w * 0.50, h * 0.48)

            self.blackboard.update_cursor(
                nav.id,
                state=CursorState.MOVING,
                target_x=start_btn[0],
                target_y=start_btn[1],
                status_text="Opening Start Menu",
            )
            if not await _demo_sleep(0.75):
                return

            self.blackboard.update_cursor(
                nav.id,
                state=CursorState.ACTING,
                x=start_btn[0],
                y=start_btn[1],
                is_clicking=True,
                ripple_ts=time.time(),
                status_text="Click Start",
            )
            self.blackboard.emit(
                SwarmEvent(
                    kind="annotation",
                    payload=AnnotationMark(
                        kind="ring",
                        x=start_btn[0] - 24,
                        y=start_btn[1] - 24,
                        w=48.0,
                        h=48.0,
                        text="Solo launch (1 cursor)",
                        color_hex=CURSOR_PALETTE[0],
                        ttl_ms=2200,
                    ).model_dump(),
                )
            )
            if not await _demo_sleep(0.35):
                return

            self.blackboard.update_cursor(
                nav.id,
                state=CursorState.MOVING,
                x=search_box[0],
                y=search_box[1],
                target_x=search_box[0],
                target_y=search_box[1],
                is_clicking=False,
                status_text="Launching FL Studio...",
            )
            if not await _demo_sleep(0.75):
                return

            self.blackboard.update_cursor(
                nav.id,
                state=CursorState.ACTING,
                x=fl_center[0],
                y=fl_center[1],
                target_x=fl_center[0],
                target_y=fl_center[1],
                is_clicking=True,
                ripple_ts=time.time(),
                status_text="FL Studio ready (140 BPM)",
            )
            if not await _demo_sleep(0.45):
                return

            self.blackboard.complete_task("demo_launch", "FL Studio opened & focused")
            self.scaler.mark_cursor_idle(nav.id, self.blackboard)

            # --- Phase 2: Elastic Burst (1 -> 5 Synchronized Cursors + Auditor) ---
            burst_count = min(5, self._config.max_cursors)
            self._set_status(
                "running", f"Demo Phase 2 · Elastic burst to {burst_count} cursors + Auditor"
            )
            self.blackboard.emit_log(
                "Demo",
                f"Phase 2: Bursting to {burst_count} parallel cursors across FL Studio!",
            )

            parallel_specs = [
                ("demo_drums", "Drums", (w * 0.24, h * 0.30), "Writing trap hi-hats"),
                ("demo_melody", "Melody", (w * 0.52, h * 0.32), "Composing F-minor lead"),
                ("demo_808", "808 Bass", (w * 0.28, h * 0.64), "Tuning 808 glides"),
                ("demo_chords", "Chords", (w * 0.66, h * 0.56), "Layering dark pads"),
                ("demo_mixer", "Mixer", (w * 0.78, h * 0.34), "Gain-staging master"),
            ][:burst_count]

            active_demo_cursors: list[tuple[str, str, tuple[float, float], str]] = []
            for task_id, label, anchor_xy, verb in parallel_specs:
                subtask = self.blackboard.tasks.get(task_id)
                if subtask is None:
                    continue
                cur = self.scaler.allocate_cursor_for_task(
                    subtask, self.blackboard, dock_anchor_fn=self._dock_anchor_fn
                )
                if cur is None:
                    continue
                self.blackboard.claim_task(task_id, cur.id)
                self.blackboard.update_cursor(
                    cur.id,
                    name=label,
                    state=CursorState.MOVING,
                    target_x=anchor_xy[0],
                    target_y=anchor_xy[1],
                    status_text=verb,
                )
                active_demo_cursors.append((cur.id, task_id, anchor_xy, verb))
                if not await _demo_sleep(0.14):
                    return

            # Choreograph smooth harmonious figure-8 / workstation pulses across 8 beats
            for step in range(8):
                angle = step * (math.pi / 4.0)
                for idx, (cid, _tid, (bx, by), verb) in enumerate(active_demo_cursors):
                    dx = math.cos(angle + idx * 1.1) * (w * 0.045)
                    dy = math.sin(angle * 1.3 + idx * 0.9) * (h * 0.035)
                    tx, ty = bx + dx, by + dy
                    clicking = (step + idx) % 3 == 0
                    self.blackboard.update_cursor(
                        cid,
                        emit_event=False,
                        state=CursorState.ACTING if clicking else CursorState.MOVING,
                        x=tx,
                        y=ty,
                        target_x=tx,
                        target_y=ty,
                        status_text=verb,
                        is_clicking=clicking,
                        ripple_ts=time.time() if clicking else 0.0,
                    )
                self.blackboard.emit_cursors()

                # Mid-burst: Auditor glides out to inspect mix headroom!
                if step == 3:
                    audit_xy = (w * 0.76, h * 0.24)
                    self.scaler.activate_auditor(
                        self.blackboard,
                        status_text="DSP Audit · -1.2 dBFS · No mud",
                        target_xy=audit_xy,
                        dock_anchor_fn=self._dock_anchor_fn,
                    )
                    self.blackboard.emit(
                        SwarmEvent(
                            kind="annotation",
                            payload=AnnotationMark(
                                kind="callout",
                                x=audit_xy[0] - 80,
                                y=audit_xy[1] - 32,
                                w=180.0,
                                h=42.0,
                                text="Auditor: Mix clean (-1.2 dBFS)",
                                color_hex="#2DD4BF",
                                ttl_ms=2400,
                            ).model_dump(),
                        )
                    )
                    self.blackboard.emit_log(
                        "Auditor", "Audio DSP passed: -1.2 dBFS peak, clean kick/808 pocket."
                    )

                if not await _demo_sleep(0.32):
                    return

            # --- Phase 3: Staggered Completion & Smooth Return to Right Dock ---
            self._set_status("running", "Demo Phase 3 · Gliding cursors back into right dock")
            self.scaler.retire_auditor(self.blackboard, dock_anchor_fn=self._dock_anchor_fn)

            for cid, tid, _anchor, _verb in active_demo_cursors:
                self.blackboard.complete_task(tid, "Done")
                cur = self.blackboard.cursors.get(cid)
                if cur is not None:
                    ax, ay = self.scaler._anchor(cur.dock_slot, self._dock_anchor_fn)
                    self.blackboard.update_cursor(
                        cid,
                        state=CursorState.RETURNING,
                        target_x=ax,
                        target_y=ay,
                        active_task_id=None,
                        status_text="Returning to dock",
                        is_clicking=False,
                    )
                if not await _demo_sleep(0.28):
                    return

            # Cancel any un-run demo tasks if max_cursors < 5
            for t in self.blackboard.tasks.values():
                if t.status not in (TaskStatus.DONE, TaskStatus.CANCELLED):
                    self.blackboard.complete_task(t.id, "Completed")

            if not await _demo_sleep(0.55):
                return

            self.scaler.dock_all(
                self.blackboard, immediate=True, dock_anchor_fn=self._dock_anchor_fn
            )
            self.blackboard.emit_log("Demo", "Choreography demo complete — all cursors docked.")
            self.blackboard.emit(
                SwarmEvent(
                    kind="finished",
                    payload={
                        "goal": demo_goal,
                        "success": True,
                        "summary": "Elastic 1 -> 5 -> 1 choreography demo completed.",
                    },
                )
            )
            self._set_status("idle", "Ready")
        except asyncio.CancelledError:
            return
        finally:
            self._active_run_task = None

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
