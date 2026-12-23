"""Pooled multi-project Google AI Studio Gemini client with 429 waterfall failover.

Implements Aether's late-2026 zero-dollar Free-Tier strategy:
- Multi-project API key round-robin with 2D `(key_slot, model_id)` quota tracking.
- Instant 0 ms failover + exponential backoff on HTTP 429 / RESOURCE_EXHAUSTED
  (distinguishing PerMinute cooldowns from PerDay Pacific-midnight exhaustion).
- Automatic cross-model waterfall fallback per role:
  - Worker:  gemini-3.5-flash-lite -> gemini-3.1-flash-lite
  - Planner: gemini-helium -> gemini-4-hydrogen -> gemini-3.8-flash -> gemini-3.6-flash
  - Auditor: gemini-decision-2 -> gemini-decision-1 -> gemini-3.5-flash-lite
- Strict Pydantic structured JSON output with Gemini-safe schema adapters (no open
  `dict[str, Any]` wire fields that trigger Gemini 400 schema errors).
- Optional `use_native_computer_use` toggle for Tier-1 paid keys.
- Lazy `google.genai` import so Aether boots & unit-tests cleanly on any machine.
- Strict credential hygiene: raw API keys are NEVER logged or printed.
"""

from __future__ import annotations

import asyncio
import json
import logging
import random
import re
import time
from collections import deque
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from typing import Any, Literal, TypeVar

from pydantic import BaseModel, Field

from aether.config import (
    DEFAULT_AUDITOR_MODELS,
    DEFAULT_PLANNER_MODELS,
    DEFAULT_WORKER_MODELS,
    AetherConfig,
    ApiKeyEntry,
    mask_key,
)
from aether.models import (
    ActionBatch,
    ActionKind,
    AnnotationMark,
    AtomicAction,
    AuditSeverity,
    AuditVerdict,
    CursorRole,
    ExecutionChannel,
    GraphPatch,
    ModelEffort,
    RiskLevel,
    SubTask,
    TaskPlan,
    TaskStatus,
)

logger = logging.getLogger(__name__)

T = TypeVar("T", bound=BaseModel)
RoleKind = Literal["worker", "planner", "auditor"]
MediaResolution = Literal["low", "medium", "high", "ultra_high"]


# ---------------------------------------------------------------------------
# Exceptions
# ---------------------------------------------------------------------------


class GeminiPoolError(RuntimeError):
    """Base error raised by GeminiKeyPool."""


class GeminiSDKMissingError(GeminiPoolError):
    """Raised when `google-genai` is not installed in the active Python env."""


class NoApiKeysConfiguredError(GeminiPoolError):
    """Raised when no enabled Google AI Studio API keys are configured."""


class AllKeysExhaustedError(GeminiPoolError):
    """Raised when all (project_key, model) pairs are cooling down or exhausted."""


# ---------------------------------------------------------------------------
# Gemini-Safe Wire Schemas (avoid empty `object` dicts rejected by Gemini API)
# ---------------------------------------------------------------------------


class _WireAtomicAction(BaseModel):
    action: ActionKind
    x: int | None = None
    y: int | None = None
    end_x: int | None = None
    end_y: int | None = None
    text: str | None = None
    keys: list[str] = Field(default_factory=list)
    scroll_delta: int | None = None
    duration_ms: int | None = None
    tool_name: str | None = None
    tool_args_json: str = "{}"
    risk_level: RiskLevel = RiskLevel.SAFE
    reason: str = ""
    target_label: str = ""

    def to_domain(self) -> AtomicAction:
        return AtomicAction(
            action=self.action,
            x=self.x,
            y=self.y,
            end_x=self.end_x,
            end_y=self.end_y,
            text=self.text,
            keys=self.keys,
            scroll_delta=self.scroll_delta,
            duration_ms=self.duration_ms,
            tool_name=self.tool_name,
            tool_args=_safe_json_dict(self.tool_args_json),
            risk_level=self.risk_level,
            reason=self.reason,
            target_label=self.target_label,
        )


class _WireAnnotationMark(BaseModel):
    kind: Literal["box", "arrow", "callout", "ring"] = "callout"
    x: float = 0.0
    y: float = 0.0
    w: float = 0.0
    h: float = 0.0
    text: str = ""
    color_hex: str = "#38BDF8"
    ttl_ms: int = 3000

    def to_domain(self) -> AnnotationMark:
        return AnnotationMark(
            kind=self.kind,
            x=self.x,
            y=self.y,
            w=self.w,
            h=self.h,
            text=self.text,
            color_hex=self.color_hex,
            ttl_ms=max(100, min(30000, self.ttl_ms)),
        )


