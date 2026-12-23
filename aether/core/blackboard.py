"""Versioned in-memory Live Blackboard for Aether's elastic multi-cursor swarm.

Holds the single source of truth for:
- Active user goal & shared context (e.g. detected BPM, key, open windows, MIDI paths)
- Live mutable Task DAG (`tasks: dict[str, SubTask]`) with dependency resolution
- Live visual cursors (`cursors: dict[str, CursorSnapshot]`)
- Mid-run user steering queue (`steering_queue`)
- Compact trajectory history log (`history_log`) for low-token grounding memory
- Event fan-out (`event_subscribers`) emitting typed `SwarmEvent` payloads to Qt UI
"""

from __future__ import annotations

import asyncio
import inspect
import logging
import time
from collections import deque
from collections.abc import Callable
from typing import Any

from aether.models import (
    CursorRole,
    CursorSnapshot,
    ExecutionChannel,
    GraphPatch,
    SubTask,
    SwarmEvent,
    TaskPlan,
    TaskStatus,
)

logger = logging.getLogger(__name__)

EventCallback = Callable[[SwarmEvent], Any]

_TERMINAL_STATUSES: frozenset[TaskStatus] = frozenset(
    {TaskStatus.DONE, TaskStatus.FAILED, TaskStatus.CANCELLED}
)


