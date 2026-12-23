"""Dynamic zero-fixed-rule GoalPlanner & live DAG mutator powered by Gemini.

Key properties:
- Zero rigid scripts: reasons from ANY user prompt + ANY current ScreenFrame
  (including a completely blank Windows 11 Desktop) + dynamically matched
  optional Expert Pack guidance & tools.
- Produces elastic dependency DAGs:
  - Sequential prerequisite tasks first (e.g., 1 solo Navigator cursor presses
    Win, types app name, opens FL Studio).
  - Parallelizable downstream tasks unlocked once prerequisites finish (e.g.,
    Drums, Melody, 808 Bass, Chords, Audio Audit bursting up to `max_cursors`).
- Prefers 0-token programmatic channels (`fl_midi`, `fl_pianoroll`, `shell_fs`,
  `browser_cdp`, `uia_direct`) over pixel clicking whenever tools exist.
- Structures prompts with static system instructions + Expert Pack knowledge at
  the prefix to maximize Gemini's free implicit context caching (>=4,096 tokens).
- Supports incremental `replan(...)` (`GraphPatch`) on unexpected popups, task
  failures, Auditor escalations, or mid-run user steering without wiping done work.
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
# Prompt Builders (Prefix-Stable for Implicit Context Caching)
# ---------------------------------------------------------------------------

_PLANNER_STATIC_SYSTEM = """\
You are Aether's Autonomous Goal Planner on Windows 11.
You have ZERO hardcoded scripts. Given ANY user prompt, the current live desktop screenshot,
compact Windows UI Automation (UIA) elements, and optional contextual Expert Pack guidance,
you produce a clean, practical, elastic Task DAG.

CRITICAL ARCHITECTURAL RULES:
1. ELASTIC 1 -> N -> 1 SCALING:
   - Look closely at the current screenshot and active window title/process.
   - If the required application is NOT open or focused yet (e.g., we are on the Windows 11 Desktop),
     create a SINGLE solo prerequisite task (`id="t1"`, `role_hint="navigator"`, `channel="gui_arbiter"`,
     `dependencies=[]`) to launch/open/focus it cleanly (e.g., press Win key, search app name, press Enter, wait for launch).
   - Put all downstream independent subtasks with `dependencies=["t1"]` so Aether stays at 1 cursor during
     launch and then bursts smoothly to multiple parallel cursors once the app is open!
   - If the goal is purely sequential, keep a clean linear chain so only 1 cursor is used.
2. PREFER 0-TOKEN PROGRAMMATIC CHANNELS OVER PIXELS:
   - `fl_midi` / `fl_pianoroll`: when FL Studio tools are available (generating MIDI, tempo, mixer, piano roll).
   - `shell_fs`: file organization, creating folders, checking files, running safe scripts.
   - `browser_cdp`: parallel web research/browsing when browser tools are available.
   - `uia_direct`: standard Win32/WinUI controls visible in UIA.
   - `audio_loopback`: listening/auditing DAW audio output.
   - `gui_arbiter`: visual desktop interaction (Start menu, custom canvases, VSTs, clicks/hotkeys).
3. NO RIGID PIXEL COORDINATES IN PLANS:
   - Describe clear, verifiable task objectives and expected visual/tool outcomes.
   - Workers ground live coordinates dynamically at execution time.
4. CONCISE, HIGH-LEVERAGE TASKS:
   - Aim for 1 to 7 well-scoped tasks (never micro-fragment every single click into separate tasks).
   - Populate `shared_context_json` with key parameters everyone shares (e.g. `{"bpm": 140, "key": "F minor", "style": "dark trap"}`).
   - Output STRICT valid JSON matching the requested schema.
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
            shortcut_pairs = ", ".join(f"{k}={v}" for k, v in list(pack.shortcuts.items())[:24])
            lines.append(f"Shortcuts: {shortcut_pairs}")
        if pack.knowledge_text:
            lines.append(pack.knowledge_text[:3500])
        if pack.auditor_rubric:
            lines.append(f"Quality Rubric: {pack.auditor_rubric[:800]}")
        sections.append("\n".join(lines))

    if available_tools:
        tool_lines = ["### Available 0-Token Direct Tools:"]
        for name, desc in list(available_tools.items())[:30]:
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
        effort: ModelEffort = ModelEffort.BALANCED,
    ) -> TaskPlan:
        """Generate an initial elastic TaskPlan from ANY user goal & desktop frame."""
        experts_list = experts or []
        system_instruction = self._build_system_instruction(experts_list, available_tools)

        prompt = (
            f"USER GOAL: {goal}\n"
            f"MAX CONCURRENT CURSORS ALLOWED: {max_cursors}\n"
            f"CURRENT SCREEN: {frame.width}x{frame.height}\n"
            f"ACTIVE WINDOW: {frame.active_window_title or '(Desktop / Unknown)'}\n"
            f"ACTIVE PROCESS: {frame.active_process_name or '(unknown)'}\n"
            f"VISIBLE UIA ELEMENTS:\n{frame.format_uia_compact(limit=60)}\n\n"
            "Inspect the attached desktop screenshot and create an optimal elastic TaskPlan.\n"
            "- If an app must be launched first from Desktop/Start Menu, make t1 a solo sequential "
            "Navigator task and have parallel tasks depend on t1.\n"
            "- Use `shared_context_json` as a JSON object string for shared parameters.\n"
            "- Set `recommended_cursors` between 1 and "
            f"{min(6, max(1, max_cursors))} based on real parallelism."
        )

        media_res = "high" if effort == ModelEffort.DEEP else "medium"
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
        effort: ModelEffort = ModelEffort.DEEP,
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
                "dependencies": t.dependencies,
                "retries": t.retries,
                "result_summary": t.result_summary[:140],
            }
            for t in blackboard.tasks.values()
        ]
        recent_hist = blackboard.recent_history(limit=12)

        prompt = (
            f"ORIGINAL USER GOAL: {blackboard.goal}\n"
            f"REPLAN TRIGGER REASON: {trigger_reason}\n"
            f"SHARED CONTEXT: {json.dumps(blackboard.shared_context, ensure_ascii=False)}\n"
            f"CURRENT TASK DAG:\n{json.dumps(current_tasks, indent=2, ensure_ascii=False)}\n"
            f"RECENT ACTION HISTORY:\n{json.dumps(recent_hist, indent=2, ensure_ascii=False)}\n"
            f"ACTIVE WINDOW: {frame.active_window_title or '(Desktop / Unknown)'} "
            f"[{frame.active_process_name or 'unknown'}]\n"
            f"VISIBLE UIA ELEMENTS:\n{frame.format_uia_compact(limit=60)}\n\n"
            "Inspect the live screenshot and emit an incremental `GraphPatch`:\n"
            "- NEVER modify or cancel tasks already in status `done`.\n"
            "- If a popup/modal/login dialog is blocking progress, add a high-priority task to dismiss/handle it.\n"
            "- If the user sent a live steering instruction, update/cancel/add tasks smoothly to honor it.\n"
            "- Put any shared context changes in `context_updates_json` (JSON object string)."
        )

        patch = await self._pool.generate_json(
            role="planner",
            prompt=prompt,
            schema=GraphPatch,
            system_instruction=system_instruction,
            image_bytes=frame.jpeg_bytes or None,
            media_resolution="high" if effort == ModelEffort.DEEP else "medium",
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
