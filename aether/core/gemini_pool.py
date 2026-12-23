"""Pooled multi-project Google AI Studio Gemini client with 429/404/AQ.* waterfall failover.

Implements Aether's Skydive-fast Free-Tier routing strategy:
- Accepts BOTH `AQ.*` (Google AI Studio Auth keys) AND `AIza*` keys with zero prefix restrictions.
- Automatic `developer` vs `vertex_express` (`genai.Client(vertexai=True, api_key=...)`)
  failover & per-key caching when an `AQ.*` key hits `401 ACCESS_TOKEN_TYPE_UNSUPPORTED`.
- Multi-project API key round-robin with 2D `(key_slot, model_id)` quota tracking.
- Permanent session-level skip (<1ms) on `404 NOT_FOUND` unavailable models so every
  subsequent call routes straight to a working model in the waterfall.
- Instant 0 ms failover + exponential backoff on HTTP 429 / RESOURCE_EXHAUSTED.
- Cross-model waterfall fallback per role (late-2026 + stable Gemini 2.5):
  - Worker:  gemini-3.5-flash-lite -> gemini-3.1-flash-lite -> gemini-2.5-flash -> gemini-2.5-flash-lite
  - Planner: gemini-helium -> gemini-3.8-flash -> gemini-3.6-flash -> gemini-3.5-flash-lite -> gemini-2.5-flash
  - Auditor: gemini-decision-2 -> gemini-decision-1 -> gemini-3.5-flash-lite -> gemini-2.5-flash-lite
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
ClientMode = Literal["developer", "vertex_express"]

_AQ_AUTH_FIX_TIP = (
    "API key rejected in Developer & Vertex Express modes — switch this key's GCP API "
    "restriction from 'Gemini API' to 'Generative Language API' (or Unrestricted)."
)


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
    """Raised when all (project_key, model) pairs are cooling down, exhausted, or unavailable."""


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
    color_hex: str = "#5FA8D3"
    ttl_ms: int = 2500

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
    """Per-(api_key, model_id) sliding-window quota, backoff, and session-404 state."""

    rpm_timestamps: deque[float] = field(default_factory=deque)
    token_events: deque[tuple[float, int]] = field(default_factory=deque)
    strikes: int = 0
    cooldown_until: float = 0.0
    exhausted_until: float = 0.0
    dead_for_session: bool = False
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
        if self.dead_for_session:
            return False
        self.prune(now)
        return now >= self.cooldown_until and now >= self.exhausted_until

    def rpm_current(self, now: float) -> int:
        self.prune(now)
        return len(self.rpm_timestamps)

    def tpm_current(self, now: float) -> int:
        self.prune(now)
        return sum(tok for _, tok in self.token_events)


# ---------------------------------------------------------------------------
# Lazy SDK Loader & Error Classifiers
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


def _extract_status_code(exc: Exception) -> int | None:
    raw = getattr(exc, "code", None)
    if raw is None:
        raw = getattr(exc, "status_code", None)
    if isinstance(raw, int):
        return raw
    if isinstance(raw, str) and raw.isdigit():
        return int(raw)
    msg = str(exc)
    for code_str in ("401", "403", "404", "429", "400"):
        if re.search(rf"\b{code_str}\b", msg):
            return int(code_str)
    return None


def _effort_to_thinking_level(effort: ModelEffort, role: RoleKind) -> str:
    """Map Aether's ModelEffort + role into Gemini 3/4 `thinking_level` hints."""
    if role == "worker":
        if effort == ModelEffort.FAST:
            return "minimal"
        if effort == ModelEffort.BALANCED:
            return "minimal"
        return "low"
    if role == "planner":
        if effort == ModelEffort.FAST:
            return "minimal"
        if effort == ModelEffort.BALANCED:
            return "low"
        return "medium"
    # auditor
    return "minimal"


def _effort_to_thinking_budget(effort: ModelEffort, role: RoleKind) -> int:
    """Map Aether's ModelEffort + role into Gemini 2.5 integer `thinking_budget`."""
    if role == "worker":
        return 0 if effort != ModelEffort.DEEP else 256
    if role == "planner":
        if effort == ModelEffort.FAST:
            return 0
        if effort == ModelEffort.BALANCED:
            return 256
        return 1024
    return 0


def _is_rate_limit_error(exc: Exception) -> tuple[bool, bool, float | None]:
    """Inspect an exception to determine (is_429, is_per_day, retry_after_s)."""
    msg = str(exc)
    lower = msg.lower()
    code = _extract_status_code(exc)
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