class Blackboard:
    """Async-safe shared state & event bus for Aether's multi-cursor swarm."""

    def __init__(self, max_history: int = 200) -> None:
        self.board_rev: int = 0
        self.goal: str = ""
        self.summary: str = ""
        self.recommended_cursors: int = 1
        self.shared_context: dict[str, Any] = {}
        self.tasks: dict[str, SubTask] = {}
        self.cursors: dict[str, CursorSnapshot] = {}
        self.event_subscribers: list[EventCallback] = []
        self.history_log: deque[dict[str, Any]] = deque(maxlen=max_history)
        self._steering_queue: list[str] = []
        self._lock = asyncio.Lock()

    # -- Compatibility properties ------------------------------------------

    @property
    def plan(self) -> TaskPlan | None:
        if not self.goal and not self.tasks:
            return None
        return self.build_plan_snapshot()

    @property
    def lock(self) -> asyncio.Lock:
        return self._lock

    # -- Subscribers & Events ----------------------------------------------

    def subscribe(self, callback: EventCallback) -> None:
        if callback not in self.event_subscribers:
            self.event_subscribers.append(callback)

    def unsubscribe(self, callback: EventCallback) -> None:
        if callback in self.event_subscribers:
            self.event_subscribers.remove(callback)

    def emit(self, event: SwarmEvent) -> None:
        """Broadcast a SwarmEvent to all subscribers without blocking callers."""
        for cb in list(self.event_subscribers):
            try:
                res = cb(event)
                if inspect.isawaitable(res):
                    try:
                        loop = asyncio.get_running_loop()
                        loop.create_task(res)
                    except RuntimeError:
                        # No running loop (e.g. sync unit test) — close coroutine cleanly
                        if inspect.iscoroutine(res):
                            res.close()
            except Exception as exc:
                logger.debug("Blackboard subscriber error on %s: %s", event.kind, exc)

    def emit_log(self, source: str, message: str, level: str = "info") -> None:
        self.emit(
            SwarmEvent(
                kind="log",
                payload={"level": level, "source": source, "message": message},
            )
        )

    def emit_cursors(self) -> None:
        ordered = sorted(self.cursors.values(), key=lambda c: (c.dock_slot, c.id))
        self.emit(
            SwarmEvent(
                kind="cursor_update",
                payload={"cursors": [c.model_dump() for c in ordered]},
            )
        )

    def emit_plan(self) -> None:
        plan = self.build_plan_snapshot()
        self.emit(
            SwarmEvent(
                kind="plan_update",
                payload={"plan": plan.model_dump(), "board_rev": self.board_rev},
            )
        )

    # -- Goal & DAG Lifecycle ----------------------------------------------

    def reset(self, goal: str = "") -> None:
        """Start a fresh goal while preserving event subscribers and docked slots."""
        self.board_rev += 1
        self.goal = goal.strip()
        self.summary = ""
        self.recommended_cursors = 1
        self.shared_context = {}
        self.tasks = {}
        self.history_log.clear()
        self._steering_queue.clear()

    def set_plan(self, plan: TaskPlan) -> None:
        """Install an initial TaskPlan into the Blackboard and mark ready roots."""
        self.board_rev += 1
        self.goal = plan.goal or self.goal
        self.summary = plan.summary
        self.recommended_cursors = plan.recommended_cursors
        self.shared_context.update(plan.shared_context)
        self.tasks = {}
        for task in plan.tasks:
            copied = task.model_copy(deep=True)
            self.tasks[copied.id] = copied
        self.refresh_ready_statuses()
        self.record_history("planner", "set_plan", f"{len(self.tasks)} task(s): {self.summary}")
        self.emit_plan()

    # ARCHITECTURE.md alias
    apply_plan = set_plan

    def apply_patch(self, patch: GraphPatch) -> None:
        """Apply an incremental live DAG mutation without resetting completed work."""
        self.board_rev += 1

        if patch.context_updates:
            self.shared_context.update(patch.context_updates)

        # 1. Cancel pruned tasks (never revert already-DONE tasks)
        for cancel_id in patch.cancel_task_ids:
            existing = self.tasks.get(cancel_id)
            if existing is not None and existing.status != TaskStatus.DONE:
                existing.status = TaskStatus.CANCELLED
                existing.assigned_cursor_id = None

        # 2. Update mutable non-DONE tasks
        for updated in patch.update_tasks:
            existing = self.tasks.get(updated.id)
            if existing is None:
                self.tasks[updated.id] = updated.model_copy(deep=True)
                continue
            if existing.status == TaskStatus.DONE:
                continue
            existing.title = updated.title or existing.title
            existing.description = updated.description or existing.description
            existing.role_hint = updated.role_hint
            existing.channel = updated.channel
            existing.dependencies = list(updated.dependencies)
            existing.expert_id = updated.expert_id or existing.expert_id
            existing.priority = updated.priority
            if existing.status in (TaskStatus.FAILED, TaskStatus.CANCELLED):
                existing.status = TaskStatus.PENDING
                existing.retries = 0
                existing.assigned_cursor_id = None

        # 3. Add brand-new tasks
        for new_task in patch.add_tasks:
            if new_task.id in self.tasks and self.tasks[new_task.id].status == TaskStatus.DONE:
                continue
            copied = new_task.model_copy(deep=True)
            copied.status = TaskStatus.PENDING
            copied.assigned_cursor_id = None
            self.tasks[copied.id] = copied

        self.refresh_ready_statuses()
        self.record_history(
            "planner",
            "apply_patch",
            patch.reason
            or f"+{len(patch.add_tasks)} ~{len(patch.update_tasks)} -{len(patch.cancel_task_ids)}",
        )
        self.emit_plan()

    def refresh_ready_statuses(self) -> list[SubTask]:
        """Promote PENDING tasks whose dependencies are all satisfied to READY."""
        ready_list: list[SubTask] = []
        for task in self.tasks.values():
            if task.status == TaskStatus.PENDING:
                deps_satisfied = True
                dep_failed = False
                for dep_id in task.dependencies:
                    dep = self.tasks.get(dep_id)
                    if dep is None:
                        # Unknown dependency treated as satisfied so DAG never deadlocks
                        continue
                    if dep.status == TaskStatus.DONE:
                        continue
                    if dep.status in (TaskStatus.FAILED, TaskStatus.CANCELLED):
                        dep_failed = True
                        deps_satisfied = False
                        break
                    deps_satisfied = False
                if dep_failed:
                    task.status = TaskStatus.CANCELLED
                    task.result_summary = "Cancelled because prerequisite task failed."
                elif deps_satisfied:
                    task.status = TaskStatus.READY
            if task.status == TaskStatus.READY:
                ready_list.append(task)
        return ready_list

    def ready_tasks(self) -> list[SubTask]:
        """Return currently READY tasks ordered by priority (descending)."""
        self.refresh_ready_statuses()
        ready = [t for t in self.tasks.values() if t.status == TaskStatus.READY]
        ready.sort(key=lambda t: (-t.priority, t.id))
        return ready

    def running_tasks(self) -> list[SubTask]:
        return [
            t
            for t in self.tasks.values()
            if t.status in (TaskStatus.RUNNING, TaskStatus.AUDIT_PENDING)
        ]

    def claim_task(self, task_id: str, cursor_id: str) -> SubTask | None:
        """Atomically claim a specific READY task for `cursor_id`."""
        self.refresh_ready_statuses()
        task = self.tasks.get(task_id)
        if task is None or task.status != TaskStatus.READY:
            return None
        task.status = TaskStatus.RUNNING
        task.assigned_cursor_id = cursor_id
        self.board_rev += 1
        self.emit_plan()
        return task

    def claim_next_ready_task(
        self,
        cursor_id: str,
        preferred_channel: ExecutionChannel | None = None,
        preferred_role: CursorRole | None = None,
    ) -> SubTask | None:
        """Claim the highest-priority READY task matching optional channel/role hint."""
        ready = self.ready_tasks()
        if not ready:
            return None

        def _score(t: SubTask) -> tuple[int, int, int]:
            chan_match = 1 if (preferred_channel and t.channel == preferred_channel) else 0
            role_match = 1 if (preferred_role and t.role_hint == preferred_role) else 0
            # Prefer 0-token programmatic channels slightly over GUI contention
            non_gui = 1 if t.channel != ExecutionChannel.GUI_ARBITER else 0
            return (chan_match, role_match, t.priority * 10 + non_gui)

        best = max(ready, key=_score)
        return self.claim_task(best.id, cursor_id)

    def mark_audit_pending(self, task_id: str, summary: str = "") -> None:
        task = self.tasks.get(task_id)
        if task is None:
            return
        task.status = TaskStatus.AUDIT_PENDING
        if summary:
            task.result_summary = summary
        self.board_rev += 1
        self.emit_plan()

    def complete_task(self, task_id: str, result: str = "") -> None:
        task = self.tasks.get(task_id)
        if task is None:
            return
        task.status = TaskStatus.DONE
        task.result_summary = result or task.result_summary or "Completed"
        self.board_rev += 1
        self.refresh_ready_statuses()
        self.record_history(task.assigned_cursor_id or "worker", "complete_task", f"{task.title}: {task.result_summary}", ok=True)
        self.emit_plan()

    def fail_task(self, task_id: str, error: str = "") -> bool:
        """Record a task failure; returns True if retries remain and task re-queued."""
        task = self.tasks.get(task_id)
        if task is None:
            return False
        task.retries += 1
        task.result_summary = error or "Task failed"
        self.board_rev += 1
        self.record_history(
            task.assigned_cursor_id or "worker",
            "fail_task",
            f"{task.title} (try {task.retries}/{task.max_retries + 1}): {task.result_summary}",
            ok=False,
        )
        if task.retries <= task.max_retries:
            task.status = TaskStatus.READY
            task.assigned_cursor_id = None
            self.emit_plan()
            return True

        task.status = TaskStatus.FAILED
        task.assigned_cursor_id = None
        self.refresh_ready_statuses()
        self.emit_plan()
        return False

    def requeue_running_tasks(self) -> int:
        """Return interrupted RUNNING/AUDIT_PENDING tasks to READY on pause without burning retries."""
        requeued = 0
        for task in self.tasks.values():
            if task.status in (TaskStatus.RUNNING, TaskStatus.AUDIT_PENDING):
                task.status = TaskStatus.READY
                task.assigned_cursor_id = None
                requeued += 1
        if requeued:
            self.board_rev += 1
            self.emit_plan()
        return requeued

    def is_finished(self) -> bool:
        if not self.tasks:
            return True
        return all(t.status in _TERMINAL_STATUSES for t in self.tasks.values())

    def all_succeeded(self) -> bool:
        non_cancelled = [t for t in self.tasks.values() if t.status != TaskStatus.CANCELLED]
        return bool(non_cancelled) and all(t.status == TaskStatus.DONE for t in non_cancelled)

    # -- Cursors -----------------------------------------------------------

    def upsert_cursor(self, snapshot: CursorSnapshot, *, emit_event: bool = True) -> CursorSnapshot:
        self.cursors[snapshot.id] = snapshot
        if emit_event:
            self.emit_cursors()
        return snapshot

    def update_cursor(
        self,
        cursor_id: str,
        *,
        emit_event: bool = True,
        **updates: Any,
    ) -> CursorSnapshot | None:
        existing = self.cursors.get(cursor_id)
        if existing is None:
            return None
        updated = existing.model_copy(update=updates)
        self.cursors[cursor_id] = updated
        if emit_event:
            self.emit_cursors()
        return updated

    def remove_cursor(self, cursor_id: str, *, emit_event: bool = True) -> None:
        if cursor_id in self.cursors:
            del self.cursors[cursor_id]
            if emit_event:
                self.emit_cursors()

    # -- Live Mid-Run User Steering ----------------------------------------

    def inject_user_steering(self, instruction: str) -> None:
        cleaned = (instruction or "").strip()
        if not cleaned:
            return
        self._steering_queue.append(cleaned)
        self.board_rev += 1
        self.record_history("user", "steer", cleaned)
        self.emit_log("User", f"Steering: {cleaned}", level="info")

    # ARCHITECTURE.md alias
    push_steering = inject_user_steering

    def has_steering(self) -> bool:
        return bool(self._steering_queue)

    def drain_steering(self) -> list[str]:
        items = list(self._steering_queue)
        self._steering_queue.clear()
        return items

    # -- Compact Trajectory History ----------------------------------------

    def record_history(
        self,
        source: str,
        action: str,
        detail: str,
        *,
        ok: bool = True,
    ) -> None:
        self.history_log.append(
            {
                "ts": round(time.time(), 3),
                "rev": self.board_rev,
                "source": source,
                "action": action,
                "detail": detail[:240],
                "ok": ok,
            }
        )

    def recent_history(self, limit: int = 10) -> list[dict[str, Any]]:
        items = list(self.history_log)
        return items[-limit:] if limit > 0 else items

    # -- Serialization & Snapshots -----------------------------------------

    def build_plan_snapshot(self) -> TaskPlan:
        return TaskPlan(
            goal=self.goal or "Untitled goal",
            summary=self.summary,
            recommended_cursors=max(1, min(6, self.recommended_cursors)),
            shared_context=dict(self.shared_context),
            tasks=[t.model_copy(deep=True) for t in self.tasks.values()],
        )

    def snapshot_dict(self) -> dict[str, Any]:
        return {
            "board_rev": self.board_rev,
            "goal": self.goal,
            "summary": self.summary,
            "recommended_cursors": self.recommended_cursors,
            "shared_context": dict(self.shared_context),
            "tasks": [t.model_dump() for t in self.tasks.values()],
            "cursors": [
                c.model_dump()
                for c in sorted(self.cursors.values(), key=lambda c: (c.dock_slot, c.id))
            ],
            "pending_steering": list(self._steering_queue),
            "recent_history": self.recent_history(12),
        }


# Backward-compatible ARCHITECTURE.md alias
LiveBlackboard = Blackboard

__all__ = [
    "Blackboard",
    "EventCallback",
    "LiveBlackboard",
]
