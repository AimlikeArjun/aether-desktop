"""Core Pydantic v2 data models and enums for Aether.

This module is the single source of truth imported across:
- aether.platform (capture, UIA, input, hooks, DWM, audio)
- aether.core     (orchestrator, planner, auditor, workers, key pool, blackboard)
- aether.experts  (expert pack registry and domain tools)
- aether.ui       (liquid glass dock, spotlight, multi-cursor overlay, bridge)
- aether.app      (application entrypoint)
"""

from __future__ import annotations

import time
from enum import Enum
from typing import Any, Literal
from uuid import uuid4

from pydantic import BaseModel, Field, field_validator


# ---------------------------------------------------------------------------
# Visual constants shared between core cursor allocator and UI renderer
# ---------------------------------------------------------------------------

CURSOR_PALETTE: tuple[str, ...] = (
    "#38BDF8",  # Slot 0 — Ice Cyan (Navigator / Primary)
    "#A78BFA",  # Slot 1 — Electric Violet
    "#34D399",  # Slot 2 — Mint Emerald
    "#FBBF24",  # Slot 3 — Warm Amber
    "#FB7185",  # Slot 4 — Rose Coral
    "#818CF8",  # Slot 5 — Soft Indigo
    "#2DD4BF",  # Slot 6 — Luminous Teal
    "#F472B6",  # Slot 7 — Orchid Pink
)


# ---------------------------------------------------------------------------
# Enums
# ---------------------------------------------------------------------------


class CursorState(str, Enum):
    """Lifecycle states for a visual Aether cursor."""

    DOCKED = "docked"
    LAUNCHING = "launching"
    MOVING = "moving"
    ACTING = "acting"
    WAITING = "waiting"
    AUDITING = "auditing"
    RETURNING = "returning"
    PAUSED = "paused"
    ERROR = "error"


class CursorRole(str, Enum):
    """Functional specialization of a cursor agent."""

    NAVIGATOR = "navigator"
    WORKER = "worker"
    SPECIALIST = "specialist"
    AUDITOR = "auditor"


class ExecutionChannel(str, Enum):
    """Execution path for a SubTask (0-token programmatic channels preferred)."""

    GUI_ARBITER = "gui_arbiter"
    UIA_DIRECT = "uia_direct"
    SHELL_FS = "shell_fs"
    FL_MIDI = "fl_midi"
    FL_PIANOROLL = "fl_pianoroll"
    AUDIO_LOOPBACK = "audio_loopback"
    BROWSER_CDP = "browser_cdp"


class ModelEffort(str, Enum):
    """Skydive-style AI thinking/model effort setting (decoupled from ActionPace)."""

    FAST = "fast"          # Flash-Lite, minimal thinking
    BALANCED = "balanced"  # Helium/Flash, low-to-medium thinking
    DEEP = "deep"          # Deep reasoning / recovery thinking


class ActionPace(str, Enum):
    """Skydive-style physical cursor & input cadence (decoupled from ModelEffort)."""

    DELIBERATE = "deliberate"  # Watchable glide & pauses for visual human audit
    SMOOTH = "smooth"          # Fluid, responsive everyday cadence
    TURBO = "turbo"            # Minimal artificial delay, fastest execution


class SpeedMode(str, Enum):
    """High-level UX preset combining ModelEffort and ActionPace."""

    DELIBERATE = "deliberate"
    BALANCED = "balanced"
    TURBO = "turbo"
    COACH = "coach"

    def to_decoupled(self) -> tuple[ModelEffort, ActionPace]:
        """Map preset SpeedMode to (ModelEffort, ActionPace)."""
        mapping: dict[SpeedMode, tuple[ModelEffort, ActionPace]] = {
            SpeedMode.DELIBERATE: (ModelEffort.BALANCED, ActionPace.DELIBERATE),
            SpeedMode.BALANCED: (ModelEffort.BALANCED, ActionPace.SMOOTH),
            SpeedMode.TURBO: (ModelEffort.FAST, ActionPace.TURBO),
            SpeedMode.COACH: (ModelEffort.BALANCED, ActionPace.DELIBERATE),
        }
        return mapping[self]