def _is_auth_mode_error(exc: Exception) -> bool:
    """True when an API key (e.g. `AQ.*`) failed auth mode (`401 ACCESS_TOKEN_TYPE_UNSUPPORTED`, etc.)."""
    msg = str(exc).lower()
    code = _extract_status_code(exc)
    if "access_token_type_unsupported" in msg:
        return True
    if "api keys are not supported by this api" in msg:
        return True
    if code == 401 or "unauthenticated" in msg:
        return True
    if code == 403 and any(
        m in msg
        for m in (
            "api_key_service_blocked",
            "service_disabled",
            "forbidden",
            "permission_denied",
            "has not been used in project",
            "api key not valid",
        )
    ):
        return True
    if code == 400 and "api_key_invalid" in msg:
        return True
    return False


def _is_model_unavailable_error(exc: Exception) -> bool:
    """True if a model ID returned 404/NOT_FOUND or is unsupported on this key/tier."""
    if _is_auth_mode_error(exc):
        return False
    msg = str(exc).lower()
    code = _extract_status_code(exc)
    if code == 404 or "not_found" in msg or "404 not found" in msg:
        return True
    return code in (400, 403, 404) and any(
        marker in msg
        for marker in (
            "not found",
            "is not supported",
            "model not found",
            "unknown model",
            "does not exist",
            "not available",
            "publisher model",
            "retired",
            "deprecated",
        )
    )


def _is_config_unsupported_error(exc: Exception) -> bool:
    """True if a 400 INVALID_ARGUMENT was triggered by thinking_config/media_resolution."""
    code = _extract_status_code(exc)
    if code != 400:
        return False
    msg = str(exc).lower()
    return any(
        marker in msg
        for marker in (
            "thinking_level",
            "thinking_config",
            "thinking_budget",
            "media_resolution",
            "unknown name \"thinking",
            "unknown name \"media_resolution",
        )
    )


def _alternate_mode(mode: ClientMode) -> ClientMode:
    return "vertex_express" if mode == "developer" else "developer"


# ---------------------------------------------------------------------------
# GeminiKeyPool
# ---------------------------------------------------------------------------