class _WireActionBatch(BaseModel):
    thought: str = ""
    actions: list[_WireAtomicAction] = Field(default_factory=list)
    needs_replan: bool = False
    replan_reason: str | None = None
    annotation: _WireAnnotationMark | None = None

    def to_domain(self) -> ActionBatch:
        return ActionBatch(
            thought=self.thought,
            actions=[a.to_domain() for a in self.actions],
            needs_replan=self.needs_replan,
            replan_reason=self.replan_reason,
            annotation=self.annotation.to_domain() if self.annotation else None,
        )


class _WireSubTask(BaseModel):
    id: str
    title: str
    description: str = ""
    role_hint: CursorRole = CursorRole.WORKER
    channel: ExecutionChannel = ExecutionChannel.GUI_ARBITER
    dependencies: list[str] = Field(default_factory=list)
    expert_id: str | None = None
    priority: int = 0
    max_retries: int = 2

    def to_domain(self) -> SubTask:
        return SubTask(
            id=self.id,
            title=self.title,
            description=self.description,
            role_hint=self.role_hint,
            channel=self.channel,
            dependencies=list(self.dependencies),
            status=TaskStatus.PENDING,
            expert_id=self.expert_id,
            priority=self.priority,
            max_retries=max(0, min(10, self.max_retries)),
        )


class _WireTaskPlan(BaseModel):
    goal: str
    summary: str = ""
    recommended_cursors: int = 1
    shared_context_json: str = "{}"
    tasks: list[_WireSubTask] = Field(default_factory=list)

    def to_domain(self) -> TaskPlan:
        return TaskPlan(
            goal=self.goal,
            summary=self.summary,
            recommended_cursors=self.recommended_cursors,
            shared_context=_safe_json_dict(self.shared_context_json),
            tasks=[t.to_domain() for t in self.tasks],
        )


class _WireGraphPatch(BaseModel):
    add_tasks: list[_WireSubTask] = Field(default_factory=list)
    update_tasks: list[_WireSubTask] = Field(default_factory=list)
    cancel_task_ids: list[str] = Field(default_factory=list)
    context_updates_json: str = "{}"
    reason: str = ""

    def to_domain(self) -> GraphPatch:
        return GraphPatch(
            add_tasks=[t.to_domain() for t in self.add_tasks],
            update_tasks=[t.to_domain() for t in self.update_tasks],
            cancel_task_ids=list(self.cancel_task_ids),
            context_updates=_safe_json_dict(self.context_updates_json),
            reason=self.reason,
        )


class _WireAuditVerdict(BaseModel):
    passed: bool
    severity: AuditSeverity = "ok"
    confidence: float = 1.0
    feedback: str = ""
    requires_replan: bool = False
    requires_user_approval: bool = False

    def to_domain(self) -> AuditVerdict:
        return AuditVerdict(
            passed=self.passed,
            severity=self.severity,
            confidence=self.confidence,
            feedback=self.feedback,
            requires_replan=self.requires_replan,
            requires_user_approval=self.requires_user_approval,
        )


_WIRE_ADAPTERS: dict[type[BaseModel], type[BaseModel]] = {
    ActionBatch: _WireActionBatch,
    TaskPlan: _WireTaskPlan,
    GraphPatch: _WireGraphPatch,
    AuditVerdict: _WireAuditVerdict,
}


def _safe_json_dict(raw: str | dict[str, Any] | None) -> dict[str, Any]:
    if isinstance(raw, dict):
        return raw
    if not raw or not isinstance(raw, str):
        return {}
    cleaned = raw.strip()
    if not cleaned:
        return {}
    try:
        parsed = json.loads(cleaned)
        return parsed if isinstance(parsed, dict) else {"value": parsed}
    except json.JSONDecodeError:
        return {}


def _strip_json_fences(text: str) -> str:
    cleaned = (text or "").strip()
    if cleaned.startswith("```"):
        cleaned = re.sub(r"^```(?:json)?\s*", "", cleaned, flags=re.IGNORECASE)
        cleaned = re.sub(r"\s*```$", "", cleaned)
    return cleaned.strip()


def _next_pacific_midnight_ts(now_ts: float | None = None) -> float:
    """Compute next midnight Pacific Time (UTC-8 standard approximation)."""
    now = datetime.fromtimestamp(now_ts if now_ts is not None else time.time(), tz=timezone.utc)
    pacific_offset = timezone(timedelta(hours=-8))
    now_pt = now.astimezone(pacific_offset)
    next_midnight = (now_pt + timedelta(days=1)).replace(
        hour=0, minute=0, second=0, microsecond=0
    )
    return next_midnight.timestamp()