class TaskStatus(str, Enum):
    """Execution status of a SubTask node in the live task DAG."""

    PENDING = "pending"
    READY = "ready"
    RUNNING = "running"
    AUDIT_PENDING = "audit_pending"
    DONE = "done"
    FAILED = "failed"
    CANCELLED = "cancelled"


class RiskLevel(str, Enum):
    """Action risk classification; DESTRUCTIVE triggers a user review pause."""

    SAFE = "safe"
    MODERATE = "moderate"
    DESTRUCTIVE = "destructive"


# ---------------------------------------------------------------------------
# Literal Type Aliases
# ---------------------------------------------------------------------------

AnnotationKind = Literal["box", "arrow", "callout", "ring"]

ActionKind = Literal[
    "click",
    "double_click",
    "right_click",
    "drag",
    "move",
    "type_text",
    "hotkey",
    "key_press",
    "scroll",
    "wait",
    "tool_call",
    "complete",
    "replan",
]

AuditSeverity = Literal["ok", "warn", "fail", "block"]

SwarmEventKind = Literal[
    "cursor_update",
    "plan_update",
    "log",
    "annotation",
    "safety_prompt",
    "status_change",
    "error",
    "finished",
]


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------


def _clamp_norm_coord(value: Any) -> int | None:
    """Coerce numeric coordinate into the 0..999 normalized integer grid."""
    if value is None:
        return None
    coord = int(round(float(value)))
    return max(0, min(999, coord))


# ---------------------------------------------------------------------------
# Visual Overlay & Cursor Models
# ---------------------------------------------------------------------------


class CursorSnapshot(BaseModel):
    """Immutable-style snapshot of a single visual cursor for overlay & dock UI."""

    id: str
    name: str
    role: CursorRole = CursorRole.WORKER
    color_hex: str = CURSOR_PALETTE[0]
    state: CursorState = CursorState.DOCKED
    x: float = 0.0
    y: float = 0.0
    target_x: float = 0.0
    target_y: float = 0.0
    status_text: str = ""
    active_task_id: str | None = None
    dock_slot: int = Field(default=0, ge=0)
    is_clicking: bool = False
    ripple_ts: float = 0.0


class AnnotationMark(BaseModel):
    """Skydive-style click-through visual guidance mark rendered on the overlay."""

    id: str = Field(default_factory=lambda: uuid4().hex[:8])
    kind: AnnotationKind = "callout"
    x: float = 0.0
    y: float = 0.0
    w: float = 0.0
    h: float = 0.0
    text: str = ""
    color_hex: str = CURSOR_PALETTE[0]
    ttl_ms: int = Field(default=3000, ge=100, le=30000)


# ---------------------------------------------------------------------------
# Action & Grounding Models (0-999 Normalized Coordinate Grid)
# ---------------------------------------------------------------------------


class AtomicAction(BaseModel):
    """Single executable desktop or tool action emitted by a worker model."""

    action: ActionKind
    x: int | None = Field(default=None, ge=0, le=999)
    y: int | None = Field(default=None, ge=0, le=999)
    end_x: int | None = Field(default=None, ge=0, le=999)
    end_y: int | None = Field(default=None, ge=0, le=999)
    text: str | None = None
    keys: list[str] = Field(default_factory=list)
    scroll_delta: int | None = None
    duration_ms: int | None = Field(default=None, ge=0, le=30000)
    tool_name: str | None = None
    tool_args: dict[str, Any] = Field(default_factory=dict)
    risk_level: RiskLevel = RiskLevel.SAFE
    reason: str = ""
    target_label: str = ""

    @field_validator("x", "y", "end_x", "end_y", mode="before")
    @classmethod
    def _validate_norm_coords(cls, v: Any) -> int | None:
        return _clamp_norm_coord(v)


