"""Fast general-purpose GoalPlanner & live DAG mutator powered by Gemini.

Key properties:
- General-purpose autonomous desktop AI by default: reasons from ANY user prompt +
  ANY current ScreenFrame (browser, terminal, files, editors, creative apps, etc.).
- Optional Expert Packs (such as FL Studio or user custom packs) activate silently
  ONLY when matched to the user's prompt or foreground app.
- Produces elastic dependency DAGs:
  - Simple or sequential goals stay 1 concise task (solo cursor, zero overhead).
  - Multi-part goals requiring an app launch first use a solo prerequisite Navigator
    task (`t1`), then unlock parallelizable subtasks (`dependencies=["t1"]`).
- Compact prompts + low-latency media resolution target <500ms plan generation.
- Supports incremental `replan(...)` (`GraphPatch`) without wiping completed work.
"""

from __future__ import annotations

import json
import logging
from typing import Any

from aether.core.blackboard import Blackboard
from aether.core.gemini_pool import GeminiKeyPool
from aether.models import (
    CursorRole,
    ExecutionChannel,
    ExpertPackInfo,
    GraphPatch,
    ModelEffort,
    ScreenFrame,
    SubTask,
    TaskPlan,
    TaskStatus,
)

logger = logging.getLogger(__name__)


# ---------------------------------------------------------------------------
# Compact General-Purpose System Prompt (Prefix-Stable for Caching & Speed)
# ---------------------------------------------------------------------------

_PLANNER_STATIC_SYSTEM = """\
You are Aether's fast Autonomous Desktop Planner on Windows 11.
Given ANY user goal, the current screenshot, compact UIA controls, and optional matched Expert Pack tools,
produce a minimal, fast, elastic TaskPlan in STRICT JSON.

RULES:
1. SPEED & MINIMALISM:
   - Simple or single-app goals (e.g. open an app and search/type/click, run a command, organize files) -> emit 1 task (`t1`, `recommended_cursors=1`). Never split a quick workflow into tiny sequential steps!
   - Multi-part parallel goals where the target app is NOT yet open -> emit 1 solo Navigator launch task (`id="t1"`, `role_hint="navigator"`, `channel="gui_arbiter"`, `dependencies=[]`), and put independent parallel subtasks with `dependencies=["t1"]` (2 to 6 tasks max).
2. CHANNELS (prefer 0-token tools when available):
   - `shell_fs`: files, folders, scripts, terminal commands when tools exist.
   - `browser_cdp`: web research/browsing when browser tools exist.
   - `uia_direct`: standard Windows controls visible in UIA.
   - `gui_arbiter`: visual desktop interaction, app launch (Win key -> search -> Enter), custom canvases.
   - Use any specialized Expert Pack channel ONLY if listed in the matched Expert Pack / Direct Tools section below.
3. NO HARDCODED PIXELS: Describe clear, verifiable outcomes; workers ground live coordinates dynamically and batch actions.
4. Put shared parameters (paths, URLs, queries, settings) in `shared_context_json` (JSON object string).
"""


def _format_experts_context(
    experts: list[ExpertPackInfo],
    available_tools: dict[str, str] | None = None,
) -> str:
    sections: list[str] = []
    for pack in experts:
        if not pack.enabled:
            continue
        lines = [f"### Expert Pack: {pack.name} (id={pack.id})"]
        if pack.description:
            lines.append(pack.description)
        if pack.shortcuts:
            shortcut_pairs = ", ".join(f"{k}={v}" for k, v in list(pack.shortcuts.items())[:18])
            lines.append(f"Shortcuts: {shortcut_pairs}")
        if pack.knowledge_text:
            lines.append(pack.knowledge_text[:1800])
        if pack.auditor_rubric:
            lines.append(f"Rubric: {pack.auditor_rubric[:400]}")
        sections.append("\n".join(lines))

    if available_tools:
        tool_lines = ["### Direct Tools (`action='tool_call'`):"]
        for name, desc in list(available_tools.items())[:24]:
            tool_lines.append(f"- `{name}`: {desc}")
        sections.append("\n".join(tool_lines))

    return "\n\n".join(sections)