# ---------------------------------------------------------------------------
# Quota Telemetry State
# ---------------------------------------------------------------------------


@dataclass
class KeyModelQuotaState:
    """Per-(api_key, model_id) sliding-window quota and backoff state."""

    rpm_timestamps: deque[float] = field(default_factory=deque)
    token_events: deque[tuple[float, int]] = field(default_factory=deque)
    strikes: int = 0
    cooldown_until: float = 0.0
    exhausted_until: float = 0.0
    total_requests: int = 0
    total_errors: int = 0
    total_tokens: int = 0
    rpd_count: int = 0
    rpd_reset_ts: float = field(default_factory=_next_pacific_midnight_ts)

    def prune(self, now: float) -> None:
        cutoff = now - 60.0
        while self.rpm_timestamps and self.rpm_timestamps[0] < cutoff:
            self.rpm_timestamps.popleft()
        while self.token_events and self.token_events[0][0] < cutoff:
            self.token_events.popleft()
        if now >= self.rpd_reset_ts:
            self.rpd_count = 0
            self.rpd_reset_ts = _next_pacific_midnight_ts(now)
        if now >= self.exhausted_until and self.exhausted_until > 0:
            self.exhausted_until = 0.0

    def is_available(self, now: float) -> bool:
        self.prune(now)
        return now >= self.cooldown_until and now >= self.exhausted_until

    def rpm_current(self, now: float) -> int:
        self.prune(now)
        return len(self.rpm_timestamps)

    def tpm_current(self, now: float) -> int:
        self.prune(now)
        return sum(tok for _, tok in self.token_events)


# ---------------------------------------------------------------------------
# Lazy SDK Loader
# ---------------------------------------------------------------------------


def _import_genai() -> tuple[Any, Any]:
    """Lazily import `google.genai` and `google.genai.types`."""
    try:
        from google import genai  # type: ignore[import-untyped]
        from google.genai import types  # type: ignore[import-untyped]

        return genai, types
    except ImportError as exc:
        raise GeminiSDKMissingError(
            "The official `google-genai` package is not installed. "
            "Install it with: pip install \"google-genai[aiohttp]>=2.7.0\""
        ) from exc


def _effort_to_thinking_level(effort: ModelEffort, role: RoleKind) -> str:
    """Map Aether's ModelEffort + role into Gemini 3/4 `thinking_level` hints."""
    if role == "worker":
        if effort == ModelEffort.FAST:
            return "minimal"
        if effort == ModelEffort.BALANCED:
            return "low"
        return "medium"
    if role == "planner":
        if effort == ModelEffort.FAST:
            return "low"
        if effort == ModelEffort.BALANCED:
            return "medium"
        return "high"
    # auditor
    return "minimal" if effort != ModelEffort.DEEP else "low"


def _is_rate_limit_error(exc: Exception) -> tuple[bool, bool, float | None]:
    """Inspect an exception to determine (is_429, is_per_day, retry_after_s)."""
    msg = str(exc)
    lower = msg.lower()
    code = getattr(exc, "code", None) or getattr(exc, "status_code", None)
    is_429 = (
        code == 429
        or "429" in msg
        or "resource_exhausted" in lower
        or "quota" in lower
        or "rate limit" in lower
    )
    if not is_429:
        return False, False, None

    is_per_day = any(
        marker in lower
        for marker in ("perday", "per_day", "daily", "rpd", "requests per day")
    )
    retry_after: float | None = None
    match = re.search(r"retry(?:\s+in|\s+after|delay)[^0-9]*([0-9]+(?:\.[0-9]+)?)\s*s", lower)
    if match:
        try:
            retry_after = float(match.group(1))
        except ValueError:
            retry_after = None
    return True, is_per_day, retry_after


def _is_model_unavailable_error(exc: Exception) -> bool:
    """True if a model ID returned 404/NOT_FOUND or unsupported in this project."""
    msg = str(exc).lower()
    code = getattr(exc, "code", None) or getattr(exc, "status_code", None)
    return (
        code in (400, 403, 404)
        and any(
            marker in msg
            for marker in (
                "not found",
                "is not supported",
                "model not found",
                "unknown model",
                "does not exist",
                "permission_denied",
                "not available",
            )
        )
    )


# ---------------------------------------------------------------------------
# GeminiKeyPool
# ---------------------------------------------------------------------------