class ActionBatch(BaseModel):
    """Structured turn response from a CursorWorker vision/grounding call."""

    thought: str = ""
    actions: list[AtomicAction] = Field(default_factory=list)
    needs_replan: bool = False
    replan_reason: str | None = None
    annotation: AnnotationMark | None = None


# ---------------------------------------------------------------------------
# Live Blackboard Task DAG & Dynamic Graph Mutation Models
# ---------------------------------------------------------------------------


class SubTask(BaseModel):
    """Single unit of work in Aether's mutable task dependency graph."""

    id: str
    title: str
    description: str = ""
    role_hint: CursorRole = CursorRole.WORKER
    channel: ExecutionChannel = ExecutionChannel.GUI_ARBITER
    dependencies: list[str] = Field(default_factory=list)
    status: TaskStatus = TaskStatus.PENDING
    assigned_cursor_id: str | None = None
    expert_id: str | None = None
    result_summary: str = ""
    retries: int = Field(default=0, ge=0)
    max_retries: int = Field(default=2, ge=0, le=10)
    priority: int = 0


class TaskPlan(BaseModel):
    """Initial or full execution plan created by the SwarmPlanner."""

    goal: str
    summary: str = ""
    recommended_cursors: int = Field(default=1, ge=1, le=6)
    shared_context: dict[str, Any] = Field(default_factory=dict)
    tasks: list[SubTask] = Field(default_factory=list)

    @field_validator("recommended_cursors", mode="before")
    @classmethod
    def _clamp_recommended_cursors(cls, v: Any) -> int:
        return max(1, min(6, int(v)))


class GraphPatch(BaseModel):
    """Incremental live mutation applied to the blackboard without resetting done work."""

    add_tasks: list[SubTask] = Field(default_factory=list)
    update_tasks: list[SubTask] = Field(default_factory=list)
    cancel_task_ids: list[str] = Field(default_factory=list)
    context_updates: dict[str, Any] = Field(default_factory=dict)
    reason: str = ""


# ---------------------------------------------------------------------------
# Continuous Auditor & Safety Review Models
# ---------------------------------------------------------------------------


class AuditVerdict(BaseModel):
    """Output from pre-action safety gate or post-action visual/audio verification."""

    passed: bool
    severity: AuditSeverity = "ok"
    confidence: float = Field(default=1.0, ge=0.0, le=1.0)
    feedback: str = ""
    requires_replan: bool = False
    requires_user_approval: bool = False
    audio_metrics: dict[str, Any] | None = None

    @field_validator("confidence", mode="before")
    @classmethod
    def _clamp_confidence(cls, v: Any) -> float:
        return max(0.0, min(1.0, float(v)))


class SafetyPromptRequest(BaseModel):
    """Payload model for `SwarmEvent(kind='safety_prompt')` interactive approval."""

    request_id: str = Field(default_factory=lambda: uuid4().hex[:10])
    cursor_id: str
    task_id: str | None = None
    action: AtomicAction
    risk_level: RiskLevel = RiskLevel.DESTRUCTIVE
    summary: str
    verdict: AuditVerdict | None = None


# ---------------------------------------------------------------------------
# Perception: UIA & Screen Frame Models
# ---------------------------------------------------------------------------


class UIElementInfo(BaseModel):
    """Zero-token accessibility node extracted from Windows UI Automation."""

    name: str = ""
    control_type: str = ""
    automation_id: str = ""
    rect: tuple[int, int, int, int]  # (left, top, right, bottom) physical pixels
    norm_x: int = Field(ge=0, le=999)
    norm_y: int = Field(ge=0, le=999)
    is_enabled: bool = True

    @field_validator("norm_x", "norm_y", mode="before")
    @classmethod
    def _clamp_ui_coords(cls, v: Any) -> int:
        val = _clamp_norm_coord(v)
        return 0 if val is None else val


