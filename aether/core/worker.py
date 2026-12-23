"""Autonomous hybrid 3-tier OODA Worker driving a single Aether cursor.

Execution cascade (0-token-first):
- Tier 1: Direct Expert Tools (`fl_midi`, `fl_pianoroll`, `beat_engine`, `shell_fs`,
  `browser_cdp`, `audio_loopback`) with zero mouse contention.
- Tier 2: Compact Windows UIA accessibility list + matched Expert Pack keyboard
  shortcuts (exact coordinates & minimal tokens).
- Tier 3: Visual `0-999` normalized coordinate grounding on `ScreenFrame` JPEG
  returning an `ActionBatch` of batched micro-actions.

Safety & UX invariants:
- Every mutating action passes through `ContinuousAuditor.check_pre_action`;
  `DESTRUCTIVE` / flagged actions pause and await explicit user approval via
  `SafetyPromptRequest`.
- Smoothly updates the cursor's `CursorSnapshot` (`x`, `y`, `target_x`, `target_y`,
  `state`, `status_text`, `is_clicking`, `ripple_ts`) on the Blackboard for 60fps UI.
- Respects `ActionPace`, `pause`, and `emergency_stop` instantaneously.
"""

from __future__ import annotations

import asyncio
import inspect
import json
import logging
import time
from collections.abc import Awaitable, Callable
from contextlib import asynccontextmanager
from typing import Any

from aether.config import AetherConfig
from aether.core.auditor import ContinuousAuditor
from aether.core.blackboard import Blackboard
from aether.core.gemini_pool import GeminiKeyPool
from aether.models import (
    ActionBatch,
    ActionPace,
    AtomicAction,
    CursorSnapshot,
    CursorState,
    ExecutionChannel,
    ExpertPackInfo,
    ModelEffort,
    RiskLevel,
    SafetyPromptRequest,
    ScreenFrame,
    SubTask,
    SwarmEvent,
)

logger = logging.getLogger(__name__)

CaptureFrameFn = Callable[[bool], Awaitable[ScreenFrame]]
SafetyApprovalFn = Callable[[SafetyPromptRequest], Awaitable[tuple[bool, str | None]]]
ReplanRequestFn = Callable[[str, ScreenFrame | None], Awaitable[None]]

_WORKER_SYSTEM_PROMPT = """\
You are an Autonomous Desktop Worker Cursor inside Aether on Windows 11.
You operate on a live desktop using a 3-tier hybrid execution cascade:
- TIER 1 (Preferred, 0-token): Call an available direct tool via `action="tool_call"` with `tool_name` and `tool_args_json`.
- TIER 2 (Fast, exact): Use visible Windows UIA element coordinates `@(x,y)` and keyboard `hotkey`/`key_press`/`type_text`.
- TIER 3 (Visual grounding): Output exact `0..999` normalized integer grid coordinates (`x`, `y`, `end_x`, `end_y`) from the screenshot.

RULES:
1. Batch 1 to 4 clean sequential micro-actions per turn when safe (e.g., click search box -> type text -> press Enter).
2. Stop batching whenever the UI will open a new window/menu whose layout you need to see first.
3. Mark `risk_level="destructive"` for irreversible actions (deleting files, sending messages, purchases, overwriting unsaved work, system shutdown).
4. Emit `action="complete"` as the final action when the subtask objective is clearly achieved!
5. Emit `needs_replan=true` with `replan_reason` ONLY if blocked by an unexpected state/dialog you cannot resolve.
6. Optionally include an `annotation` (`box`/`ring`/`callout`) to highlight what you're acting on in Coach/Do mode.
7. Output STRICT JSON matching the ActionBatch schema (`tool_args_json` must be a valid JSON object string).
"""

_PACE_DELAY_S: dict[ActionPace, float] = {
    ActionPace.DELIBERATE: 0.42,
    ActionPace.SMOOTH: 0.14,
    ActionPace.TURBO: 0.03,
}


