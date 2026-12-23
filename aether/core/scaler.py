"""Elastic 1 -> N -> 1 cursor scaling and right-side liquid dock lifecycle manager.

Design invariants:
- Never pre-spawn idle cursors onto the desktop. When only 1 sequential task is
  ready (e.g., launching an app from the Windows Desktop), only 1 cursor leaves
  the right-side dock.
- When multiple independent tasks unlock simultaneously across apps or channels,
  burst cleanly up to `min(parallelizable_count, max_cursors)`.
- Finished cursors stay briefly warm in `WAITING` for `min_idle_dock_ms` (default
  350ms), then swiftly transition `RETURNING -> DOCKED` in `return_glide_ms`
  (default 180ms) right back into their resting capsule slot on the right edge.
"""

from __future__ import annotations

import time
from collections.abc import Callable
from typing import Any

from aether.core.blackboard import Blackboard
from aether.models import (
    CURSOR_PALETTE,
    CursorRole,
    CursorSnapshot,
    CursorState,
    ExecutionChannel,
    SubTask,
    TaskStatus,
)

DockAnchorFn = Callable[[int], tuple[float, float]]

# Refined muted Jewel cursor palette (high-craft obsidian contrast; keeps CURSOR_PALETTE import intact)
JEWEL_CURSOR_PALETTE: tuple[str, ...] = (
    "#5FA8D3",  # Slot 0 — Glacial Slate Cyan (Navigator / Primary)
    "#9B87D4",  # Slot 1 — Muted Amethyst
    "#4FB286",  # Slot 2 — Sage Jade
    "#D4A359",  # Slot 3 — Burnished Amber
    "#D47285",  # Slot 4 — Dusty Rose
    "#7C8FD6",  # Slot 5 — Periwinkle Slate
    "#4CA6A8",  # Slot 6 — Deep Teal
    "#C47DA6",  # Slot 7 — Muted Orchid
)

# Clean, non-slop contextual role labels (purely cosmetic, never alters task logic)
_ROLE_NAME_RULES: tuple[tuple[tuple[str, ...], str], ...] = (
    (("drum", "hi-hat", "hihat", "snare", "kick", "perc"), "Drums"),
    (("808", "sub bass", "bassline", "bass"), "808"),
    (("melody", "lead", "arp", "synth", "piano", "keys", "chord", "pad"), "Melody"),
    (("mix", "eq", "compress", "master", "gain", "fader", "level", "audio"), "Mixer"),
    (("terminal", "powershell", "cmd", "bash", "shell", "command", "git", "pip"), "Terminal"),
    (("code", "script", "python", "editor", "vs code", "vscode", "notepad", "document", "write"), "Editor"),
    (("browser", "chrome", "edge", "firefox", "search", "web", "tab", "url", "research"), "Browser"),
    (("file", "folder", "explorer", "export", "save", "organize", "directory"), "Files"),
    (("audit", "verify", "check", "listen", "review"), "Auditor"),
    (("launch", "open", "start", "focus", "navigate", "desktop", "window"), "Navigator"),
)

_DEFAULT_SLOT_NAMES: tuple[str, ...] = (
    "Navigator",
    "Worker",
    "Browser",
    "Editor",
    "Files",
    "Terminal",
    "Mixer",
    "Worker",
)

_AUDITOR_COLOR = "#4CA6A8"  # Deep Teal


def infer_cursor_name(task: SubTask | None, slot: int, existing_names: set[str] | None = None) -> str:
    """Pick a concise, clean pill name for a cursor based on its assigned task."""
    if task is not None:
        if task.role_hint == CursorRole.AUDITOR:
            return "Auditor"
        if task.role_hint == CursorRole.NAVIGATOR:
            return "Navigator"
        haystack = f"{task.title} {task.description}".lower()
        for keywords, label in _ROLE_NAME_RULES:
            if any(kw in haystack for kw in keywords):
                if existing_names and label in existing_names:
                    return f"{label} {slot + 1}"
                return label
        if task.channel == ExecutionChannel.FL_MIDI:
            return "Mixer"
        if task.channel == ExecutionChannel.FL_PIANOROLL:
            return "Melody"
        if task.channel == ExecutionChannel.BROWSER_CDP:
            return "Browser"
        if task.channel == ExecutionChannel.SHELL_FS:
            return "Terminal"

    base = _DEFAULT_SLOT_NAMES[slot % len(_DEFAULT_SLOT_NAMES)]
    if existing_names and base in existing_names:
        return f"{base} {slot + 1}"
    return base