class ScreenFrame(BaseModel):
    """Captured desktop frame with optional batched UIA tree and diff telemetry."""

    width: int = Field(gt=0)
    height: int = Field(gt=0)
    monitor_left: int = 0
    monitor_top: int = 0
    jpeg_bytes: bytes = b""
    frame_hash: str = ""
    diff_ratio: float = Field(default=0.0, ge=0.0, le=1.0)
    active_window_title: str = ""
    active_process_name: str = ""
    uia_elements: list[UIElementInfo] = Field(default_factory=list)
    timestamp: float = Field(default_factory=time.time)

    def denormalize(self, norm_x: int, norm_y: int) -> tuple[int, int]:
        """Convert 0..999 normalized coordinates to physical desktop pixels."""
        nx = max(0, min(999, int(norm_x)))
        ny = max(0, min(999, int(norm_y)))
        px = self.monitor_left + int(round((nx / 999.0) * max(self.width - 1, 1)))
        py = self.monitor_top + int(round((ny / 999.0) * max(self.height - 1, 1)))
        return px, py

    def normalize(self, px: int, py: int) -> tuple[int, int]:
        """Convert physical desktop pixels to 0..999 normalized grid coordinates."""
        nx = int(round(((px - self.monitor_left) / max(self.width - 1, 1)) * 999.0))
        ny = int(round(((py - self.monitor_top) / max(self.height - 1, 1)) * 999.0))
        return max(0, min(999, nx)), max(0, min(999, ny))

    def format_uia_compact(self, limit: int = 80) -> str:
        """Render a compact zero-vision-token UIA table for LLM prompts."""
        if not self.uia_elements:
            return "(no UIA elements captured)"
        lines: list[str] = []
        for idx, el in enumerate(self.uia_elements[:limit], start=1):
            label = el.name or el.automation_id or "<unnamed>"
            aid = f" id={el.automation_id}" if el.automation_id else ""
            lines.append(
                f"#{idx} [{el.control_type}] \"{label}\"{aid} @({el.norm_x},{el.norm_y})"
            )
        return "\n".join(lines)


# ---------------------------------------------------------------------------
# Expert Pack & Swarm Event Bus Models
# ---------------------------------------------------------------------------


class ExpertPackInfo(BaseModel):
    """Metadata, domain knowledge, shortcuts, and optional tools for an Expert Pack."""

    id: str
    name: str
    description: str = ""
    process_matchers: list[str] = Field(default_factory=list)
    window_matchers: list[str] = Field(default_factory=list)
    prompt_keywords: list[str] = Field(default_factory=list)
    enabled: bool = True
    path: str = ""
    shortcuts: dict[str, str] = Field(default_factory=dict)
    knowledge_text: str = ""
    auditor_rubric: str = ""
    tools_module: str | None = None


class SwarmEvent(BaseModel):
    """Structured event emitted from the asyncio SwarmOrchestrator to the Qt UI."""

    kind: SwarmEventKind
    payload: dict[str, Any] = Field(default_factory=dict)
    timestamp: float = Field(default_factory=time.time)


__all__ = [
    "CURSOR_PALETTE",
    "ActionBatch",
    "ActionKind",
    "ActionPace",
    "AnnotationKind",
    "AnnotationMark",
    "AtomicAction",
    "AuditSeverity",
    "AuditVerdict",
    "CursorRole",
    "CursorSnapshot",
    "CursorState",
    "ExecutionChannel",
    "ExpertPackInfo",
    "GraphPatch",
    "ModelEffort",
    "RiskLevel",
    "SafetyPromptRequest",
    "ScreenFrame",
    "SpeedMode",
    "SubTask",
    "SwarmEvent",
    "SwarmEventKind",
    "TaskPlan",
    "TaskStatus",
    "UIElementInfo",
]