class AutonomousWorker:
    """Runs the hybrid OODA loop for a single cursor executing one SubTask."""

    def __init__(
        self,
        gemini_pool: GeminiKeyPool,
        auditor: ContinuousAuditor,
        config: AetherConfig,
        *,
        capture_fn: CaptureFrameFn,
        input_arbiter: Any | None = None,
        input_engine: Any | None = None,
        uia_reader: Any | None = None,
        expert_registry: Any | None = None,
        request_safety_approval: SafetyApprovalFn | None = None,
        request_replan: ReplanRequestFn | None = None,
        is_paused_fn: Callable[[], bool] = lambda: False,
        is_aborted_fn: Callable[[], bool] = lambda: False,
        max_steps_per_task: int = 12,
    ) -> None:
        self._pool = gemini_pool
        self._auditor = auditor
        self._config = config
        self._capture_fn = capture_fn
        self._arbiter = input_arbiter
        self._input_engine = input_engine
        self._uia_reader = uia_reader
        self._experts_registry = expert_registry
        self._request_safety_approval = request_safety_approval
        self._request_replan = request_replan
        self._is_paused_fn = is_paused_fn
        self._is_aborted_fn = is_aborted_fn
        self._max_steps = max(2, int(max_steps_per_task))

    def update_config(self, config: AetherConfig) -> None:
        self._config = config

    # -- Pause / Abort Gate ------------------------------------------------

    async def _wait_if_paused(self, cursor_id: str, blackboard: Blackboard) -> bool:
        """Yield while paused; return False immediately if emergency-aborted."""
        was_paused = False
        while self._is_paused_fn() and not self._is_aborted_fn():
            if not was_paused:
                was_paused = True
                blackboard.update_cursor(
                    cursor_id,
                    state=CursorState.PAUSED,
                    status_text="Paused",
                    is_clicking=False,
                )
            await asyncio.sleep(0.06)
        return not self._is_aborted_fn()

    # -- Expert Tool Discovery & Invocation (Duck-Typed for Registry) ------

    def _collect_tools_catalog(self, experts: list[ExpertPackInfo]) -> dict[str, str]:
        reg = self._experts_registry
        if reg is None:
            return {}

        # ARCHITECTURE.md style: registry.list_tools(expert_ids=...)
        list_tools = getattr(reg, "list_tools", None)
        if callable(list_tools):
            try:
                ids = [e.id for e in experts if e.enabled] or None
                catalog = list_tools(expert_ids=ids)
                if isinstance(catalog, dict):
                    return {str(k): str(v) for k, v in catalog.items()}
            except TypeError:
                try:
                    catalog = list_tools()
                    if isinstance(catalog, dict):
                        return {str(k): str(v) for k, v in catalog.items()}
                except Exception:
                    pass
            except Exception:
                pass

        # experts-pack brief style: registry.get_tools_for_expert(expert_id)
        get_for_expert = getattr(reg, "get_tools_for_expert", None)
        if callable(get_for_expert):
            combined: dict[str, str] = {}
            for pack in experts:
                if not pack.enabled:
                    continue
                try:
                    tools_map = get_for_expert(pack.id) or {}
                    for name, fn in tools_map.items():
                        doc = (inspect.getdoc(fn) or "Expert tool").splitlines()[0]
                        combined[str(name)] = doc
                except Exception:
                    continue
            return combined
        return {}

    async def _invoke_expert_tool(
        self,
        tool_name: str,
        tool_args: dict[str, Any],
        experts: list[ExpertPackInfo],
    ) -> dict[str, Any]:
        reg = self._experts_registry
        if reg is None:
            return {"ok": False, "error": f"No ExpertRegistry attached to run tool `{tool_name}`."}

        # Style 1: registry.execute_tool(tool_name, args)
        exec_fn = getattr(reg, "execute_tool", None)
        if callable(exec_fn):
            res = exec_fn(tool_name, tool_args)
            if inspect.isawaitable(res):
                res = await res
            return res if isinstance(res, dict) else {"ok": True, "result": res}

        # Style 2: registry.get_tool(tool_name)
        get_tool = getattr(reg, "get_tool", None)
        fn = get_tool(tool_name) if callable(get_tool) else None

        # Style 3: registry.get_tools_for_expert(expert_id)
        if fn is None:
            get_for_expert = getattr(reg, "get_tools_for_expert", None)
            if callable(get_for_expert):
                for pack in experts:
                    tools_map = get_for_expert(pack.id) or {}
                    if tool_name in tools_map:
                        fn = tools_map[tool_name]
                        break

        if not callable(fn):
            return {"ok": False, "error": f"Unknown expert tool `{tool_name}`."}

        try:
            res = fn(**tool_args)
            if inspect.isawaitable(res):
                res = await res
            return res if isinstance(res, dict) else {"ok": True, "result": res}
        except Exception as exc:
            return {"ok": False, "error": f"{type(exc).__name__}: {exc}"}

    # -- Input Arbiter Lease Helper (Duck-Typed) ---------------------------

    @asynccontextmanager
    async def _acquire_input_lease(self, cursor_id: str, priority: int = 0):
        arb = self._arbiter
        if arb is None:
            yield
            return
        lease_fn = getattr(arb, "lease", None)
        if callable(lease_fn):
            async with lease_fn(cursor_id):
                yield
            return
        acq_fn = getattr(arb, "acquire", None)
        if callable(acq_fn):
            ctx = acq_fn(cursor_id, priority=priority)
            if hasattr(ctx, "__aenter__"):
                async with ctx:
                    yield
                return
            if inspect.isawaitable(ctx):
                await ctx
                try:
                    yield
                finally:
                    rel = getattr(arb, "release", None)
                    if callable(rel):
                        rel(cursor_id)
                return
        yield

    # -- Single Action Execution -------------------------------------------

    async def _execute_gui_action(
        self,
        cursor_id: str,
        action: AtomicAction,
        frame: ScreenFrame,
        blackboard: Blackboard,
    ) -> bool:
        """Execute a hardware GUI action with smooth Blackboard cursor sync."""
        pace = self._config.action_pace

        # Update cursor snapshot target so 60fps overlay glides smoothly
        if action.x is not None and action.y is not None:
            px, py = frame.denormalize(action.x, action.y)
            blackboard.update_cursor(
                cursor_id,
                state=CursorState.MOVING,
                target_x=float(px),
                target_y=float(py),
                status_text=(action.target_label or action.reason or action.action)[:42],
                is_clicking=False,
            )
            # Brief glide time matching ActionPace so human eye tracks cursor before click
            glide_wait = _PACE_DELAY_S.get(pace, 0.14)
            await asyncio.sleep(glide_wait)
            if self._is_aborted_fn():
                return False

            is_click_kind = action.action in ("click", "double_click", "right_click", "drag")
            blackboard.update_cursor(
                cursor_id,
                state=CursorState.ACTING,
                x=float(px),
                y=float(py),
                target_x=float(px),
                target_y=float(py),
                is_clicking=is_click_kind,
                ripple_ts=time.time() if is_click_kind else 0.0,
            )
        else:
            blackboard.update_cursor(
                cursor_id,
                state=CursorState.ACTING,
                status_text=(action.reason or action.action)[:42],
                is_clicking=False,
            )

        if action.action == "wait":
            ms = action.duration_ms if action.duration_ms is not None else 500
            await asyncio.sleep(min(ms, 10000) / 1000.0)
            return True

        # Try UIA direct invoke on Tier 2 if label matches and channel is UIA_DIRECT
        if action.action == "click" and self._uia_reader is not None and action.target_label:
            invoke_fn = getattr(self._uia_reader, "invoke_element", None)
            if callable(invoke_fn):
                for el in frame.uia_elements:
                    if el.name and el.name.lower() == action.target_label.lower() and el.automation_id:
                        try:
                            if await asyncio.to_thread(invoke_fn, el.automation_id, el.name):
                                return True
                        except Exception:
                            break

        # Dispatch through InputArbiter.execute_action (manages its own micro-slot lease)
        # or fall back to acquiring a lease around InputEngine.execute_action.
        arb_exec = getattr(self._arbiter, "execute_action", None) if self._arbiter is not None else None
        if callable(arb_exec):
            if self._is_aborted_fn():
                return False
            res = arb_exec(cursor_id, action, frame, pace)
            if inspect.isawaitable(res):
                return bool(await res)
            return bool(res)

        async with self._acquire_input_lease(cursor_id):
            if self._is_aborted_fn():
                return False

            if self._input_engine is not None:
                eng_exec = getattr(self._input_engine, "execute_action", None)
                if callable(eng_exec):
                    return bool(await asyncio.to_thread(eng_exec, action, frame, pace))

            # Safe fallback when running headless/mock without hardware driver
            logger.debug("Dry-run GUI action %s for %s (no input engine attached).", action.action, cursor_id)
            return True

    # -- Prompt Construction -----------------------------------------------

    def _build_worker_prompt(
        self,
        task: SubTask,
        frame: ScreenFrame,
        blackboard: Blackboard,
        experts: list[ExpertPackInfo],
        tools_catalog: dict[str, str],
        step_history: list[dict[str, Any]],
        auditor_feedback: str,
    ) -> tuple[str, str]:
        """Build (system_instruction, user_prompt) using compact sliding-window memory."""
        sys_parts = [_WORKER_SYSTEM_PROMPT]
        for pack in experts:
            if not pack.enabled:
                continue
            if task.expert_id and pack.id != task.expert_id and pack.id != "general_windows":
                continue
            block = [f"### Expert Guidance: {pack.name}"]
            if pack.shortcuts:
                block.append(
                    "Shortcuts: " + ", ".join(f"{k}={v}" for k, v in list(pack.shortcuts.items())[:20])
                )
            if pack.knowledge_text:
                block.append(pack.knowledge_text[:2200])
            sys_parts.append("\n".join(block))

        if tools_catalog:
            tool_lines = ["### Available Tier-1 Direct Tools (`action='tool_call'`):"]
            for tname, tdesc in list(tools_catalog.items())[:24]:
                tool_lines.append(f"- `{tname}`: {tdesc}")
            sys_parts.append("\n".join(tool_lines))

        system_instruction = "\n\n".join(sys_parts)

        user_prompt = (
            f"OVERALL GOAL: {blackboard.goal}\n"
            f"CURRENT SUBTASK [{task.id}]: {task.title}\n"
            f"OBJECTIVE: {task.description or task.title}\n"
            f"PREFERRED CHANNEL: {task.channel.value}\n"
            f"SHARED CONTEXT: {json.dumps(blackboard.shared_context, ensure_ascii=False)}\n"
            f"ACTIVE WINDOW: {frame.active_window_title or '(Desktop)'} [{frame.active_process_name or 'unknown'}]\n"
            f"VISIBLE UIA ELEMENTS (0-999 coords):\n{frame.format_uia_compact(limit=65)}\n"
            f"RECENT STEP HISTORY (last 8):\n{json.dumps(step_history[-8:], ensure_ascii=False)}\n"
        )
        if auditor_feedback:
            user_prompt += f"AUDITOR FEEDBACK ON PREVIOUS STEP: {auditor_feedback}\n"
        user_prompt += (
            "\nDecide the next 1-4 micro-actions (or `tool_call`, or `complete` if the subtask is finished). "
            "Remember: coordinates are integers in 0..999."
        )
        return system_instruction, user_prompt

    # -- Main Task OODA Loop -----------------------------------------------

    async def run_task(
        self,
        task: SubTask,
        cursor: CursorSnapshot,
        blackboard: Blackboard,
        experts: list[ExpertPackInfo] | None = None,
    ) -> tuple[bool, str]:
        """Execute a SubTask end-to-end with pre-safety, OODA grounding, and audit."""
        experts_list = experts or []
        tools_catalog = self._collect_tools_catalog(experts_list)
        step_history: list[dict[str, Any]] = []
        auditor_feedback = ""
        cursor_id = cursor.id

        blackboard.emit_log(cursor.name, f"Started: {task.title}", level="info")

        for step_idx in range(1, self._max_steps + 1):
            if not await self._wait_if_paused(cursor_id, blackboard):
                return False, "Aborted by emergency stop."

            # 1. OBSERVE: Capture live frame + compact UIA
            include_uia = task.channel in (
                ExecutionChannel.GUI_ARBITER,
                ExecutionChannel.UIA_DIRECT,
            )
            before_frame = await self._capture_fn(include_uia)

            # 2. ORIENT & DECIDE: Query Gemini Worker waterfall
            system_instruction, user_prompt = self._build_worker_prompt(
                task=task,
                frame=before_frame,
                blackboard=blackboard,
                experts=experts_list,
                tools_catalog=tools_catalog,
                step_history=step_history,
                auditor_feedback=auditor_feedback,
            )

            media_res = (
                "high"
                if self._config.model_effort == ModelEffort.DEEP
                else ("low" if task.channel != ExecutionChannel.GUI_ARBITER else "medium")
            )
            blackboard.update_cursor(
                cursor_id,
                state=CursorState.WAITING if step_idx > 1 else CursorState.MOVING,
                status_text=f"Thinking · {task.title[:26]}",
                is_clicking=False,
            )

            batch: ActionBatch = await self._pool.generate_json(
                role="worker",
                prompt=user_prompt,
                schema=ActionBatch,
                system_instruction=system_instruction,
                image_bytes=before_frame.jpeg_bytes or None,
                media_resolution=media_res,
                effort=self._config.model_effort,
            )

            if batch.annotation is not None:
                blackboard.emit(
                    SwarmEvent(kind="annotation", payload=batch.annotation.model_dump())
                )

            if batch.needs_replan:
                reason = batch.replan_reason or f"{cursor.name} requested replan on '{task.title}'"
                blackboard.emit_log(cursor.name, f"Replan requested: {reason}", level="warn")
                if self._request_replan is not None:
                    await self._request_replan(reason, before_frame)
                return False, reason

            if not batch.actions:
                auditor_feedback = "No actions were emitted; emit concrete actions or `complete`."
                continue

            # 3. ACT: Execute batched micro-actions with Safety Gate
            last_action: AtomicAction | None = None
            task_completed = False
            completion_summary = batch.thought or f"Completed {task.title}"

            for raw_action in batch.actions:
                if not await self._wait_if_paused(cursor_id, blackboard):
                    return False, "Aborted by emergency stop."

                action = raw_action
                last_action = action

                if action.action == "replan":
                    reason = action.reason or f"Worker requested replan on '{task.title}'"
                    if self._request_replan is not None:
                        await self._request_replan(reason, before_frame)
                    return False, reason

                if action.action == "complete":
                    task_completed = True
                    completion_summary = action.reason or batch.thought or f"Completed {task.title}"
                    break

                # Layer 0 Safety Gate before executing mutating action
                pre_verdict = await self._auditor.check_pre_action(
                    action=action,
                    task=task,
                    frame=before_frame,
                    experts=experts_list,
                    blackboard=blackboard,
                )
                if pre_verdict.requires_user_approval:
                    blackboard.update_cursor(
                        cursor_id,
                        state=CursorState.WAITING,
                        status_text="Awaiting your approval...",
                        is_clicking=False,
                    )
                    req = SafetyPromptRequest(
                        cursor_id=cursor_id,
                        task_id=task.id,
                        action=action,
                        risk_level=RiskLevel.DESTRUCTIVE,
                        summary=pre_verdict.feedback or f"Approve `{action.action}`?",
                        verdict=pre_verdict,
                    )
                    if self._request_safety_approval is not None:
                        approved, edited_text = await self._request_safety_approval(req)
                    else:
                        approved, edited_text = False, None

                    if not approved:
                        blackboard.emit_log(
                            cursor.name,
                            f"User denied destructive action: {action.action}",
                            level="warn",
                        )
                        return False, f"Action denied by user: {req.summary}"
                    if edited_text is not None and action.action == "type_text":
                        action = action.model_copy(update={"text": edited_text})

                # Tier 1: Programmatic Expert Tool Call
                if action.action == "tool_call" and action.tool_name:
                    blackboard.update_cursor(
                        cursor_id,
                        state=CursorState.ACTING,
                        status_text=f"Tool · {action.tool_name[:28]}",
                        is_clicking=False,
                    )
                    tool_res = await self._invoke_expert_tool(
                        action.tool_name, action.tool_args, experts_list
                    )
                    ok = bool(tool_res.get("ok", "error" not in tool_res))
                    # Share useful tool outputs on Blackboard for sibling cursors!
                    if ok and isinstance(tool_res.get("shared_context"), dict):
                        blackboard.shared_context.update(tool_res["shared_context"])
                    step_history.append(
                        {
                            "step": step_idx,
                            "action": "tool_call",
                            "tool": action.tool_name,
                            "ok": ok,
                            "summary": str(tool_res)[:180],
                        }
                    )
                    blackboard.record_history(
                        cursor.name,
                        f"tool:{action.tool_name}",
                        str(tool_res)[:180],
                        ok=ok,
                    )
                    if not ok:
                        auditor_feedback = f"Tool `{action.tool_name}` returned error: {tool_res.get('error')}"
                        break
                    continue

                # Tier 2 / Tier 3: GUI Execution
                exec_ok = await self._execute_gui_action(
                    cursor_id=cursor_id,
                    action=action,
                    frame=before_frame,
                    blackboard=blackboard,
                )
                step_history.append(
                    {
                        "step": step_idx,
                        "action": action.action,
                        "target": action.target_label or action.reason,
                        "xy": [action.x, action.y] if action.x is not None else None,
                        "ok": exec_ok,
                    }
                )
                blackboard.record_history(
                    cursor.name,
                    action.action,
                    action.target_label or action.reason or action.text or "",
                    ok=exec_ok,
                )
                # Clear click flag right after action pulse
                blackboard.update_cursor(cursor_id, is_clicking=False)

                pace_gap = _PACE_DELAY_S.get(self._config.action_pace, 0.14)
                if pace_gap > 0 and not self._is_aborted_fn():
                    await asyncio.sleep(pace_gap * 0.5)

            # 4. VERIFY: Post-action audit via ContinuousAuditor
            after_frame = await self._capture_fn(include_uia)
            if last_action is not None:
                verdict = await self._auditor.verify_post_action(
                    task=task,
                    action=last_action,
                    before_frame=before_frame,
                    after_frame=after_frame,
                    experts=experts_list,
                    blackboard=blackboard,
                    semantic_check=task_completed,
                )
                if verdict.requires_replan:
                    if self._request_replan is not None:
                        await self._request_replan(verdict.feedback, after_frame)
                    return False, verdict.feedback
                if not verdict.passed:
                    auditor_feedback = verdict.feedback
                    if task_completed:
                        # Auditor rejected premature completion — loop and refine!
                        blackboard.emit_log(
                            "Auditor",
                            f"Refining '{task.title}': {verdict.feedback}",
                            level="warn",
                        )
                        continue
                else:
                    auditor_feedback = ""

            if task_completed:
                return True, completion_summary

        return False, f"Reached step limit ({self._max_steps}) without completing '{task.title}'."


# Backward-compatible ARCHITECTURE.md alias
CursorWorker = AutonomousWorker

__all__ = [
    "AutonomousWorker",
    "CursorWorker",
]