class GeminiKeyPool:
    """Multi-project Gemini API key pool, dual-mode `AQ.*`/`AIza*` client, and waterfall router.

    Satisfies both `GeminiKeyPool` and `KeyPool` / `GeminiClient` contracts.
    """

    def __init__(self, config: AetherConfig) -> None:
        self._config: AetherConfig = config
        self._states: dict[tuple[str, str], KeyModelQuotaState] = {}
        self._clients: dict[tuple[str, ClientMode], Any] = {}
        self._client_modes: dict[str, ClientMode] = {}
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
        stale_client_keys = [ck for ck in self._clients if ck[0] not in active_keys]
        for ck in stale_client_keys:
            client = self._clients.pop(ck, None)
            self._close_client_silently(client)
        for k in list(self._client_modes.keys()):
            if k not in active_keys:
                self._client_modes.pop(k, None)

    def get_key_mode(self, api_key: str) -> ClientMode:
        """Return cached client mode (`developer` or `vertex_express`) for `api_key`."""
        return self._client_modes.get(api_key.strip(), "developer")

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

        Iterates `model_candidates` in priority order; permanently skips any `(key, model)`
        marked `dead_for_session` (404 NOT_FOUND) in <1ms, and rotates round-robin across
        enabled keys choosing the lowest current RPM.
        """
        entries = self._config.active_api_keys()
        if not entries:
            raise NoApiKeysConfiguredError(
                "No active Google AI Studio API keys configured. "
                "Paste an AQ.* or AIza* key to get started."
            )
        if not model_candidates:
            raise GeminiPoolError("No Gemini model candidates provided.")

        now = time.time()
        n = len(entries)
        earliest_ready: float | None = None
        any_rate_limited = False

        for model in model_candidates:
            available: list[tuple[int, int, ApiKeyEntry]] = []
            for offset in range(n):
                idx = (self._rr_index + offset) % n
                entry = entries[idx]
                st = self._state(entry, model)
                if st.is_available(now):
                    available.append((st.rpm_current(now), offset, entry))
                elif not st.dead_for_session:
                    any_rate_limited = True
                    until = max(st.cooldown_until, st.exhausted_until)
                    if earliest_ready is None or until < earliest_ready:
                        earliest_ready = until

            if available:
                # Prefer lowest RPM, tie-breaking by round-robin order
                available.sort(key=lambda item: (item[0], item[1]))
                chosen_entry = available[0][2]
                self._rr_index = (self._rr_index + 1) % n
                return chosen_entry, model

        if not any_rate_limited:
            raise AllKeysExhaustedError(
                f"None of the waterfall models ({', '.join(model_candidates)}) were available on "
                f"your configured API key(s). {_AQ_AUTH_FIX_TIP}"
            )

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
        """Permanently mark a 404/unavailable `(key, model)` dead for this session (<1ms skip)."""
        st = self._state(entry, model)
        st.total_errors += 1
        st.dead_for_session = True
        logger.info(
            "Model %s returned 404/unavailable for %s (%s); permanently skipped for this session.",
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
                if st.dead_for_session:
                    status = "unavailable"
                elif now < st.exhausted_until:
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
                    "mode": self._client_modes.get(entry.key, "developer"),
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

    @staticmethod
    def _create_sdk_client(genai: Any, api_key: str, mode: ClientMode) -> Any:
        if mode == "vertex_express":
            return genai.Client(vertexai=True, api_key=api_key)
        return genai.Client(api_key=api_key)

    def _get_client(self, api_key: str, mode: ClientMode | None = None) -> tuple[Any, ClientMode]:
        resolved_mode: ClientMode = mode or self._client_modes.get(api_key, "developer")
        cache_key = (api_key, resolved_mode)
        client = self._clients.get(cache_key)
        if client is None:
            genai, _ = _import_genai()
            client = self._create_sdk_client(genai, api_key, resolved_mode)
            self._clients[cache_key] = client
        return client, resolved_mode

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
        media_resolution: MediaResolution | None = "medium",
        audio_bytes: bytes | None = None,
        audio_mime: str = "audio/wav",
    ) -> list[Any]:
        parts: list[Any] = []

        def _make_blob_part(data: bytes, mime_type: str, res: MediaResolution | None) -> Any:
            if hasattr(types.Part, "from_bytes"):
                kwargs: dict[str, Any] = {"data": data, "mime_type": mime_type}
                if res is not None:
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
        minimal_safe: bool = False,
    ) -> Any:
        cfg_kwargs: dict[str, Any] = {}
        if system_instruction:
            cfg_kwargs["system_instruction"] = system_instruction

        if wire_schema is not None and not use_native_computer_use:
            cfg_kwargs["response_mime_type"] = "application/json"
            cfg_kwargs["response_schema"] = wire_schema

        # Temperature tuned for fast deterministic GUI grounding & planning
        cfg_kwargs["temperature"] = 0.1 if role in ("worker", "auditor") else 0.25

        if not minimal_safe:
            # Media resolution at config level for Gemini 3+ / supported models
            if not model.startswith("gemini-2.5"):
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

            # Model-family-aware thinking config (Gemini 2.5 uses thinking_budget; 3/4 use thinking_level)
            if not model.startswith("gemini-decision"):
                thinking_cls = getattr(types, "ThinkingConfig", None)
                if thinking_cls is not None:
                    if model.startswith("gemini-2.5"):
                        budget = _effort_to_thinking_budget(effort, role)
                        try:
                            cfg_kwargs["thinking_config"] = thinking_cls(thinking_budget=budget)
                        except TypeError:
                            pass
                    else:
                        thinking_level = _effort_to_thinking_level(effort, role)
                        try:
                            cfg_kwargs["thinking_config"] = thinking_cls(
                                thinking_level=thinking_level
                            )
                        except TypeError:
                            budget = _effort_to_thinking_budget(effort, role)
                            try:
                                cfg_kwargs["thinking_config"] = thinking_cls(
                                    thinking_budget=budget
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
        """Execute a structured JSON multimodal Gemini call with full 401/404/429 failover."""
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

        max_attempts = max(4, len(self._config.active_api_keys()) * len(candidates) + 2)
        last_exc: Exception | None = None

        for _ in range(max_attempts):
            async with self._lock:
                entry, model = self.acquire(candidates)

            client, active_mode = self._get_client(entry.key)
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

            # Use plain parts without media_resolution on Gemini 2.5 if needed
            call_contents = (
                self._build_parts(
                    types,
                    prompt=prompt,
                    image_bytes=image_bytes,
                    extra_images=extra_images,
                    media_resolution=None,
                    audio_bytes=audio_bytes,
                    audio_mime=audio_mime,
                )
                if model.startswith("gemini-2.5")
                else contents
            )

            try:
                response = await self._invoke_model(client, model, call_contents, cfg_obj)
                tokens = self._extract_tokens(response)
                result = self._parse_response(response, schema, wire_schema)
                async with self._lock:
                    self._client_modes[entry.key] = active_mode
                    self.report_success(entry, model, tokens=tokens)
                return result
            except Exception as exc:
                last_exc = exc

                # 1. 401 / ACCESS_TOKEN_TYPE_UNSUPPORTED -> auto-retry once with alternate mode
                #    (`vertex_express` for AQ.* keys, or `developer` fallback) and cache winner!
                if _is_auth_mode_error(exc):
                    alt_mode = _alternate_mode(active_mode)
                    logger.info(
                        "Auth mode '%s' rejected for %s (%s) on %s; retrying in '%s' mode.",
                        active_mode,
                        entry.label,
                        entry.masked(),
                        model,
                        alt_mode,
                    )
                    try:
                        alt_client, _ = self._get_client(entry.key, mode=alt_mode)
                        response = await self._invoke_model(
                            alt_client, model, call_contents, cfg_obj
                        )
                        tokens = self._extract_tokens(response)
                        result = self._parse_response(response, schema, wire_schema)
                        async with self._lock:
                            self._client_modes[entry.key] = alt_mode
                            self.report_success(entry, model, tokens=tokens)
                        return result
                    except Exception as alt_exc:
                        last_exc = alt_exc
                        is_429_alt, is_per_day_alt, retry_after_alt = _is_rate_limit_error(alt_exc)
                        if is_429_alt:
                            # Auth succeeded in alt_mode; cache mode & failover on 429
                            async with self._lock:
                                self._client_modes[entry.key] = alt_mode
                                self.report_rate_limit(
                                    entry,
                                    model,
                                    per_day=is_per_day_alt,
                                    retry_after_s=retry_after_alt,
                                )
                            continue
                        if _is_model_unavailable_error(alt_exc):
                            # Auth succeeded in alt_mode, only this model ID is 404!
                            async with self._lock:
                                self._client_modes[entry.key] = alt_mode
                                self.report_model_unavailable(entry, model)
                            continue
                        if _is_config_unsupported_error(alt_exc):
                            try:
                                safe_cfg = self._build_config(
                                    types,
                                    role=role,
                                    model=model,
                                    system_instruction=system_instruction,
                                    wire_schema=wire_schema,
                                    effort=eff,
                                    media_resolution=media_resolution,
                                    use_native_computer_use=False,
                                    minimal_safe=True,
                                )
                                safe_parts = self._build_parts(
                                    types,
                                    prompt=prompt,
                                    image_bytes=image_bytes,
                                    extra_images=extra_images,
                                    media_resolution=None,
                                    audio_bytes=audio_bytes,
                                    audio_mime=audio_mime,
                                )
                                response = await self._invoke_model(
                                    alt_client, model, safe_parts, safe_cfg
                                )
                                tokens = self._extract_tokens(response)
                                result = self._parse_response(response, schema, wire_schema)
                                async with self._lock:
                                    self._client_modes[entry.key] = alt_mode
                                    self.report_success(entry, model, tokens=tokens)
                                return result
                            except Exception as safe_exc:
                                last_exc = safe_exc
                        if _is_auth_mode_error(alt_exc):
                            raise GeminiPoolError(_AQ_AUTH_FIX_TIP) from alt_exc
                        raise GeminiPoolError(
                            f"Gemini request failed on {model} ({alt_mode}): {alt_exc}"
                        ) from alt_exc

                # 2. 400 config parameter mismatch -> retry once with minimal safe config
                if _is_config_unsupported_error(exc):
                    try:
                        safe_cfg = self._build_config(
                            types,
                            role=role,
                            model=model,
                            system_instruction=system_instruction,
                            wire_schema=wire_schema,
                            effort=eff,
                            media_resolution=media_resolution,
                            use_native_computer_use=False,
                            minimal_safe=True,
                        )
                        safe_parts = self._build_parts(
                            types,
                            prompt=prompt,
                            image_bytes=image_bytes,
                            extra_images=extra_images,
                            media_resolution=None,
                            audio_bytes=audio_bytes,
                            audio_mime=audio_mime,
                        )
                        response = await self._invoke_model(client, model, safe_parts, safe_cfg)
                        tokens = self._extract_tokens(response)
                        result = self._parse_response(response, schema, wire_schema)
                        async with self._lock:
                            self._client_modes[entry.key] = active_mode
                            self.report_success(entry, model, tokens=tokens)
                        return result
                    except Exception as retry_exc:
                        last_exc = retry_exc
                        exc = retry_exc

                # 3. 429 rate limit -> instant 0ms failover
                is_429, is_per_day, retry_after = _is_rate_limit_error(exc)
                if is_429:
                    async with self._lock:
                        self.report_rate_limit(
                            entry, model, per_day=is_per_day, retry_after_s=retry_after
                        )
                    continue

                # 4. 404 model unavailable -> permanently mark dead for session & fall through (<10ms)
                if _is_model_unavailable_error(exc):
                    async with self._lock:
                        self.report_model_unavailable(entry, model)
                    continue

                # Non-quota error: log safely without leaking raw key and propagate
                logger.warning(
                    "Gemini call error on %s (%s) model=%s mode=%s: %s",
                    entry.label,
                    entry.masked(),
                    model,
                    active_mode,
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
            "You are Aether's fast Continuous Auditor. "
            "Evaluate the desktop evidence objectively and concisely. "
            "Return strict JSON matching AuditVerdict: "
            "passed (bool), severity ('ok'|'warn'|'fail'|'block'), "
            "confidence (0.0-1.0), feedback (1 short sentence), "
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
        """Validate any `AQ.*` or `AIza*` Google AI Studio key across developer & vertex_express modes.

        Tries the worker waterfall + `gemini-2.5-flash` across both client modes so testing
        succeeds whenever ANY valid Gemini model is accessible. Caches the working mode.
        Never logs or returns the raw key.
        """
        cleaned = (api_key or "").strip()
        masked = mask_key(cleaned)
        if not cleaned:
            return {
                "ok": False,
                "model": model or "",
                "mode": "none",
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
                "mode": "none",
                "latency_ms": 0,
                "masked_key": masked,
                "message": str(exc),
            }

        # Build deduplicated waterfall: explicit model (if any) -> worker_models -> 2.5 fallbacks
        raw_models: list[str] = []
        if model:
            raw_models.append(model)
        raw_models.extend(self._config.worker_models or DEFAULT_WORKER_MODELS)
        raw_models.extend(["gemini-2.5-flash", "gemini-2.5-flash-lite"])
        probe_models: list[str] = []
        seen_models: set[str] = set()
        for m in raw_models:
            cm = (m or "").strip()
            if cm and cm not in seen_models:
                seen_models.add(cm)
                probe_models.append(cm)

        cached = self._client_modes.get(cleaned)
        modes_to_try: list[ClientMode] = (
            [cached, _alternate_mode(cached)] if cached else ["developer", "vertex_express"]
        )

        auth_failures: list[ClientMode] = []
        last_error = "No probe models available."
        last_mode: str = modes_to_try[0]
        rate_limited_model: tuple[str, ClientMode] | None = None

        for mode in modes_to_try:
            last_mode = mode
            try:
                client = self._create_sdk_client(genai, cleaned, mode)
            except Exception as exc:
                last_error = f"{mode} client init failed: {exc}"
                continue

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
                        self._client_modes[cleaned] = mode
                        return {
                            "ok": True,
                            "model": candidate,
                            "mode": mode,
                            "latency_ms": latency_ms,
                            "masked_key": masked,
                            "message": f"Connected via {candidate} ({mode}, {latency_ms} ms).",
                        }
                    except Exception as exc:
                        if _is_auth_mode_error(exc):
                            auth_failures.append(mode)
                            last_error = f"{mode} auth error: {exc}"
                            # Immediately try the alternate mode (e.g. vertex_express for AQ.*)
                            break

                        is_429, is_per_day, _ = _is_rate_limit_error(exc)
                        if is_429:
                            # Auth worked in this mode; keep checking other models for available quota
                            self._client_modes[cleaned] = mode
                            rate_limited_model = (candidate, mode)
                            last_error = (
                                f"Key authenticated ({mode}), but {candidate} is currently "
                                f"{'daily-' if is_per_day else ''}rate-limited (HTTP 429)."
                            )
                            continue

                        if _is_model_unavailable_error(exc):
                            last_error = f"{candidate} unavailable in {mode} (404)"
                            continue

                        last_error = f"{type(exc).__name__}: {exc}"
                        break
            finally:
                self._close_client_silently(client)

        if len(auth_failures) >= len(modes_to_try):
            return {
                "ok": False,
                "model": "",
                "mode": "none",
                "latency_ms": 0,
                "masked_key": masked,
                "message": _AQ_AUTH_FIX_TIP,
            }

        if rate_limited_model is not None:
            rl_model, rl_mode = rate_limited_model
            return {
                "ok": False,
                "model": rl_model,
                "mode": rl_mode,
                "latency_ms": 0,
                "masked_key": masked,
                "message": last_error,
            }

        return {
            "ok": False,
            "model": probe_models[0] if probe_models else "",
            "mode": last_mode,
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