class ElasticCursorScaler:
    """Manages snappy elastic `1 -> N -> 1` cursor pool sizing and dock lifecycle."""

    def __init__(
        self,
        *,
        max_cursors: int = 5,
        min_idle_dock_ms: int = 350,
        return_glide_ms: int = 180,
        default_screen_size: tuple[int, int] = (1920, 1080),
    ) -> None:
        self.max_cursors: int = max(1, min(8, int(max_cursors)))
        self.min_idle_dock_ms: int = max(150, int(min_idle_dock_ms))
        self.return_glide_ms: int = max(80, int(return_glide_ms))
        self._screen_w, self._screen_h = default_screen_size

        self._idle_since: dict[str, float] = {}
        self._returning_since: dict[str, float] = {}
        self._auditor_id: str = "cursor-auditor"

    # -- Configuration & Anchors -------------------------------------------

    def update_limits(
        self,
        *,
        max_cursors: int | None = None,
        min_idle_dock_ms: int | None = None,
    ) -> None:
        if max_cursors is not None:
            self.max_cursors = max(1, min(8, int(max_cursors)))
        if min_idle_dock_ms is not None:
            self.min_idle_dock_ms = max(150, int(min_idle_dock_ms))

    def set_screen_size(self, width: int, height: int) -> None:
        if width > 0 and height > 0:
            self._screen_w = int(width)
            self._screen_h = int(height)

    def default_dock_anchor(self, slot: int) -> tuple[float, float]:
        """Fallback right-edge capsule slot coordinate when UI dock anchor isn't bound."""
        total_slots = self.max_cursors + 1  # workers + auditor
        spacing = 42.0
        center_y = self._screen_h * 0.5
        top_y = center_y - ((total_slots - 1) * spacing) * 0.5
        return (float(self._screen_w - 41), float(top_y + slot * spacing))

    def _anchor(self, slot: int, dock_anchor_fn: DockAnchorFn | None) -> tuple[float, float]:
        if dock_anchor_fn is not None:
            try:
                ax, ay = dock_anchor_fn(slot)
                return float(ax), float(ay)
            except Exception:
                pass
        return self.default_dock_anchor(slot)

    # -- Slot Initialization -----------------------------------------------

    def ensure_dock_slots(
        self,
        blackboard: Blackboard,
        dock_anchor_fn: DockAnchorFn | None = None,
        *,
        include_auditor: bool = True,
        emit_event: bool = True,
    ) -> list[CursorSnapshot]:
        """Ensure resting `DOCKED` cursor slots exist on the Blackboard."""
        created_or_updated = False
        valid_ids: set[str] = set()

        for slot in range(self.max_cursors):
            cid = f"cursor-{slot + 1}"
            valid_ids.add(cid)
            if cid not in blackboard.cursors:
                ax, ay = self._anchor(slot, dock_anchor_fn)
                snap = CursorSnapshot(
                    id=cid,
                    name=_DEFAULT_SLOT_NAMES[slot % len(_DEFAULT_SLOT_NAMES)],
                    role=CursorRole.NAVIGATOR if slot == 0 else CursorRole.WORKER,
                    color_hex=JEWEL_CURSOR_PALETTE[slot % len(JEWEL_CURSOR_PALETTE)],
                    state=CursorState.DOCKED,
                    x=ax,
                    y=ay,
                    target_x=ax,
                    target_y=ay,
                    status_text="Docked",
                    active_task_id=None,
                    dock_slot=slot,
                )
                blackboard.upsert_cursor(snap, emit_event=False)
                created_or_updated = True

        if include_auditor:
            auditor_slot = self.max_cursors
            valid_ids.add(self._auditor_id)
            if self._auditor_id not in blackboard.cursors:
                ax, ay = self._anchor(auditor_slot, dock_anchor_fn)
                snap = CursorSnapshot(
                    id=self._auditor_id,
                    name="Auditor",
                    role=CursorRole.AUDITOR,
                    color_hex=_AUDITOR_COLOR,
                    state=CursorState.DOCKED,
                    x=ax,
                    y=ay,
                    target_x=ax,
                    target_y=ay,
                    status_text="Watching",
                    active_task_id=None,
                    dock_slot=auditor_slot,
                )
                blackboard.upsert_cursor(snap, emit_event=False)
                created_or_updated = True

        # Remove excess docked worker slots if max_cursors was lowered
        for cid in list(blackboard.cursors.keys()):
            if cid not in valid_ids and blackboard.cursors[cid].state == CursorState.DOCKED:
                blackboard.remove_cursor(cid, emit_event=False)
                created_or_updated = True

        if created_or_updated and emit_event:
            blackboard.emit_cursors()
        return list(blackboard.cursors.values())

    # -- Core Elastic 1 -> N -> 1 Formula ----------------------------------

    def desired_active_cursors(
        self,
        blackboard: Blackboard,
        max_cursors: int | None = None,
    ) -> int:
        """Compute how many worker cursors should be active right now (`0..N`).

        Rules:
        - Returns `0` when all tasks are terminal (no pending/ready/running work).
        - Returns `1` when only a single sequential task is ready/running
          (e.g. "Open Start Menu -> launch FL Studio" while downstream tasks wait).
        - Bursts up to `min(parallel_work, cap)` when multiple independent tasks
          are ready or running concurrently across programmatic or time-sliced
          GUI channels.
        """
        cap = max(1, min(8, max_cursors if max_cursors is not None else self.max_cursors))
        blackboard.refresh_ready_statuses()

        running = [
            t
            for t in blackboard.tasks.values()
            if t.status in (TaskStatus.RUNNING, TaskStatus.AUDIT_PENDING)
        ]
        ready = [t for t in blackboard.tasks.values() if t.status == TaskStatus.READY]
        actionable = running + ready

        if not actionable:
            return 0

        if len(actionable) == 1:
            return 1

        # Count truly parallelizable work:
        # - All non-GUI channels (FL_MIDI, FL_PIANOROLL, SHELL_FS, BROWSER_CDP,
        #   UIA_DIRECT, AUDIO_LOOPBACK) run lock-free in parallel.
        # - Independent GUI_ARBITER tasks can also burst via InputArbiter micro-slot
        #   time-slicing (while one waits on Gemini inference, another acts),
        #   so we allow up to `cap` total independent actionable tasks, while
        #   ensuring a single sequential NAVIGATOR gate never over-spawns.
        if all(t.role_hint == CursorRole.NAVIGATOR for t in actionable) and len(actionable) == 1:
            return 1

        non_gui = [t for t in actionable if t.channel != ExecutionChannel.GUI_ARBITER]
        gui = [t for t in actionable if t.channel == ExecutionChannel.GUI_ARBITER]

        # Cap concurrent pure-GUI cursors slightly if there are also non-GUI tasks,
        # otherwise allow independent GUI tasks to time-slice up to `cap`.
        effective_parallel = len(non_gui) + len(gui)
        return max(1, min(effective_parallel, cap))

    # Alias for readability
    compute_desired_active_cursors = desired_active_cursors

    # -- Worker Cursor Allocation & State Transitions ----------------------

    def worker_cursors(self, blackboard: Blackboard) -> list[CursorSnapshot]:
        return sorted(
            [c for c in blackboard.cursors.values() if c.id != self._auditor_id],
            key=lambda c: c.dock_slot,
        )

    def active_worker_cursors(self, blackboard: Blackboard) -> list[CursorSnapshot]:
        return [
            c
            for c in self.worker_cursors(blackboard)
            if c.state
            in (
                CursorState.LAUNCHING,
                CursorState.MOVING,
                CursorState.ACTING,
                CursorState.WAITING,
                CursorState.PAUSED,
            )
        ]

    def allocate_cursor_for_task(
        self,
        task: SubTask,
        blackboard: Blackboard,
        dock_anchor_fn: DockAnchorFn | None = None,
    ) -> CursorSnapshot | None:
        """Assign an idle warm cursor or launch a docked cursor for `task`."""
        self.ensure_dock_slots(blackboard, dock_anchor_fn, emit_event=False)
        workers = self.worker_cursors(blackboard)
        active_names = {
            c.name
            for c in workers
            if c.active_task_id is not None and c.active_task_id != task.id
        }

        # 1. Prefer a warm WAITING cursor already on screen (zero dock thrash!)
        candidate: CursorSnapshot | None = None
        for cur in workers:
            if cur.state == CursorState.WAITING and cur.active_task_id is None:
                candidate = cur
                break

        # 2. Otherwise launch the lowest-slot DOCKED or RETURNING cursor
        if candidate is None:
            for cur in workers:
                if cur.state in (CursorState.DOCKED, CursorState.RETURNING) and cur.active_task_id is None:
                    candidate = cur
                    break

        if candidate is None:
            return None

        self._idle_since.pop(candidate.id, None)
        self._returning_since.pop(candidate.id, None)

        new_name = infer_cursor_name(task, candidate.dock_slot, existing_names=active_names)
        was_docked = candidate.state in (CursorState.DOCKED, CursorState.RETURNING)
        next_state = CursorState.LAUNCHING if was_docked else CursorState.MOVING

        updates: dict[str, Any] = {
            "name": new_name,
            "role": task.role_hint,
            "state": next_state,
            "active_task_id": task.id,
            "status_text": task.title[:40],
            "is_clicking": False,
        }
        if was_docked:
            ax, ay = self._anchor(candidate.dock_slot, dock_anchor_fn)
            updates["x"] = ax
            updates["y"] = ay

        return blackboard.update_cursor(candidate.id, emit_event=True, **updates)

    def mark_cursor_idle(
        self,
        cursor_id: str,
        blackboard: Blackboard,
        now: float | None = None,
    ) -> CursorSnapshot | None:
        """Mark a worker cursor as finished with its current task (starts dock timer)."""
        ts = now if now is not None else time.time()
        cur = blackboard.cursors.get(cursor_id)
        if cur is None or cur.state == CursorState.DOCKED:
            return cur
        self._idle_since[cursor_id] = ts
        self._returning_since.pop(cursor_id, None)
        return blackboard.update_cursor(
            cursor_id,
            emit_event=True,
            state=CursorState.WAITING,
            active_task_id=None,
            status_text="Standing by",
            is_clicking=False,
        )

    def tick_lifecycle(
        self,
        blackboard: Blackboard,
        now: float | None = None,
        dock_anchor_fn: DockAnchorFn | None = None,
    ) -> list[CursorSnapshot]:
        """Advance WAITING -> RETURNING -> DOCKED transitions smoothly."""
        ts = now if now is not None else time.time()
        changed = False
        idle_limit_s = self.min_idle_dock_ms / 1000.0
        glide_s = self.return_glide_ms / 1000.0

        for cid, cur in list(blackboard.cursors.items()):
            if cur.state == CursorState.WAITING and cur.active_task_id is None:
                since = self._idle_since.setdefault(cid, ts)
                if (ts - since) >= idle_limit_s:
                    ax, ay = self._anchor(cur.dock_slot, dock_anchor_fn)
                    self._idle_since.pop(cid, None)
                    self._returning_since[cid] = ts
                    blackboard.update_cursor(
                        cid,
                        emit_event=False,
                        state=CursorState.RETURNING,
                        target_x=ax,
                        target_y=ay,
                        status_text="Returning to dock",
                        is_clicking=False,
                    )
                    changed = True

            elif cur.state == CursorState.RETURNING:
                since = self._returning_since.setdefault(cid, ts)
                if (ts - since) >= glide_s:
                    ax, ay = self._anchor(cur.dock_slot, dock_anchor_fn)
                    self._returning_since.pop(cid, None)
                    default_name = (
                        "Auditor"
                        if cid == self._auditor_id
                        else _DEFAULT_SLOT_NAMES[cur.dock_slot % len(_DEFAULT_SLOT_NAMES)]
                    )
                    blackboard.update_cursor(
                        cid,
                        emit_event=False,
                        name=default_name,
                        state=CursorState.DOCKED,
                        x=ax,
                        y=ay,
                        target_x=ax,
                        target_y=ay,
                        status_text="Docked",
                        active_task_id=None,
                        is_clicking=False,
                    )
                    changed = True

        if changed:
            blackboard.emit_cursors()
        return list(blackboard.cursors.values())

    def dock_all(
        self,
        blackboard: Blackboard,
        *,
        immediate: bool = False,
        dock_anchor_fn: DockAnchorFn | None = None,
    ) -> None:
        """Return every cursor swiftly (or immediately on pause/kill switch) to its dock slot."""
        now = time.time()
        self._idle_since.clear()
        if immediate:
            self._returning_since.clear()
        changed = False

        for cid, cur in list(blackboard.cursors.items()):
            if cur.state == CursorState.DOCKED and not immediate:
                continue
            ax, ay = self._anchor(cur.dock_slot, dock_anchor_fn)
            if immediate:
                default_name = (
                    "Auditor"
                    if cid == self._auditor_id
                    else _DEFAULT_SLOT_NAMES[cur.dock_slot % len(_DEFAULT_SLOT_NAMES)]
                )
                blackboard.update_cursor(
                    cid,
                    emit_event=False,
                    name=default_name,
                    state=CursorState.DOCKED,
                    x=ax,
                    y=ay,
                    target_x=ax,
                    target_y=ay,
                    status_text="Docked",
                    active_task_id=None,
                    is_clicking=False,
                )
            else:
                self._returning_since[cid] = now
                blackboard.update_cursor(
                    cid,
                    emit_event=False,
                    state=CursorState.RETURNING,
                    target_x=ax,
                    target_y=ay,
                    status_text="Returning to dock",
                    active_task_id=None,
                    is_clicking=False,
                )
            changed = True

        if changed or immediate:
            blackboard.emit_cursors()

    # -- Dedicated Auditor Cursor Slot -------------------------------------

    def activate_auditor(
        self,
        blackboard: Blackboard,
        *,
        status_text: str = "Auditing...",
        target_xy: tuple[float, float] | None = None,
        dock_anchor_fn: DockAnchorFn | None = None,
    ) -> CursorSnapshot:
        """Launch or move the dedicated Auditor cursor when visually inspecting."""
        self.ensure_dock_slots(blackboard, dock_anchor_fn, include_auditor=True, emit_event=False)
        cur = blackboard.cursors[self._auditor_id]
        self._idle_since.pop(self._auditor_id, None)
        self._returning_since.pop(self._auditor_id, None)

        tx, ty = target_xy if target_xy is not None else (self._screen_w * 0.5, self._screen_h * 0.18)
        was_docked = cur.state in (CursorState.DOCKED, CursorState.RETURNING)
        updates: dict[str, Any] = {
            "name": "Auditor",
            "role": CursorRole.AUDITOR,
            "state": CursorState.AUDITING,
            "target_x": float(tx),
            "target_y": float(ty),
            "status_text": status_text[:44],
            "is_clicking": False,
        }
        if was_docked:
            ax, ay = self._anchor(cur.dock_slot, dock_anchor_fn)
            updates["x"] = ax
            updates["y"] = ay
        else:
            updates["x"] = float(tx)
            updates["y"] = float(ty)

        updated = blackboard.update_cursor(self._auditor_id, emit_event=True, **updates)
        return updated or cur

    def retire_auditor(
        self,
        blackboard: Blackboard,
        *,
        dock_anchor_fn: DockAnchorFn | None = None,
        immediate: bool = False,
    ) -> None:
        """Swiftly glide the Auditor cursor back into its dock slot."""
        cur = blackboard.cursors.get(self._auditor_id)
        if cur is None or cur.state == CursorState.DOCKED:
            return
        ax, ay = self._anchor(cur.dock_slot, dock_anchor_fn)
        if immediate:
            self._returning_since.pop(self._auditor_id, None)
            blackboard.update_cursor(
                self._auditor_id,
                emit_event=True,
                state=CursorState.DOCKED,
                x=ax,
                y=ay,
                target_x=ax,
                target_y=ay,
                status_text="Watching",
            )
        else:
            self._returning_since[self._auditor_id] = time.time()
            blackboard.update_cursor(
                self._auditor_id,
                emit_event=True,
                state=CursorState.RETURNING,
                target_x=ax,
                target_y=ay,
                status_text="Audit complete",
            )


__all__ = [
    "CURSOR_PALETTE",
    "JEWEL_CURSOR_PALETTE",
    "DockAnchorFn",
    "ElasticCursorScaler",
    "infer_cursor_name",
]