def _sanitize_tasks(tasks: list[SubTask], goal: str) -> list[SubTask]:
    """Guarantee unique IDs, valid dependency references, and acyclic order."""
    if not tasks:
        return [
            SubTask(
                id="t1",
                title=goal[:72] or "Complete user goal",
                description=goal,
                role_hint=CursorRole.NAVIGATOR,
                channel=ExecutionChannel.GUI_ARBITER,
                dependencies=[],
                status=TaskStatus.PENDING,
            )
        ]

    deduped: list[SubTask] = []
    seen: set[str] = set()
    for idx, task in enumerate(tasks, start=1):
        tid = (task.id or f"t{idx}").strip()
        if not tid or tid in seen:
            tid = f"t{idx}_{len(seen) + 1}"
        seen.add(tid)
        copied = task.model_copy(deep=True)
        copied.id = tid
        deduped.append(copied)

    valid_ids = {t.id for t in deduped}
    for task in deduped:
        task.dependencies = [
            dep for dep in task.dependencies if dep in valid_ids and dep != task.id
        ]

    # Break any cycles defensively using Kahn's reachability check
    resolved: set[str] = set()
    for _ in range(len(deduped)):
        progressed = False
        for task in deduped:
            if task.id in resolved:
                continue
            if all(dep in resolved for dep in task.dependencies):
                resolved.add(task.id)
                progressed = True
        if not progressed:
            break

    if len(resolved) < len(deduped):
        for task in deduped:
            if task.id not in resolved:
                task.dependencies = [d for d in task.dependencies if d in resolved]
                resolved.add(task.id)

    return deduped


# ---------------------------------------------------------------------------
# GoalPlanner
# ---------------------------------------------------------------------------