class GeminiKeyPool:
    """Multi-project Gemini API key pool, waterfall router, and async client.

    Satisfies both `GeminiKeyPool` (core brief) and `KeyPool` / `GeminiClient`
    contracts in `ARCHITECTURE.md`.
    """

    def __init__(self, config: AetherConfig) -> None:
        self._config: AetherConfig = config
        self._states: dict[tuple[str, str], KeyModelQuotaState] = {}
        self._clients: dict[str, Any] = {}
        self._rr_index: int = 0
        self._lock = asyncio.Lock()

    # -- Configuration -----------------------------------------------------

    @property
    def config(self) -> AetherConfig:
        return self._config

    def update_config(self, config: AetherConfig) -> None:
        """Hot-reload configuration and prune stale cached SDK clients."""
        self._config = config
        active_keys = {entry.key for entry in config.active_api_keys()}
        stale = [k for k in self._clients if k not in active_keys]
        for key in stale:
            client = self._clients.pop(key, None)
            self._close_client_silently(client)

    def has_keys(self) -> bool:
        return self._config.has_api_keys()

    def models_for_role(self, role: RoleKind) -> list[str]:
        if role == "worker":
            return list(self._config.worker_models or DEFAULT_WORKER_MODELS)
        if role == "planner":
            return list(self._config.planner_models or DEFAULT_PLANNER_MODELS)
        return list(self._config.auditor_models or DEFAULT_AUDITOR_MODELS)

    # -- 2D Quota Tracking & Selection -------------------------------------

    def _slot_key(self, entry: ApiKeyEntry, model: str) -> tuple[str, str]:
        return (entry.key, model)

    def _state(self, entry: ApiKeyEntry, model: str) -> KeyModelQuotaState:
        key = self._slot_key(entry, model)
        state = self._states.get(key)
        if state is None:
            state = KeyModelQuotaState()
            self._states[key] = state
        return state

    def acquire(self, model_candidates: list[str]) -> tuple[ApiKeyEntry, str]:
        """Select the best available `(ApiKeyEntry, model_id)` using waterfall + RR.

        Iterates `model_candidates` in priority order; for each model, rotates
        round-robin across enabled API keys and picks the healthiest available key
        (lowest current RPM among non-cooling keys).
        """
        entries = self._config.active_api_keys()
        if not entries:
            raise NoApiKeysConfiguredError(
                "No active Google AI Studio API keys configured. "
                "Open Settings -> Gemini Keys to add 1-5 free API keys "
                "(ideally from separate GCP projects to multiply free-tier quota)."
            )
        if not model_candidates:
            raise GeminiPoolError("No Gemini model candidates provided.")

        now = time.time()
        n = len(entries)
        earliest_ready: float | None = None

        for model in model_candidates:
            available: list[tuple[int, int, ApiKeyEntry]] = []
            for offset in range(n):
                idx = (self._rr_index + offset) % n
                entry = entries[idx]
                st = self._state(entry, model)
                if st.is_available(now):
                    available.append((st.rpm_current(now), offset, entry))
                else:
                    until = max(st.cooldown_until, st.exhausted_until)
                    if earliest_ready is None or until < earliest_ready:
                        earliest_ready = until

            if available:
                # Prefer lowest RPM, tie-breaking by round-robin order
                available.sort(key=lambda item: (item[0], item[1]))
                chosen_entry = available[0][2]
                self._rr_index = (self._rr_index + 1) % n
                return chosen_entry, model

        wait_s = max(1, int(round((earliest_ready or (now + 15.0)) - now)))
        raise AllKeysExhaustedError(
            f"All configured Gemini keys & waterfall models ({', '.join(model_candidates)}) "
            f"are currently rate-limited. Next slot opens in ~{wait_s}s. "
            "Tip: add free keys from separate GCP projects to multiply RPM/RPD."
        )

    def report_success(self, entry: ApiKeyEntry, model: str, tokens: int = 0) -> None:
        now = time.time()
        st = self._state(entry, model)
        st.prune(now)
        st.strikes = 0
        st.cooldown_until = 0.0
        st.rpm_timestamps.append(now)
        st.rpd_count += 1
        st.total_requests += 1
        if tokens > 0:
            st.token_events.append((now, tokens))
            st.total_tokens += tokens

    def report_rate_limit(
        self,
        entry: ApiKeyEntry,
        model: str,
        *,
        per_day: bool = False,
        retry_after_s: float | None = None,
    ) -> None:
        now = time.time()
        st = self._state(entry, model)
        st.prune(now)
        st.total_errors += 1
        st.strikes += 1

        if per_day:
            st.exhausted_until = _next_pacific_midnight_ts(now)
            logger.warning(
                "Gemini RPD exhausted for %s (%s) on %s; failing over until Pacific midnight.",
                entry.label,
                entry.masked(),
                model,
            )
        else:
            base = 15.0 * (2 ** min(st.strikes - 1, 3))
            jitter = random.uniform(0.25, 3.0)
            backoff = min(65.0, max(retry_after_s or 0.0, base + jitter))
            st.cooldown_until = now + backoff
            logger.warning(
                "Gemini 429 cooldown %.1fs for %s (%s) on %s (strike %d); failing over.",
                backoff,
                entry.label,
                entry.masked(),
                model,
                st.strikes,
            )

    def report_model_unavailable(self, entry: ApiKeyEntry, model: str) -> None:
        """Temporarily sideline an unavailable/404 model for this key."""
        now = time.time()
        st = self._state(entry, model)
        st.total_errors += 1
        st.cooldown_until = now + 300.0
        logger.info(
            "Model %s unavailable for %s (%s); skipping for 5m.",
            model,
            entry.label,
            entry.masked(),
        )

    def get_quota_summary(self) -> dict[str, Any]:
        """Return safe, redacted quota telemetry for UI HUD and diagnostics."""
        now = time.time()
        entries = self._config.active_api_keys()
        per_key: list[dict[str, Any]] = []
        total_rpm = 0
        total_rpd = 0
        total_tokens = 0

        for entry in entries:
            models_info: dict[str, Any] = {}
            for (k, model), st in self._states.items():
                if k != entry.key:
                    continue
                st.prune(now)
                rpm = st.rpm_current(now)
                tpm = st.tpm_current(now)
                total_rpm += rpm
                total_rpd += st.rpd_count
                total_tokens += st.total_tokens
                status = "ready"
                if now < st.exhausted_until:
                    status = "rpd_exhausted"
                elif now < st.cooldown_until:
                    status = f"cooldown_{int(st.cooldown_until - now)}s"
                models_info[model] = {
                    "status": status,
                    "rpm": rpm,
                    "tpm": tpm,
                    "rpd": st.rpd_count,
                    "total_requests": st.total_requests,
                    "total_errors": st.total_errors,
                }
            per_key.append(
                {
                    "label": entry.label,
                    "masked_key": entry.masked(),
                    "project_hint": entry.project_hint,
                    "models": models_info,
                }
            )

        return {
            "active_keys": len(entries),
            "total_rpm": total_rpm,
            "total_rpd": total_rpd,
            "total_tokens": total_tokens,
            "keys": per_key,
        }

    # -- SDK Client Construction & Request Helpers -------------------------

    def _get_client(self, api_key: str) -> Any:
        client = self._clients.get(api_key)
        if client is None:
            genai, _ = _import_genai()
            client = genai.Client(api_key=api_key)
            self._clients[api_key] = client
        return client

    @staticmethod
    def _close_client_silently(client: Any) -> None:
        if client is None:
            return
        close_fn = getattr(client, "close", None)
        if callable(close_fn):
            try:
                close_fn()
            except Exception:
                pass

    def _build_parts(
        self,
        types: Any,
        *,
        prompt: str,
        image_bytes: bytes | None = None,
        extra_images: list[tuple[str, bytes]] | None = None,
        media_resolution: MediaResolution = "medium",
        audio_bytes: bytes | None = None,
        audio_mime: str = "audio/wav",
    ) -> list[Any]:
        parts: list[Any] = []

        def _make_blob_part(data: bytes, mime_type: str, res: MediaResolution | None) -> Any:
            if hasattr(types.Part, "from_bytes"):
                kwargs: dict[str, Any] = {"data": data, "mime_type": mime_type}
                if res is not None:
                    # Attach media_resolution when supported by google-genai 2.x
                    res_enum = getattr(types, "MediaResolution", None)
                    res_value: Any = res
                    if res_enum is not None:
                        mapping = {
                            "low": getattr(res_enum, "MEDIA_RESOLUTION_LOW", res),
                            "medium": getattr(res_enum, "MEDIA_RESOLUTION_MEDIUM", res),
                            "high": getattr(res_enum, "MEDIA_RESOLUTION_HIGH", res),
                            "ultra_high": getattr(res_enum, "MEDIA_RESOLUTION_ULTRA_HIGH", res),
                        }
                        res_value = mapping.get(res, res)
                    try:
                        return types.Part.from_bytes(
                            data=data,
                            mime_type=mime_type,
                            media_resolution=res_value,
                        )
                    except TypeError:
                        return types.Part.from_bytes(**kwargs)
                return types.Part.from_bytes(**kwargs)
            return {"inline_data": {"mime_type": mime_type, "data": data}}

        if image_bytes:
            parts.append(_make_blob_part(image_bytes, "image/jpeg", media_resolution))

        if extra_images:
            for label, img_data in extra_images:
                if label:
                    parts.append(label)
                if img_data:
                    parts.append(_make_blob_part(img_data, "image/jpeg", media_resolution))

        if audio_bytes:
            parts.append(_make_blob_part(audio_bytes, audio_mime, None))

        parts.append(prompt)
        return parts

    def _build_config(
        self,
        types: Any,
        *,
        role: RoleKind,
        model: str,
        system_instruction: str,
        wire_schema: type[BaseModel] | None,
        effort: ModelEffort,
        media_resolution: MediaResolution,
        use_native_computer_use: bool,
    ) -> Any:
        cfg_kwargs: dict[str, Any] = {}
        if system_instruction:
            cfg_kwargs["system_instruction"] = system_instruction

        if wire_schema is not None and not use_native_computer_use:
            cfg_kwargs["response_mime_type"] = "application/json"
            cfg_kwargs["response_schema"] = wire_schema

        # Temperature tuned for deterministic GUI grounding & planning
        cfg_kwargs["temperature"] = 0.15 if role in ("worker", "auditor") else 0.3

        # Media resolution at config level as graceful fallback when Part ignores it
        res_enum = getattr(types, "MediaResolution", None)
        if res_enum is not None:
            res_map = {
                "low": getattr(res_enum, "MEDIA_RESOLUTION_LOW", None),
                "medium": getattr(res_enum, "MEDIA_RESOLUTION_MEDIUM", None),
                "high": getattr(res_enum, "MEDIA_RESOLUTION_HIGH", None),
                "ultra_high": getattr(res_enum, "MEDIA_RESOLUTION_ULTRA_HIGH", None),
            }
            if res_map.get(media_resolution) is not None:
                cfg_kwargs["media_resolution"] = res_map[media_resolution]

        # Thinking level (Gemini 3/4 models; skipped on decision models)
        if not model.startswith("gemini-decision"):
            thinking_level = _effort_to_thinking_level(effort, role)
            thinking_cls = getattr(types, "ThinkingConfig", None)
            if thinking_cls is not None:
                try:
                    cfg_kwargs["thinking_config"] = thinking_cls(
                        thinking_level=thinking_level
                    )
                except TypeError:
                    # Older SDKs use thinking_budget
                    budget_map = {"minimal": 0, "low": 256, "medium": 1024, "high": 4096}
                    try:
                        cfg_kwargs["thinking_config"] = thinking_cls(
                            thinking_budget=budget_map.get(thinking_level, 256)
                        )
                    except TypeError:
                        pass

        # Paid Tier-1 optional native Computer Use tool
        if use_native_computer_use and role == "worker":
            computer_use_cls = getattr(types, "ComputerUse", None)
            tool_cls = getattr(types, "Tool", None)
            if computer_use_cls is not None and tool_cls is not None:
                try:
                    cfg_kwargs["tools"] = [
                        tool_cls(computer_use=computer_use_cls(environment="ENVIRONMENT_DESKTOP"))
                    ]
                except TypeError:
                    try:
                        cfg_kwargs["tools"] = [
                            tool_cls(computer_use=computer_use_cls())
                        ]
                    except Exception:
                        pass

        try:
            return types.GenerateContentConfig(**cfg_kwargs)
        except TypeError:
            # Strip optional fields if SDK version differs
            for optional_key in ("thinking_config", "media_resolution", "tools"):
                cfg_kwargs.pop(optional_key, None)
            return types.GenerateContentConfig(**cfg_kwargs)

    async def _invoke_model(
        self,
        client: Any,
        model: str,
        contents: list[Any],
        config_obj: Any,
    ) -> Any:
        """Invoke google-genai async (`client.aio`) with thread fallback."""
        aio_client = getattr(client, "aio", None)
        if aio_client is not None and hasattr(aio_client, "models"):
            return await aio_client.models.generate_content(
                model=model,
                contents=contents,
                config=config_obj,
            )
        return await asyncio.to_thread(
            client.models.generate_content,
            model=model,
            contents=contents,
            config=config_obj,
        )

    @staticmethod
    def _extract_tokens(response: Any) -> int:
        usage = getattr(response, "usage_metadata", None)
        if usage is None:
            return 0
        total = getattr(usage, "total_token_count", None)
        if isinstance(total, int):
            return total
        prompt_t = getattr(usage, "prompt_token_count", 0) or 0
        cand_t = getattr(usage, "candidates_token_count", 0) or 0
        return int(prompt_t) + int(cand_t)

    @staticmethod
    def _parse_response(
        response: Any,
        target_schema: type[T],
        wire_schema: type[BaseModel],
    ) -> T:
        """Parse Gemini response into domain Pydantic model."""
        parsed = getattr(response, "parsed", None)
        if parsed is not None:
            if isinstance(parsed, target_schema):
                return parsed
            if isinstance(parsed, wire_schema) and hasattr(parsed, "to_domain"):
                return parsed.to_domain()  # type: ignore[return-value]
            if isinstance(parsed, dict):
                if wire_schema is not target_schema and hasattr(wire_schema, "to_domain"):
                    return wire_schema.model_validate(parsed).to_domain()  # type: ignore[return-value]
                return target_schema.model_validate(parsed)

        raw_text = getattr(response, "text", None) or ""
        if not raw_text:
            # Try candidates -> content -> parts fallback
            candidates = getattr(response, "candidates", None) or []
            for cand in candidates:
                content = getattr(cand, "content", None)
                parts = getattr(content, "parts", None) or []
                for part in parts:
                    txt = getattr(part, "text", None)
                    if txt:
                        raw_text += txt

        cleaned = _strip_json_fences(raw_text)
        if not cleaned:
            raise GeminiPoolError("Gemini returned an empty response body.")

        if wire_schema is not target_schema and hasattr(wire_schema, "to_domain"):
            try:
                wire_obj = wire_schema.model_validate_json(cleaned)
                return wire_obj.to_domain()  # type: ignore[return-value]
            except Exception:
                # Fallback in case model returned domain field names directly
                return target_schema.model_validate_json(cleaned)

        return target_schema.model_validate_json(cleaned)

    # -- Public Async Generation APIs --------------------------------------

    async def generate_json(
        self,
        *,
        role: RoleKind,
        prompt: str,
        schema: type[T],
        system_instruction: str = "",
        image_bytes: bytes | None = None,
        extra_images: list[tuple[str, bytes]] | None = None,
        media_resolution: MediaResolution = "medium",
        audio_bytes: bytes | None = None,
        audio_mime: str = "audio/wav",
        effort: ModelEffort | None = None,
        use_native_computer_use: bool | None = None,
    ) -> T:
        """Execute a structured JSON multimodal Gemini call with full failover."""
        _, types = _import_genai()
        candidates = self.models_for_role(role)
        eff = effort or self._config.model_effort
        native_cu = (
            self._config.use_native_computer_use
            if use_native_computer_use is None
            else use_native_computer_use
        )
        wire_schema = _WIRE_ADAPTERS.get(schema, schema)
        contents = self._build_parts(
            types,
            prompt=prompt,
            image_bytes=image_bytes,
            extra_images=extra_images,
            media_resolution=media_resolution,
            audio_bytes=audio_bytes,
            audio_mime=audio_mime,
        )

        max_attempts = max(2, len(self._config.active_api_keys()) * len(candidates))
        last_exc: Exception | None = None

        for _ in range(max_attempts):
            async with self._lock:
                entry, model = self.acquire(candidates)

            client = self._get_client(entry.key)
            cfg_obj = self._build_config(
                types,
                role=role,
                model=model,
                system_instruction=system_instruction,
                wire_schema=wire_schema,
                effort=eff,
                media_resolution=media_resolution,
                use_native_computer_use=native_cu,
            )

            try:
                response = await self._invoke_model(client, model, contents, cfg_obj)
                tokens = self._extract_tokens(response)
                result = self._parse_response(response, schema, wire_schema)
                async with self._lock:
                    self.report_success(entry, model, tokens=tokens)
                return result
            except Exception as exc:
                last_exc = exc
                is_429, is_per_day, retry_after = _is_rate_limit_error(exc)
                if is_429:
                    async with self._lock:
                        self.report_rate_limit(
                            entry, model, per_day=is_per_day, retry_after_s=retry_after
                        )
                    continue
                if _is_model_unavailable_error(exc):
                    async with self._lock:
                        self.report_model_unavailable(entry, model)
                    continue
                # Non-quota error: log safely without leaking raw key and propagate
                logger.warning(
                    "Gemini call error on %s (%s) model=%s: %s",
                    entry.label,
                    entry.masked(),
                    model,
                    type(exc).__name__,
                )
                raise GeminiPoolError(
                    f"Gemini request failed on {model}: {exc}"
                ) from exc

        raise AllKeysExhaustedError(
            f"All Gemini fallback attempts failed for role={role}. Last error: {last_exc}"
        )

    async def audit_decision(
        self,
        *,
        prompt: str,
        before_jpeg: bytes | None = None,
        after_jpeg: bytes | None = None,
        audio_bytes: bytes | None = None,
        audio_mime: str = "audio/wav",
        effort: ModelEffort | None = None,
    ) -> AuditVerdict:
        """Fast multimodal verification/safety check via Auditor model waterfall."""
        extra_images: list[tuple[str, bytes]] = []
        primary_img = after_jpeg
        if before_jpeg and after_jpeg:
            primary_img = before_jpeg
            extra_images.append(("AFTER action screenshot:", after_jpeg))
        elif before_jpeg and not after_jpeg:
            primary_img = before_jpeg

        system_instruction = (
            "You are Aether's ultra-fast Continuous Auditor & Safety Gate. "
            "Evaluate the provided desktop evidence objectively. "
            "Return strict JSON matching the AuditVerdict schema: "
            "passed (bool), severity ('ok'|'warn'|'fail'|'block'), "
            "confidence (0.0-1.0), feedback (short actionable sentence), "
            "requires_replan (bool), requires_user_approval (bool)."
        )
        return await self.generate_json(
            role="auditor",
            prompt=prompt,
            schema=AuditVerdict,
            system_instruction=system_instruction,
            image_bytes=primary_img,
            extra_images=extra_images or None,
            media_resolution="low",
            audio_bytes=audio_bytes,
            audio_mime=audio_mime,
            effort=effort or ModelEffort.FAST,
            use_native_computer_use=False,
        )

    async def test_key(
        self,
        api_key: str,
        model: str | None = None,
    ) -> dict[str, Any]:
        """Validate a single Google AI Studio API key for the Settings UI.

        Never logs or returns the raw key; returns masked status and latency.
        """
        cleaned = (api_key or "").strip()
        masked = mask_key(cleaned)
        if not cleaned:
            return {
                "ok": False,
                "model": model or "",
                "latency_ms": 0,
                "masked_key": masked,
                "message": "API key is empty.",
            }

        try:
            genai, types = _import_genai()
        except GeminiSDKMissingError as exc:
            return {
                "ok": False,
                "model": model or "",
                "latency_ms": 0,
                "masked_key": masked,
                "message": str(exc),
            }

        probe_models = (
            [model]
            if model
            else list(self._config.worker_models or DEFAULT_WORKER_MODELS)
            + list(self._config.planner_models[:1] or DEFAULT_PLANNER_MODELS[:1])
        )

        client = genai.Client(api_key=cleaned)
        last_error = "No probe models available."
        try:
            for candidate in probe_models:
                t0 = time.perf_counter()
                try:
                    cfg_obj = types.GenerateContentConfig(
                        max_output_tokens=8,
                        temperature=0.0,
                    )
                    await self._invoke_model(
                        client,
                        candidate,
                        ["Reply with OK."],
                        cfg_obj,
                    )
                    latency_ms = int(round((time.perf_counter() - t0) * 1000))
                    return {
                        "ok": True,
                        "model": candidate,
                        "latency_ms": latency_ms,
                        "masked_key": masked,
                        "message": f"Connected via {candidate} ({latency_ms} ms).",
                    }
                except Exception as exc:
                    is_429, is_per_day, _ = _is_rate_limit_error(exc)
                    if is_429:
                        last_error = (
                            f"Key is valid, but {candidate} is currently "
                            f"{'daily-' if is_per_day else ''}rate-limited (HTTP 429)."
                        )
                        continue
                    if _is_model_unavailable_error(exc):
                        last_error = f"{candidate} unavailable: {type(exc).__name__}"
                        continue
                    last_error = f"{type(exc).__name__}: {exc}"
                    break
        finally:
            self._close_client_silently(client)

        return {
            "ok": False,
            "model": probe_models[0] if probe_models else "",
            "latency_ms": 0,
            "masked_key": masked,
            "message": last_error,
        }

    async def close(self) -> None:
        """Close all cached SDK clients cleanly."""
        async with self._lock:
            for client in self._clients.values():
                self._close_client_silently(client)
            self._clients.clear()


# Backward-compatible ARCHITECTURE.md aliases
KeyPool = GeminiKeyPool
GeminiClient = GeminiKeyPool

__all__ = [
    "AllKeysExhaustedError",
    "GeminiClient",
    "GeminiKeyPool",
    "GeminiPoolError",
    "GeminiSDKMissingError",
    "KeyModelQuotaState",
    "KeyPool",
    "NoApiKeysConfiguredError",
]