class GoalPlanner:
    """Gemini-powered dynamic planner and live DAG mutator."""

    def __init__(self, gemini_pool: GeminiKeyPool) -> None:
        self._pool = gemini_pool

    def _build_system_instruction(
        self,
        experts: list[ExpertPackInfo],
        available_tools: dict[str, str] | None,
    ) -> str:
        expert_block = _format_experts_context(experts, available_tools)
        if not expert_block:
            return _PLANNER_STATIC_SYSTEM
        return f"{_PLANNER_STATIC_SYSTEM}\n\n{expert_block}"

    async def create_plan(
        self,
        goal: str,
        frame: ScreenFrame,
        experts: list[ExpertPackInfo] | None = None,
        *,
        available_tools: dict[str, str] | None = None,
        max_cursors: int = 5,
        effort: ModelEffort = ModelEffort.FAST,
    ) -> TaskPlan:
        """Generate an initial elastic TaskPlan from ANY user goal & desktop frame (<500ms target)."""
        experts_list = experts or []
        system_instruction = self._build_system_instruction(experts_list, available_tools)

        prompt = (
            f"GOAL: {goal}\n"
            f"MAX_CURSORS: {min(6, max(1, max_cursors))} | SCREEN: {frame.width}x{frame.height}\n"
            f"WINDOW: {frame.active_window_title or 'Desktop'} [{frame.active_process_name or 'explorer.exe'}]\n"
            f"UIA:\n{frame.format_uia_compact(limit=40)}\n\n"
            "Return the leanest elastic TaskPlan JSON. Use 1 task for simple goals; "
            "use solo t1 launch + parallel tasks only when genuinely multi-stream."
        )

        # Low-res vision for FAST/BALANCED keeps TTFT ultra-fast (<500ms)
        media_res = "medium" if effort == ModelEffort.DEEP else "low"
        plan = await self._pool.generate_json(
            role="planner",
            prompt=prompt,
            schema=TaskPlan,
            system_instruction=system_instruction,
            image_bytes=frame.jpeg_bytes or None,
            media_resolution=media_res,
            effort=effort,
            use_native_computer_use=False,
        )

        clean_tasks = _sanitize_tasks(plan.tasks, goal)
        return TaskPlan(
            goal=plan.goal or goal,
            summary=plan.summary or f"Plan for: {goal[:80]}",
            recommended_cursors=max(1, min(6, min(max_cursors, plan.recommended_cursors))),
            shared_context=plan.shared_context,
            tasks=clean_tasks,
        )

    async def replan(
        self,
        blackboard: Blackboard,
        trigger_reason: str,
        frame: ScreenFrame,
        experts: list[ExpertPackInfo] | None = None,
        *,
        available_tools: dict[str, str] | None = None,
        effort: ModelEffort = ModelEffort.BALANCED,
    ) -> GraphPatch:
        """Emit an incremental `GraphPatch` to adapt mid-run without losing DONE work."""
        experts_list = experts or []
        system_instruction = self._build_system_instruction(experts_list, available_tools)

        current_tasks = [
            {
                "id": t.id,
                "title": t.title,
                "status": t.status.value,
                "channel": t.channel.value,
                "deps": t.dependencies,
                "retries": t.retries,
                "summary": t.result_summary[:100],
            }
            for t in blackboard.tasks.values()
        ]
        recent_hist = blackboard.recent_history(limit=8)

        prompt = (
            f"GOAL: {blackboard.goal}\n"
            f"TRIGGER: {trigger_reason}\n"
            f"CONTEXT: {json.dumps(blackboard.shared_context, ensure_ascii=False)}\n"
            f"DAG: {json.dumps(current_tasks, ensure_ascii=False)}\n"
            f"HISTORY: {json.dumps(recent_hist, ensure_ascii=False)}\n"
            f"WINDOW: {frame.active_window_title or 'Desktop'} [{frame.active_process_name or 'unknown'}]\n"
            f"UIA:\n{frame.format_uia_compact(limit=40)}\n\n"
            "Emit a concise incremental `GraphPatch` JSON. NEVER modify/cancel `done` tasks."
        )

        patch = await self._pool.generate_json(
            role="planner",
            prompt=prompt,
            schema=GraphPatch,
            system_instruction=system_instruction,
            image_bytes=frame.jpeg_bytes or None,
            media_resolution="medium" if effort == ModelEffort.DEEP else "low",
            effort=effort,
            use_native_computer_use=False,
        )

        # Protect DONE tasks from accidental cancellation or overwrite
        done_ids = {t.id for t in blackboard.tasks.values() if t.status == TaskStatus.DONE}
        safe_cancel = [cid for cid in patch.cancel_task_ids if cid not in done_ids]
        safe_update = [u for u in patch.update_tasks if u.id not in done_ids]
        safe_add = [a for a in patch.add_tasks if a.id not in done_ids]

        return GraphPatch(
            add_tasks=safe_add,
            update_tasks=safe_update,
            cancel_task_ids=safe_cancel,
            context_updates=patch.context_updates,
            reason=patch.reason or trigger_reason,
        )

    async def mutate_plan(
        self,
        blackboard: Blackboard,
        frame: ScreenFrame,
        reason: str,
        experts: list[ExpertPackInfo] | None = None,
        *,
        available_tools: dict[str, str] | None = None,
        effort: ModelEffort = ModelEffort.DEEP,
    ) -> GraphPatch:
        """ARCHITECTURE.md signature alias for `replan(...)`."""
        return await self.replan(
            blackboard=blackboard,
            trigger_reason=reason,
            frame=frame,
            experts=experts,
            available_tools=available_tools,
            effort=effort,
        )


# Backward-compatible ARCHITECTURE.md alias
SwarmPlanner = GoalPlanner

__all__ = [
    "GoalPlanner",
    "SwarmPlanner",
]
